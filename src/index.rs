//! [`Index`]: what is worked out of a clip where it is made, so that a jump in it reads a
//! bounded number of its events.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tutti_general_midi::receiver::Modes;
use tutti_general_midi::tutti_midi_receiver::ParserState;
use tutti_midi1::channel_voice;
use tutti_ump::midi2::ChannelVoice;
use tutti_ump::{Message, Ump};
use tutti_units::Beat;
use tutti_universal_sysex::tuning::{Capacity, Count};

use crate::reading::{GROUPS, MESSAGE_STEPS, Reading, default_modes};

/// The steps between two checkpoints of a clip, at the least.
pub(crate) const CHECKPOINT_STEPS: usize = 1024;

/// The state of one Group at a checkpoint: what makes a new [`Reading`] the one that read up to
/// it.
pub(crate) struct GroupState {
    /// How many of the Group's events in [`Index::chased`] are read.
    pub(crate) read: usize,
    /// The receiver's chase.
    pub(crate) packets: Box<[Ump]>,
    pub(crate) parser: ParserState,
}

pub(crate) struct Checkpoint {
    /// The place in the clip's packets of the first that is not read.
    pub(crate) next: usize,
    /// One for each Group of [`Index::groups`], in order.
    pub(crate) groups: Box<[GroupState]>,
}

pub(crate) struct Index {
    /// The modes its checkpoints are read in: they hold for a player of these alone.
    pub(crate) modes: Modes,
    /// Whether the clip's Channel Voice messages are of the MIDI 1.0 Protocol, none of 2.0.
    pub(crate) midi1: bool,
    /// Bit `g`: the clip has a message of Group `g` that a chase reads.
    pub(crate) groups: u16,
    /// Bit `g`: the clip stores a tuning program on Group `g`.
    pub(crate) tuned: u16,
    /// For each Group of `groups`, in order: the places in the clip's packets of those a chase
    /// reads, which are all but the notes' own.
    pub(crate) chased: Box<[Box<[usize]>]>,
    pub(crate) checkpoints: Box<[Checkpoint]>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            modes: default_modes(),
            midi1: false,
            groups: 0,
            tuned: 0,
            chased: Box::default(),
            checkpoints: Box::default(),
        }
    }
}

/// Where Group `group` stands among those of `groups`.
pub(crate) fn place(groups: u16, group: usize) -> usize {
    (groups & ((1 << group) - 1)).count_ones() as usize
}

fn group_of(packet: Ump) -> Option<usize> {
    packet.group().map(|group| usize::from(group.get()))
}

impl Index {
    /// Reads `packets`, those of a clip in their order, in `modes`. Allocates.
    pub(crate) fn new(packets: &[(Beat, Ump)], modes: Modes) -> Self {
        let mut places: [Vec<usize>; GROUPS] = Default::default();
        let mut chased = Vec::new();
        for (place, &(_, packet)) in packets.iter().enumerate() {
            if let Some(group) = group_of(packet)
                && !is_of_a_note(&packet)
            {
                places[group].push(place);
                chased.push(Chased {
                    place,
                    group,
                    packet,
                });
            }
        }
        let groups = (0..GROUPS)
            .filter(|&group| !places[group].is_empty())
            .fold(0_u16, |groups, group| groups | 1 << group);
        let (tuned, banks) = tunings(&chased, modes);
        let checkpoints = checkpoints(&chased, groups, banks, modes);
        Self {
            modes,
            midi1: is_midi1(packets),
            groups,
            tuned,
            chased: places
                .into_iter()
                .filter(|places| !places.is_empty())
                .map(Vec::into_boxed_slice)
                .collect(),
            checkpoints,
        }
    }

    /// The places in the clip's packets of Group `group`'s that a chase reads.
    pub(crate) fn chased(&self, group: usize) -> &[usize] {
        if self.groups & (1 << group) == 0 {
            return &[];
        }
        self.chased
            .get(place(self.groups, group))
            .map_or(&[], |places| places)
    }
}

/// Whether the Channel Voice messages of `packets` are of the MIDI 1.0 Protocol, none of 2.0.
fn is_midi1(packets: &[(Beat, Ump)]) -> bool {
    let mut any = false;
    for (_, packet) in packets {
        match packet.decode() {
            Ok(Message::Midi1ChannelVoice(..)) => any = true,
            Ok(Message::Midi2ChannelVoice(..)) => return false,
            _ => {}
        }
    }
    any
}

/// A packet that a chase reads.
#[derive(Clone, Copy)]
struct Chased {
    /// Where it stands in the clip's packets.
    place: usize,
    group: usize,
    packet: Ump,
}

/// Whether `packet` is a message that tells a receiver nothing of its status: a Note On, a Note
/// Off or a MIDI 1.0 Polyphonic Key Pressure.
pub(crate) fn is_of_a_note(packet: &Ump) -> bool {
    match packet.decode() {
        Ok(Message::Midi1ChannelVoice(_, voice)) => matches!(
            voice,
            channel_voice::Message::NoteOn { .. }
                | channel_voice::Message::NoteOff { .. }
                | channel_voice::Message::PolyphonicKeyPressure { .. }
        ),
        Ok(Message::Midi2ChannelVoice(_, voice)) => matches!(
            voice,
            ChannelVoice::NoteOn { .. } | ChannelVoice::NoteOff { .. }
        ),
        _ => false,
    }
}

/// Returns the Groups whose messages store a tuning program, and how many tuning banks the clip
/// names.
fn tunings(chased: &[Chased], modes: Modes) -> (u16, u8) {
    const ONE: Capacity = Capacity::new(Count::new(1).unwrap(), Count::new(1).unwrap());
    // The receivers translate the MIDI 1.0 messages: each keeps its Group's parser state.
    let mut readings: [Option<Reading>; GROUPS] = core::array::from_fn(|_| None);
    let (mut tuned, mut banks) = (0_u16, 1_u8);
    for &Chased { group, packet, .. } in chased {
        let reading = readings[group].get_or_insert_with(|| Reading::new(ONE, modes));
        if let Some((bank, _)) = reading.feed(packet).stored {
            tuned |= 1 << group;
            banks = banks.max(bank.get().saturating_add(1));
        }
        if let Ok(Message::Midi1ChannelVoice(address, _) | Message::Midi2ChannelVoice(address, _)) =
            packet.decode()
        {
            banks = banks.max(reading.tuning_bank(address.channel).get().saturating_add(1));
        }
    }
    (tuned, banks.min(128))
}

/// The checkpoints of `chased`: one each [`CHECKPOINT_STEPS`] steps at the least, and no oftener
/// than the steps it takes to restore the one before, so that together they take room in
/// proportion to the clip.
fn checkpoints(chased: &[Chased], groups: u16, banks: u8, modes: Modes) -> Box<[Checkpoint]> {
    let mut checkpoints = Vec::new();
    // A clip shorter than one spacing has none, and allocates no receiver.
    if chased.len() <= CHECKPOINT_STEPS / MESSAGE_STEPS {
        return checkpoints.into_boxed_slice();
    }
    let (Some(banks), Some(programs)) = (Count::new(banks), Count::new(128)) else {
        return checkpoints.into_boxed_slice();
    };
    let tuning = Capacity::new(banks, programs);
    let mut readings: Vec<Reading> = (0..groups.count_ones())
        .map(|_| Reading::new(tuning, modes))
        .collect();
    let mut read = [0; GROUPS];
    let (mut since, mut last) = (0_usize, 0);
    let Some((_, before_the_last)) = chased.split_last() else {
        return checkpoints.into_boxed_slice();
    };
    for chased in before_the_last {
        let reading = &mut readings[place(groups, chased.group)];
        since += reading.feed(chased.packet).steps;
        read[chased.group] += 1;
        if since < CHECKPOINT_STEPS.max(last) || readings.iter().any(Reading::is_receiving) {
            continue;
        }
        let states: Box<[GroupState]> = (0..GROUPS)
            .filter(|&group| groups & (1 << group) != 0)
            .zip(&readings)
            .map(|(group, reading)| state(reading, read[group]))
            .collect();
        since = 0;
        last = states.iter().map(|state| state.packets.len()).sum();
        checkpoints.push(Checkpoint {
            next: chased.place + 1,
            groups: states,
        });
    }
    checkpoints.into_boxed_slice()
}

/// The state of `reading`, which has read `read` of its Group's events.
fn state(reading: &Reading, read: usize) -> GroupState {
    let mut packets = Vec::new();
    reading.receiver.chase(|packet| packets.push(packet));
    GroupState {
        read,
        packets: packets.into_boxed_slice(),
        parser: reading.receiver.parser_state(),
    }
}

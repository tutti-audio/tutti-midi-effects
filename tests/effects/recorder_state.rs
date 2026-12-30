//! What [`InputState`] keeps, against a receiver that heard everything.

use core::num::NonZeroUsize;

use tutti_midi_effects::tutti_general_midi::mpe::Receiver;
use tutti_midi_effects::tutti_general_midi::receiver::{Config, GeneralMidi, Level2, Modes};
use tutti_midi_effects::tutti_timeline::{Playback, Transport};
use tutti_midi_effects::tutti_ump::{Group, Ump};
use tutti_midi_effects::tutti_universal_sysex::tuning::Capacity;
use tutti_midi_effects::tutti_universal_sysex::{DeviceId, universal};
use tutti_midi_effects::{ClipRecorder, InputId, InputState};
use tutti_midi_receiver::ChannelSettings;
use tutti_units::{Beat, Frame};

use crate::common::{control, on};

pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }

    pub(crate) fn one_of(&mut self, values: &[u32]) -> u32 {
        values[self.below(values.len() as u64) as usize]
    }
}

/// A channel voice message of a few Channels, notes and controllers, of either protocol, that
/// sets something. A Data Entry LSB comes after its MSB, as it is sent: one alone is a value
/// that a receiver waits to take whole.
fn messages(random: &mut Random) -> Vec<Ump> {
    let packet = message(random);
    let word = packet.words()[0];
    if word >> 28 == 2 && word & 0x00F0_7F00 == 0x00B0_2600 {
        let msb = word & 0xFFFF_0000 | 6 << 8 | word & 0x7F;
        return vec![Ump::masked([msb, 0, 0, 0]), packet];
    }
    vec![packet]
}

fn message(random: &mut Random) -> Ump {
    let channel = random.one_of(&[0, 1, 2, 15]);
    let note = random.one_of(&[60, 62]);
    let controllers = [
        0, 1, 6, 7, 10, 11, 32, 38, 64, 66, 74, 96, 97, 98, 99, 100, 101, 120, 121, 123, 124, 125,
        126, 127,
    ];
    let controller = random.one_of(&controllers);
    let value = random.one_of(&[0, 1, 2, 5, 6, 64, 127]);
    let wide = (random.below(5) as u32) << 29 | random.below(100) as u32;
    // The mode messages have one value each: a receiver ignores a mode it cannot take.
    let value = match controller {
        126 => 1,
        124 | 125 | 127 => 0,
        _ => value,
    };
    let head = |protocol: u32, status: u32| protocol << 28 | status << 20 | channel << 16;
    let words = if random.below(2) == 0 {
        match random.below(10) {
            0 => [head(2, 0xC) | value << 8, 0],
            1 => [head(2, 0xD) | value << 8, 0],
            2 => [head(2, 0xE) | value << 8 | value, 0],
            3 => [head(2, 0x9) | note << 8 | 100, 0],
            4 => [head(2, 0x8) | note << 8 | 64, 0],
            // The selection of a parameter and its value, so that there are values to keep.
            5 => [head(2, 0xB) | 101 << 8 | random.one_of(&[0, 1, 127]), 0],
            6 => [
                head(2, 0xB) | 100 << 8 | random.one_of(&[0, 2, 5, 6, 127]),
                0,
            ],
            _ => [head(2, 0xB) | controller << 8 | value, 0],
        }
    } else {
        let bank = random.one_of(&[0, 1]);
        let index = random.one_of(&[0, 1, 2, 5, 6]);
        match random.below(12) {
            0 => [head(4, 0xC) | random.below(2) as u32, wide & 0x7F00_7F7F],
            1 => [head(4, 0xD), wide],
            2 => [head(4, 0xE), wide],
            3 => [head(4, 0x2) | bank << 8 | index, wide],
            4 => [head(4, 0x3) | bank << 8 | index, wide],
            // A step of the MPE Configuration Message (bank 0, index 6) means nothing.
            5 => [head(4, 0x4) | bank << 8 | index.min(5), wide >> 8],
            6 => [head(4, 0x6) | note << 8, wide],
            7 => [head(4, 0x0) | note << 8 | random.one_of(&[1, 74]), wide],
            8 => [head(4, 0xF) | note << 8 | random.below(2) as u32, 0],
            9 => [head(4, 0x9) | note << 8, 0x9000_0000],
            10 => [head(4, 0x8) | note << 8, 0x4000_0000],
            _ => [head(4, 0xB) | controller << 8, value << 25],
        }
    };
    Ump::masked([words[0], words[1], 0, 0])
}

fn receiver(modes: Modes) -> (Receiver<u32>, universal::Reader) {
    let bend = ChannelSettings::DEFAULT.per_note_pitch_bend_sensitivity();
    let config = Config::new(NonZeroUsize::MIN, bend, Capacity::default())
        .with_modes(modes)
        .with_nrpn();
    let reader = universal::Reader::new(Group::MIN, DeviceId::DEFAULT);
    (Receiver::new(Group::MIN, config), reader)
}

/// The messages that bring a fresh receiver to where one is that took `packets`.
fn chased(modes: Modes, packets: &[Ump]) -> Vec<Ump> {
    let (mut receiver, mut reader) = receiver(modes);
    for &packet in packets {
        let _ = receiver.receive_ump(&mut reader, packet, 0, |_| None);
    }
    let mut chased = Vec::new();
    receiver.chase(|packet| chased.push(packet));
    chased
}

/// What a recorder that begins after `state` writes ahead of everything.
pub(crate) fn said_ahead(state: &InputState) -> Vec<Ump> {
    let transport = crate::recorder::transport();
    let playing = Playback::Playing {
        since: Frame::ZERO,
        from: Beat::ZERO,
    };
    let transport: Transport = transport.with_playback(playing).unwrap();
    let mut recorder = ClipRecorder::new(Beat::ZERO.., state).unwrap();
    recorder.follow(&transport, Frame::ZERO..Frame::new(10));
    recorder.advance(Frame::new(1));
    std::iter::from_fn(|| recorder.try_next())
        .map(|(_, packet)| packet)
        .collect()
}

#[test]
fn what_is_said_ahead_brings_a_receiver_where_everything_did() {
    let level = Level2::new().with_recommended_ignores(false);
    let modes = [
        Modes::GeneralMidi(GeneralMidi::Level2(level)),
        Modes::default(),
    ];
    let mut random = Random(0x5EED);
    let mut input = Random(0x1A9);
    // Once from one keyboard, and once from two that play in turn.
    for (round, inputs) in (0..4000).flat_map(|round| [(round, 1), (round, 2)]) {
        let packets: Vec<Ump> = (0..random.below(40) + 1)
            .flat_map(|_| messages(&mut random))
            .collect();
        let mut state = InputState::new();
        for &packet in &packets {
            state.receive(InputId(input.below(inputs) as u32), packet);
        }
        let said = said_ahead(&state);
        // And what a program and a value that come next make of it: the bank and the parameter
        // that are selected.
        let next = [[0x20C1_0500, 0], [0x20B1_0609, 0]].map(|[a, b]| Ump::masked([a, b, 0, 0]));
        let with_next = |first: &[Ump]| [first, &next[..]].concat();
        for modes in modes {
            assert_eq!(
                chased(modes, &with_next(&said)),
                chased(modes, &with_next(&packets)),
                "round {round}, then more: {packets:08X?} said as {said:08X?}"
            );
            assert_eq!(
                chased(modes, &said),
                chased(modes, &packets),
                "round {round}: {packets:08X?} said as {said:08X?}"
            );
        }
    }
}

#[test]
fn a_full_state_counts_what_it_does_not_keep() {
    let mut state = InputState::new();
    // A per-note controller of each note, index and Channel: more things than are kept.
    for thing in 0..=InputState::CAPACITY as u32 {
        let (channel, note, index) = (thing / (128 * 8), thing / 8 % 128, thing % 8);
        let word = 0x4000_0000 | channel << 16 | note << 8 | index;
        state.receive(InputId(0), Ump::masked([word, thing, 0, 0]));
    }
    assert_eq!(state.losses().lost, 1);
    // What is kept is still set anew.
    state.receive(InputId(0), Ump::masked([0x4000_0000, 7, 0, 0]));
    assert_eq!(state.losses().lost, 1);
}

/// Each of these sets what one before it did, which is not said then.
#[test]
fn what_is_set_anew_is_said_once() {
    let step = [control(101, 0), control(100, 1), control(96, 0)];
    let value = [control(101, 0), control(100, 1), control(6, 64)];
    let lsb = [control(101, 0), control(100, 1), control(38, 5)];
    // The same parameter by MIDI 2.0: a step, then a value.
    let step_2 = Ump::masked([0x4040_0001, 0x0000_1000, 0, 0]);
    let value_2 = Ump::masked([0x4020_0001, 0x8000_0000, 0, 0]);
    for (packets, expected) in [
        (vec![step_2, value_2], vec![value_2]),
        // A new value leaves nothing of the steps before it.
        ([step, value].concat(), [&value[..], &value[..2]].concat()),
        // A new MSB clears the LSB.
        (
            [value, lsb, value].concat(),
            [&value[..], &value[..2]].concat(),
        ),
        // Omni on ends omni off.
        (
            vec![control(124, 0), control(125, 0)],
            vec![control(125, 0)],
        ),
    ] {
        assert_eq!(said_after(&packets), expected, "{packets:08X?}");
    }
}

#[test]
fn a_reset_forgets_what_was_set() {
    let system_reset = Ump::masked([0x10FF_0000, 0, 0, 0]);
    let general_midi_on = Ump::masked([0x3004_7E7F, 0x0901_0000, 0, 0]);
    for reset in [system_reset, general_midi_on] {
        let packets = [control(7, 1), on(60), reset, control(1, 2)];
        assert_eq!(said_after(&packets), [control(1, 2)]);
    }
}

fn said_after(packets: &[Ump]) -> Vec<Ump> {
    let mut state = InputState::new();
    for &packet in packets {
        state.receive(InputId(0), packet);
    }
    said_ahead(&state)
}

/// A program that brought the bank it took with it does not leave that bank selected.
#[test]
fn the_bank_selected_last_stays_selected() {
    let bank = |bank: u32| Ump::masked([0x20B0_0000 | bank, 0, 0, 0]);
    let program = |number: u32| Ump::masked([0x20C0_0000 | number << 8, 0, 0, 0]);
    let bankless = Ump::masked([0x40C0_0000, 0x0700_0000, 0, 0]);
    let packets = [bank(1), program(1), bank(2), bankless];
    let said = said_after(&packets);
    let then = |first: &[Ump]| [first, &[program(3)]].concat();
    let modes = Modes::default();
    assert_eq!(chased(modes, &then(&said)), chased(modes, &then(&packets)));
}

/// The instrument hears the inputs as one stream, so its bank and program are its Channel's.
#[test]
fn two_inputs_choose_the_bank_and_program_of_one_channel() {
    let bank = |bank: u32| Ump::masked([0x20B0_0000 | bank, 0, 0, 0]);
    let program = |number: u32| Ump::masked([0x20C0_0000 | number << 8, 0, 0, 0]);
    let next = [program(9)];
    let cases: [&[(u32, Ump)]; 3] = [
        // A bank of one input and the program of the other, then another bank.
        &[(0, bank(1)), (1, program(2)), (0, bank(3))],
        // Each chooses in turn, and the first again.
        &[
            (0, bank(1)),
            (0, program(2)),
            (1, bank(3)),
            (1, program(4)),
            (0, program(5)),
        ],
        &[(1, bank(1)), (1, program(2)), (0, program(4)), (1, bank(3))],
    ];
    let modes = Modes::default();
    for case in cases {
        let mut state = InputState::new();
        for &(input, packet) in case {
            state.receive(InputId(input), packet);
        }
        state.release_all(InputId(1));
        let said = said_ahead(&state);
        let stream: Vec<Ump> = case.iter().map(|&(_, packet)| packet).collect();
        for then in [&[][..], &next] {
            assert_eq!(
                chased(modes, &[&said[..], then].concat()),
                chased(modes, &[&stream[..], then].concat()),
                "{case:08X?} said as {said:08X?}"
            );
        }
    }
}

/// A note has one value of each kind, so the later one holds whichever input set it.
#[test]
fn a_value_of_a_note_is_the_notes_whichever_input_set_it() {
    let strike = Ump::masked([0x4090_3C00, 0x8000_0000, 0, 0]);
    let bend = |value: u32| Ump::masked([0x4060_3C00, value, 0, 0]);
    let mut state = InputState::new();
    state.receive(InputId(0), strike);
    state.receive(InputId(0), bend(0xA000_0000));
    state.receive(InputId(1), bend(0x2000_0000));
    assert_eq!(said_ahead(&state), [strike, bend(0x2000_0000)]);
}

/// Data increments and relative controllers have one place for each parameter, and no number of
/// them takes the place of a key or a pedal.
#[test]
fn steps_have_one_place_for_each_parameter() {
    let select = [control(101, 0), control(100, 1)];
    let (up, down) = (control(96, 0), control(97, 0));
    let mut state = InputState::new();
    for &packet in select.iter() {
        state.receive(InputId(0), packet);
    }
    for _ in 0..2 * InputState::CAPACITY {
        state.receive(InputId(0), up);
    }
    state.receive(InputId(0), control(64, 127));
    state.receive(InputId(0), on(60));
    assert_eq!(state.losses().lost, 0);

    // What is left of steps up and down.
    let steps = [&select[..], &[up, up, up, down]].concat();
    let left = [&select[..], &[up, up], &select[..]].concat();
    assert_eq!(said_after(&steps), left);
    let none = [&select[..], &[up, down]].concat();
    assert_eq!(said_after(&none), select);

    // A MIDI 2.0 relative controller says their sum.
    let relative = |by: i32| Ump::masked([0x4040_0001, by as u32, 0, 0]);
    let packets = [relative(5), relative(7), relative(-2)];
    assert_eq!(said_after(&packets), [relative(10)]);
}

#[test]
fn keys_and_pedals_keep_their_places_in_a_full_state() {
    let mut state = InputState::new();
    for thing in 0..=InputState::CAPACITY as u32 {
        let (channel, note, index) = (thing / (128 * 8), thing / 8 % 128, thing % 8);
        let word = 0x4000_0000 | channel << 16 | note << 8 | index;
        state.receive(InputId(0), Ump::masked([word, thing, 0, 0]));
    }
    assert_eq!(state.losses().lost, 1);
    state.receive(InputId(0), control(64, 127));
    state.receive(InputId(0), on(60));
    assert_eq!(state.losses().lost, 1);
}

/// A receiver has one selection for a Channel, whichever input made it.
#[test]
fn data_entry_of_one_input_goes_to_the_parameter_that_another_chose() {
    let mut state = InputState::new();
    state.receive(InputId(0), control(101, 0));
    state.receive(InputId(0), control(100, 1));
    state.receive(InputId(1), control(6, 64));
    let said = said_ahead(&state);
    let select = [control(101, 0), control(100, 1)];
    assert_eq!(said, [&select[..], &[control(6, 64)], &select[..]].concat());
}

/// Steps on both sides of a Data Entry LSB are added up each on its own side of it.
#[test]
fn a_data_entry_lsb_ends_the_sum_of_the_steps_before_it() {
    let select = [control(101, 0), control(100, 1)];
    let (msb, lsb) = (control(6, 64), control(38, 5));
    let (up, down) = (control(96, 0), control(97, 0));
    let relative = |by: i32| Ump::masked([0x4040_0001, by as u32, 0, 0]);
    for steps in [
        vec![msb, up, lsb, up],
        vec![up, lsb, up],
        vec![msb, up, up, lsb, down, lsb, up],
        vec![msb, down, select[0], select[1], lsb, down],
        vec![msb, relative(4096), lsb, relative(4096)],
        vec![msb, up, lsb, up, control(6, 3)],
    ] {
        let packets = [&select[..], &steps].concat();
        let said = said_after(&packets);
        let modes = Modes::default();
        assert_eq!(
            chased(modes, &said),
            chased(modes, &packets),
            "{packets:08X?} said as {said:08X?}"
        );
    }
    // And from another input than the steps.
    let mut state = InputState::new();
    for packet in [select[0], select[1], msb, up] {
        state.receive(InputId(0), packet);
    }
    state.receive(InputId(1), lsb);
    state.receive(InputId(0), up);
    let packets = [&select[..], &[msb, up, lsb, up]].concat();
    let modes = Modes::default();
    assert_eq!(chased(modes, &said_ahead(&state)), chased(modes, &packets));
}

/// What a receiver was told before the take, by some other song: controllers, pressure, the
/// wheel, a bank and a program, and two parameters.
fn told_by_another_song(random: &mut Random) -> Vec<Ump> {
    let mut packets = Vec::new();
    for _ in 0..random.below(12) {
        let channel = random.one_of(&[0, 1, 2, 15]);
        let value = random.one_of(&[0, 1, 5, 64, 127]);
        let head = |status: u32| 0x2000_0000 | status << 20 | channel << 16;
        let control = |number: u32, value: u32| head(0xB) | number << 8 | value;
        let words = match random.below(6) {
            0 => vec![control(random.one_of(&[1, 7, 10, 11, 64, 66, 74]), value)],
            1 => vec![head(0xD) | value << 8],
            2 => vec![head(0xE) | value << 8 | value],
            3 => vec![
                control(0, value),
                control(32, value),
                head(0xC) | value << 8,
            ],
            kind => {
                let [msb, lsb] = if kind == 4 { [101, 100] } else { [99, 98] };
                let index = random.one_of(&[0, 1, 2]);
                vec![control(msb, 0), control(lsb, index), control(6, value)]
            }
        };
        packets.extend(words.into_iter().map(|word| Ump::masked([word, 0, 0, 0])));
    }
    packets
}

/// The same as [`what_is_said_ahead_brings_a_receiver_where_everything_did`], for an instrument
/// that does not stand at its start: what is said ahead moves what the inputs moved, and nothing
/// else. It fails where a rule of the receiver changes and the state does not.
#[test]
fn what_is_said_ahead_does_the_same_to_an_instrument_that_stands_elsewhere() {
    let level = Level2::new().with_recommended_ignores(false);
    let modes = [
        Modes::GeneralMidi(GeneralMidi::Level2(level)),
        Modes::default(),
    ];
    let mut random = Random(0x0DD5);
    for round in 0..4000 {
        let before = told_by_another_song(&mut random);
        // The take begins with a whole parameter number and bank on each Channel: with half a
        // number, the other half is the instrument's, and a MIDI 1.0 program with no Bank
        // Select before it takes the instrument's bank. The state knows neither.
        let mut packets: Vec<Ump> = [0, 1, 2, 15]
            .into_iter()
            .flat_map(|channel: u32| {
                [99 << 8, 98 << 8 | 1, 101 << 8, 100 << 8 | 1, 0, 32 << 8]
                    .map(|cc| Ump::masked([0x20B0_0000 | channel << 16 | cc, 0, 0, 0]))
            })
            .collect();
        packets.extend((0..random.below(30) + 1).flat_map(|_| messages(&mut random)));
        let mut state = InputState::new();
        for &packet in &packets {
            state.receive(InputId(0), packet);
        }
        let said = said_ahead(&state);
        for modes in modes {
            assert_eq!(
                chased(modes, &[&before[..], &said].concat()),
                chased(modes, &[&before[..], &packets].concat()),
                "round {round}: after {before:08X?}, {packets:08X?} said as {said:08X?}"
            );
        }
    }
}

/// Omni and mono are kept for an instrument that another song left in the other mode.
#[test]
fn a_mode_set_back_is_said_to_an_instrument_in_the_other() {
    for (left_in, packets) in [
        (control(124, 0), [control(124, 0), control(125, 0)]),
        (control(126, 1), [control(126, 1), control(127, 0)]),
    ] {
        let said = said_after(&packets);
        let modes = Modes::default();
        assert_eq!(
            chased(modes, &[&[left_in][..], &said].concat()),
            chased(modes, &[&[left_in][..], &packets].concat()),
            "{packets:08X?} said as {said:08X?}"
        );
    }
}

/// A General MIDI System On in two packets, of `first` of its four bytes and the rest.
fn general_midi_on_in_two(first: usize) -> [Ump; 2] {
    let bytes = [0x7E, 0x7F, 0x09, 0x01];
    let (start, end) = bytes.split_at(first);
    [(1, start), (3, end)].map(|(status, bytes): (u32, &[u8])| {
        let byte = |at: usize| u32::from(bytes.get(at).copied().unwrap_or(0));
        let count = bytes.len() as u32;
        let head = 0x3000_0000 | status << 20 | count << 16 | byte(0) << 8 | byte(1);
        let rest = byte(2) << 24 | byte(3) << 16;
        Ump::masked([head, rest, 0, 0])
    })
}

#[test]
fn general_midi_on_in_several_packets_forgets_what_was_set() {
    for first in [2, 1] {
        let [start, end] = general_midi_on_in_two(first);
        let before = [control(7, 1), on(60)];
        let after = [control(1, 2)];
        let packets = [&before[..], &[start, end], &after].concat();
        assert_eq!(said_after(&packets), after, "split after {first}");
        // Half of it forgets nothing, and another message of its Group ends it.
        let cut = [&before[..], &[start], &after, &[end]].concat();
        assert_eq!(said_after(&cut).len(), 3, "split after {first}");
    }
}

/// A packet of another input does not end a message, and a clone has it as far as it got.
#[test]
fn a_message_part_way_through_belongs_to_its_input() {
    let [start, end] = general_midi_on_in_two(2);
    let mut state = InputState::new();
    state.receive(InputId(0), control(7, 1));
    state.receive(InputId(0), start);
    let mut copy = state.clone();
    state.receive(InputId(1), control(1, 2));
    state.receive(InputId(0), end);
    assert_eq!(said_ahead(&state), []);
    copy.receive(InputId(0), end);
    assert_eq!(said_ahead(&copy), []);
}

/// The instrument keeps what was set for a single note, so an input that is unplugged leaves it
/// there for the next note of that number.
#[test]
fn a_value_of_a_note_stays_when_its_input_is_let_go() {
    let bend = Ump::masked([0x4060_3C00, 0xA000_0000, 0, 0]);
    let strike = Ump::masked([0x4090_3C00, 0x8000_0000, 0, 0]);
    let mut state = InputState::new();
    state.receive(InputId(0), strike);
    state.receive(InputId(0), bend);
    state.release_all(InputId(0));
    assert_eq!(said_ahead(&state), [bend]);
    state.receive(InputId(1), strike);
    let said = said_ahead(&state);
    assert!(said.contains(&bend), "{said:08X?}");

    // Until a Per-Note Management message resets the note, from whichever input.
    state.receive(InputId(1), Ump::masked([0x40F0_3C01, 0, 0, 0]));
    let said = said_ahead(&state);
    assert!(!said.contains(&bend), "{said:08X?}");
}

/// An instrument may have values of its own for a note, which the reset takes away.
#[test]
fn a_per_note_management_reset_is_said_ahead() {
    let reset = Ump::masked([0x40F0_3C01, 0, 0, 0]);
    let detach_and_reset = Ump::masked([0x40F0_3C03, 0, 0, 0]);
    let bend = Ump::masked([0x4060_3C00, 0xA000_0000, 0, 0]);
    assert_eq!(said_after(&[reset]), [reset]);
    assert_eq!(said_after(&[detach_and_reset]), [reset]);
    assert_eq!(said_after(&[bend, reset]), [reset]);
    assert_eq!(said_after(&[reset, bend]), [reset, bend]);
}

/// Reset All Controllers puts poly pressure at 0 (RP-015), so none follows a key that is down.
#[test]
fn poly_pressure_from_before_a_reset_all_controllers_is_not_said_again() {
    let strike = Ump::masked([0x2090_3C64, 0, 0, 0]);
    let pressure = Ump::masked([0x20A0_3C50, 0, 0, 0]);
    let said = said_after(&[strike, pressure, control(121, 0)]);
    assert!(!said.contains(&pressure), "{said:08X?}");
    let said = said_after(&[strike, control(121, 0), pressure]);
    assert!(said.contains(&pressure), "{said:08X?}");
}

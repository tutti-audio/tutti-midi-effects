//! [`InputState`]: what the inputs of a player have set and hold down.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use tutti_midi1::U7;
use tutti_midi1::channel_voice as midi1;
use tutti_midi1::control_change::ControllerNumber;
use tutti_midi1::system::{self, RealTime};
use tutti_ump::midi2::{ChannelVoice, ControlValue, PerNoteManagement};
use tutti_ump::reserved::MaybeReserved;
use tutti_ump::{Address, Group, Message, MessageType, Ump};
use tutti_units::Losses;
use tutti_universal_sysex::universal::{self, NonRealTime, Packet, Universal};

/// Which input a message came from: a keyboard, or anything else that plays.
///
/// The app numbers its inputs. What one of them holds down is its own, so that it can be let go
/// when that one is unplugged ([`InputState::release_all`]).
///
/// # Examples
///
/// ```
/// use tutti_midi_effects::InputId;
///
/// let keyboard = InputId(0);
/// let pads = InputId(1);
/// assert_ne!(keyboard, pads);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InputId(pub u32);

/// What the inputs have set and hold down: pedals, controllers, pitch bend, pressure, programs,
/// registered and assignable parameters, MPE zones and the keys that are down.
///
/// A [`ClipRecorder`](crate::ClipRecorder) begins with it, so that a pedal that was down before the
/// recording is down in the take. Give it every message of every input, recording or not.
///
/// It keeps the last message of each thing that was set, in the order they came, and nothing for
/// what was never set, so an input that is not used costs next to nothing. Of the steps of a
/// parameter it keeps what they add up to: the sum of MIDI 2.0's relative controllers, and at most
/// 127 more Data Increments than Decrements, or the other way; those up to the last Data Entry LSB
/// are added up apart from those after it. Steps past the end of a parameter's range are added up
/// as well, so a value that was held at its end can come out lower than on the instrument, and of
/// the LSBs only the last is kept, so the steps before it can carry into the MSB, or borrow from
/// it, where they did not on the instrument, and the other way round. It keeps at most
/// [`CAPACITY`](Self::CAPACITY) keys and pedals, and as many other things; further ones are
/// [lost](Self::losses). It allocates, so keep it where the messages are received and not on the
/// audio thread.
///
/// The parameter that data entry goes to is one for each Channel, whichever input chose it, as a
/// receiver of all of them has it. So are the bank and the program: where two keyboards on one
/// Channel choose sounds in turn, the instrument plays both with the sound chosen last, and that
/// is what is said ahead, also once the keyboard that chose it is let go. A Bank Select of one and
/// then a Program Change of the other give that program of that bank. What is set for a single note
/// is the note's in the same way.
///
/// A System Reset and a General MIDI System On or Off forget what was set in their Group, the
/// General MIDI message also when it comes in several packets. Other System Exclusive settings, such
/// as a tuning or the master volume, are not kept.
///
/// A clone has a General MIDI System message that is part way through, so that the rest of it
/// forgets the same there.
///
/// # Examples
///
/// ```
/// use tutti_midi_effects::{InputId, InputState};
/// # use tutti_midi_effects::tutti_ump::Ump;
/// # // A MIDI 1.0 sustain pedal down.
/// # let pedal = Ump::masked([0x20B0_407F, 0, 0, 0]);
///
/// let mut state = InputState::new();
/// state.receive(InputId(0), pedal);
/// assert_eq!(state.losses().lost, 0);
/// ```
#[derive(Debug, Default)]
pub struct InputState {
    /// The last message of each thing that is set, and of each key that is down.
    set: BTreeMap<Key, Setting>,
    /// The parameter that the data entry of each Group and Channel goes to.
    selections: BTreeMap<(u8, u8), Selection>,
    /// How many messages were kept: each has its number, which gives their order.
    count: u64,
    lost: u64,
    /// The System Exclusive message of each input and Group that is part way through.
    partial_messages: BTreeMap<(InputId, u8), Partial>,
}

/// The most packets of a message part way through that a copy takes along: more than a General
/// MIDI System message, of four bytes, is split into.
const COPIED_PACKETS: usize = 8;

/// A System Exclusive message part way through: its reader, and its packets so far while they
/// are few enough that it may be a General MIDI System message.
#[derive(Debug)]
struct Partial {
    reader: universal::Reader,
    packets: [Ump; COPIED_PACKETS],
    len: usize,
}

impl Partial {
    fn new(group: Group, first: Ump) -> Self {
        Self {
            reader: universal::Reader::for_any_device(group),
            packets: [first; COPIED_PACKETS],
            len: 0,
        }
    }

    fn read_packet(&mut self, packet: Ump) -> Option<Packet<'_>> {
        if let Some(place) = self.packets.get_mut(self.len) {
            *place = packet;
        }
        self.len = self.len.saturating_add(1);
        self.reader.read_packet(packet)
    }

    /// A reader of its own that has read the same, or `None` if the message is too long to be
    /// one that forgets anything.
    fn copy(&self, group: Group) -> Option<Self> {
        let packets = self.packets.get(..self.len)?;
        let mut copy = Self::new(group, *packets.first()?);
        for &packet in packets {
            let _ = copy.read_packet(packet);
        }
        Some(copy)
    }
}

impl Clone for InputState {
    /// Copies what is set, and a General MIDI System message that is part way through.
    fn clone(&self) -> Self {
        Self {
            set: self.set.clone(),
            selections: self.selections.clone(),
            count: self.count,
            lost: self.lost,
            partial_messages: self
                .partial_messages
                .iter()
                .filter_map(|(&(source, group), partial)| {
                    Some(((source, group), partial.copy(Group::new(group)?)?))
                })
                .collect(),
        }
    }
}

/// What a message sets: a later message with the same key says it anew.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    source: InputId,
    group: u8,
    channel: u8,
    subject: Subject,
}

impl Key {
    /// The key of `subject`, set by `source`. A Channel has one bank and one program, and each
    /// of its notes one value of each kind, whichever input sets them, so theirs do not tell the
    /// inputs apart.
    fn new(source: InputId, group: u8, channel: u8, subject: Subject) -> Self {
        let is_of_the_channel = matches!(
            subject,
            Subject::Controller(0 | 32) | Subject::Program | Subject::PerNote { .. }
        );
        Self {
            source: if is_of_the_channel {
                InputId(0)
            } else {
                source
            },
            group,
            channel,
            subject,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Subject {
    Controller(u8),
    Program,
    /// A value of a registered or assignable parameter.
    Parameter {
        assignable: bool,
        bank: u8,
        index: u8,
        /// Which of the messages that set values: Data Entry MSB or LSB, or MIDI 2.0's.
        part: u8,
        /// The member channels of an MPE zone, as zones of other sizes are set apart.
        members: u8,
    },
    Pressure,
    Bend,
    /// What the steps of a parameter add up to.
    Step {
        assignable: bool,
        bank: u8,
        index: u8,
        /// Whether they are MIDI 2.0's relative controller, not Data Increment and Decrement.
        is_relative: bool,
        /// Whether they came before the last Data Entry LSB of the parameter.
        is_before_lsb: bool,
    },
    Note(u8),
    PerNote {
        note: u8,
        value: PerNoteValue,
    },
}

/// Which of the values that a single note has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PerNoteValue {
    /// A registered per-note controller, by its number.
    Registered(u8),
    /// An assignable per-note controller, by its number.
    Assignable(u8),
    PitchBend,
    Pressure,
    /// A Per-Note Management message that put the note's values back.
    Reset,
}

/// The most messages of one thing: the two that select a bank, a program that takes it, and
/// one that leaves it.
const PACKETS: usize = 4;

/// The message of a thing that is set, with those that it needs before it, such as the selection
/// of a parameter.
#[derive(Clone, Copy, Debug)]
struct Setting {
    order: u64,
    packets: [Ump; PACKETS],
    len: usize,
    /// How often the last packet is sent: more than once for Data Increments and Decrements.
    times: u8,
}

impl Setting {
    fn packets(&self) -> &[Ump] {
        self.packets.get(..self.len).unwrap_or(&[])
    }

    /// The packets as they are to be sent.
    fn said(&self) -> impl Iterator<Item = Ump> {
        let again = usize::from(self.times).saturating_sub(1);
        let again = core::iter::repeat_n(self.last(), again);
        self.packets().iter().copied().chain(again)
    }

    fn last(&self) -> Ump {
        self.packets().last().copied().unwrap_or(self.packets[0])
    }
}

/// The messages that selected a registered (`[0]`) and an assignable (`[1]`) parameter, each by
/// its two halves.
#[derive(Clone, Copy, Debug, Default)]
struct Selection {
    halves: [[Option<Ump>; 2]; 2],
    is_assignable: bool,
    /// The number of its latest message.
    order: u64,
}

impl Selection {
    fn packets(&self) -> impl Iterator<Item = Ump> {
        let [registered, assignable] = self.halves;
        let ordered = if self.is_assignable {
            [registered, assignable]
        } else {
            [assignable, registered]
        };
        ordered.into_iter().flatten().flatten()
    }

    /// Takes `packet`, the Control Change `controller` that selects half of a parameter's number.
    fn select(&mut self, controller: u8, packet: Ump) {
        // 99 and 98 are assignable, 101 and 100 registered.
        self.is_assignable = controller < 100;
        let half = usize::from(controller == 98 || controller == 100);
        self.halves[usize::from(self.is_assignable)][half] = Some(packet);
    }

    /// The number of the parameter selected, in its two halves: 127 where none was given.
    fn parameter(&self) -> (u8, u8) {
        let [msb, lsb] = self.halves[usize::from(self.is_assignable)];
        let number = |half: Option<Ump>| {
            half.and_then(control_change)
                .map_or(127, |(_, _, value)| value)
        };
        (number(msb), number(lsb))
    }
}

pub(crate) fn is_voice(packet: Ump) -> bool {
    matches!(
        packet.message_type(),
        MessageType::Midi1ChannelVoice | MessageType::Midi2ChannelVoice
    )
}

/// The channel voice message of `packet`, with the Group and Channel it is for.
fn channel_voice(packet: Ump) -> Option<(Address, Message)> {
    let message = packet.decode().ok()?;
    match message {
        Message::Midi1ChannelVoice(to, _) | Message::Midi2ChannelVoice(to, _) => {
            Some((to, message))
        }
        _ => None,
    }
}

/// The Control Change that `packet` is, of either protocol, with its value in the seven bits of
/// MIDI 1.0.
fn control_change(packet: Ump) -> Option<(Address, u8, u8)> {
    match packet.decode().ok()? {
        Message::Midi1ChannelVoice(to, midi1::Message::ControlChange { controller, value }) => {
            Some((to, controller.get(), value.get()))
        }
        Message::Midi2ChannelVoice(to, ChannelVoice::ControlChange { controller, value }) => {
            Some((to, controller.get(), value.to_u7().get()))
        }
        _ => None,
    }
}

/// The Group, Channel and number of the note that `packet` is a Note On, a Note Off or a per-note
/// message of.
pub(crate) fn note_key(packet: Ump) -> Option<(u8, u8, u8)> {
    let (to, message) = channel_voice(packet)?;
    // A Portamento Control names a note too, and is about the channel.
    if control_change(packet).is_some() {
        return None;
    }
    let note = message.named_note()?;
    Some((to.group.get(), to.channel.get(), note.get()))
}

/// Returns whether `packet` starts a note.
pub(crate) fn is_note_on(packet: Ump) -> bool {
    channel_voice(packet).is_some_and(|(_, message)| message.started_note().is_some())
}

/// Returns the Note Off that ends the note that `on` started, or `None` if it starts none.
pub(crate) fn note_off_ending(on: Ump) -> Option<Ump> {
    on.decode().ok()?.to_note_off().map(Ump::from)
}

/// The Control Change `packet` with `controller` for its own, in the protocol and with the value
/// it has.
fn with_controller(packet: Ump, controller: ControllerNumber) -> Ump {
    match packet.decode() {
        Ok(Message::Midi1ChannelVoice(to, midi1::Message::ControlChange { value, .. })) => {
            let message = midi1::Message::control_change(controller, value);
            Ump::from(Message::midi1(to, message))
        }
        Ok(Message::Midi2ChannelVoice(to, ChannelVoice::ControlChange { value, .. })) => {
            let message = ChannelVoice::control_change(controller, value);
            Ump::from(Message::midi2(to, message))
        }
        _ => packet,
    }
}

/// Returns a Control Change in the protocol of `packet` and for its Channel: `controller` with
/// `value`, 0 or 127.
fn control_like(packet: Ump, to: Address, controller: u8, value: u8) -> Ump {
    let number = ControllerNumber::new(controller).unwrap_or(ControllerNumber::DAMPER_PEDAL);
    let message = if packet.message_type() == MessageType::Midi2ChannelVoice {
        let value = if value == 0 {
            ControlValue::MIN
        } else {
            ControlValue::MAX
        };
        Message::midi2(to, ChannelVoice::control_change(number, value))
    } else {
        let value = U7::new(value).unwrap_or(U7::MAX);
        Message::midi1(to, midi1::Message::control_change(number, value))
    };
    Ump::from(message)
}

/// The pedals that keep sounding notes: sustain, sostenuto, soft, legato and hold 2.
const PEDALS: [u8; 5] = [64, 66, 67, 68, 69];

/// What a message of one input did to the keys that are down.
pub(crate) enum Keys {
    Unchanged,
    /// Every key of the input on the message's channel, or in its whole Group, was let go.
    LetGo {
        channel: Option<u8>,
    },
}

impl InputState {
    /// The most keys and pedals that are kept, and the most other things that are set.
    pub const CAPACITY: usize = 4096;

    /// Creates a state of inputs that have set nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::InputState;
    ///
    /// assert_eq!(InputState::new().losses().lost, 0);
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes a message of the input `source`.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{InputId, InputState};
    /// # use tutti_midi_effects::tutti_ump::Ump;
    /// # // A MIDI 1.0 Note On of middle C.
    /// # let note_on = Ump::masked([0x2090_3C64, 0, 0, 0]);
    ///
    /// let mut state = InputState::new();
    /// state.receive(InputId(0), note_on);
    /// ```
    pub fn receive(&mut self, source: InputId, packet: Ump) {
        let _ = self.take(source, packet);
    }

    /// Lets go of what the input `source` holds: its keys are up, and so are its pedals, but for
    /// one that another input holds down too. For an input that was unplugged, or one of which
    /// messages were lost. Its controllers and pitch bend stay, and so does what it set for single
    /// notes, which the instrument keeps for the next note of that number.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{InputId, InputState};
    ///
    /// let mut state = InputState::new();
    /// state.release_all(InputId(0));
    /// ```
    pub fn release_all(&mut self, source: InputId) {
        self.set
            .retain(|key, _| key.source != source || !matches!(key.subject, Subject::Note(_)));
        for (_, lift, down) in self.pedals_down(Some(source)) {
            if !self.another_input_holds(source, down) {
                let _ = self.take(source, lift);
            } else if let Some((to, controller, _)) = control_change(down) {
                self.set.remove(&Key {
                    source,
                    group: to.group.get(),
                    channel: to.channel.get(),
                    subject: Subject::Controller(controller),
                });
            }
        }
        self.partial_messages.retain(|&(of, _), _| of != source);
    }

    /// Whether an input other than `source` holds down the pedal that `down` put down.
    fn another_input_holds(&self, source: InputId, down: Ump) -> bool {
        let pedal = |packet| control_change(packet).map(|(to, controller, _)| (to, controller));
        self.pedals_down(None)
            .iter()
            .any(|&(of, _, other)| of != source && pedal(other) == pedal(down))
    }

    /// The messages that lift what only `source` holds down.
    pub(crate) fn lifts_of(&self, source: InputId) -> Vec<Ump> {
        self.pedals_down(Some(source))
            .into_iter()
            .filter(|&(_, _, down)| !self.another_input_holds(source, down))
            .map(|(_, lift, _)| lift)
            .collect()
    }

    /// Returns how many things were lost because the state was full.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::InputState;
    ///
    /// assert_eq!(InputState::new().losses().lost, 0);
    /// ```
    #[must_use]
    pub fn losses(&self) -> Losses {
        Losses::lost(self.lost)
    }

    /// Takes a message, and returns what it did to the keys that are down.
    pub(crate) fn take(&mut self, source: InputId, packet: Ump) -> Keys {
        let is_reset = self.completes_reset(source, packet);
        if is_voice(packet) {
            return self.take_voice(source, packet);
        }
        match packet.group() {
            Some(group) if is_reset => {
                self.forget(group.get());
                Keys::LetGo { channel: None }
            }
            _ => Keys::Unchanged,
        }
    }

    /// Reads `packet` of `source` as far as the messages of several packets go, and returns
    /// whether it is one that [forgets](Self::forget) its Group, or ends one: a System Reset, or a
    /// General MIDI System On or Off.
    ///
    /// Call it once for a packet. It forgets nothing itself, so that the caller can still ask what
    /// is down.
    pub(crate) fn completes_reset(&mut self, source: InputId, packet: Ump) -> bool {
        let Some(group) = packet.group() else {
            return false;
        };
        let message = (source, group.get());
        if is_system_reset(packet) {
            self.partial_messages.remove(&message);
            return true;
        }
        // Another message of the Group ends one that is part way through (M2-104 7.7.1).
        let is_sysex = packet.message_type() == MessageType::SysEx7;
        if !is_sysex && !self.partial_messages.contains_key(&message) {
            return false;
        }
        let partial = self
            .partial_messages
            .entry(message)
            .or_insert_with(|| Partial::new(group, packet));
        let is_general_midi = matches!(
            partial.read_packet(packet),
            Some(Packet::Universal(read))
                if matches!(read.message, Universal::NonRealTime(NonRealTime::GeneralMidi(_)))
        );
        if !partial.reader.is_receiving() {
            self.partial_messages.remove(&message);
        }
        is_general_midi
    }

    /// Forgets what was set in `group`.
    pub(crate) fn forget(&mut self, group: u8) {
        self.set.retain(|key, _| key.group != group);
        self.selections.retain(|&(of, _), _| of != group);
    }

    fn take_voice(&mut self, source: InputId, packet: Ump) -> Keys {
        let Some((to, message)) = channel_voice(packet) else {
            return Keys::Unchanged;
        };
        let (group, channel) = (to.group.get(), to.channel.get());
        let key = |subject| Key::new(source, group, channel, subject);
        if let Some((_, note)) = message.ended_note() {
            self.set.remove(&key(Subject::Note(note.get())));
            return Keys::Unchanged;
        }
        if let Some((_, note)) = message.started_note() {
            self.strike(key(Subject::Note(note.get())), packet);
            return Keys::Unchanged;
        }
        match message {
            Message::Midi1ChannelVoice(_, voice) => match voice {
                midi1::Message::PolyphonicKeyPressure { note, .. } => {
                    self.keep_per_note(key, note.get(), PerNoteValue::Pressure, packet);
                }
                midi1::Message::ControlChange { controller, value } => {
                    return self.take_control(source, packet, to, controller.get(), value.get());
                }
                midi1::Message::ProgramChange(_) => self.keep_program(key, packet, false, false),
                midi1::Message::ChannelPressure(_) => self.keep(key(Subject::Pressure), &[packet]),
                midi1::Message::PitchBend(_) => self.keep(key(Subject::Bend), &[packet]),
                midi1::Message::NoteOn { .. } | midi1::Message::NoteOff { .. } => {}
            },
            Message::Midi2ChannelVoice(_, voice) => match voice {
                ChannelVoice::PolyPressure { note, .. } => {
                    self.keep_per_note(key, note.get(), PerNoteValue::Pressure, packet);
                }
                ChannelVoice::PerNotePitchBend { note, .. } => {
                    self.keep_per_note(key, note.get(), PerNoteValue::PitchBend, packet);
                }
                ChannelVoice::RegisteredPerNoteController {
                    note, controller, ..
                } => {
                    let number = match controller {
                        MaybeReserved::Value(named) => named.number(),
                        MaybeReserved::Reserved(number) => number.get(),
                    };
                    let value = PerNoteValue::Registered(number);
                    self.keep_per_note(key, note.get(), value, packet);
                }
                ChannelVoice::AssignablePerNoteController {
                    note, controller, ..
                } => {
                    let value = PerNoteValue::Assignable(controller);
                    self.keep_per_note(key, note.get(), value, packet);
                }
                // With its reset flag the note's values are gone, whichever input set them.
                ChannelVoice::PerNoteManagement { note, management } if management.resets() => {
                    self.set.retain(|of, _| {
                        (of.group, of.channel) != (group, channel)
                            || !matches!(of.subject, Subject::PerNote { note: of, .. }
                                if of == note.get())
                    });
                    // Said ahead for an instrument that has values of its own for the note,
                    // and without the flag that detaches a note that sounds.
                    let reset = PerNoteManagement::Reset.voice(note);
                    let reset = Ump::from(Message::midi2(to, reset));
                    self.keep_per_note(key, note.get(), PerNoteValue::Reset, reset);
                }
                ChannelVoice::RegisteredController { controller, value } => {
                    let number = (false, controller.bank().get(), controller.index().get());
                    // The MPE Configuration Message (RPN 0/6).
                    let is_zone = (number.1, number.2) == (0, 6);
                    let members = if is_zone { value.to_u7().get() } else { 0 };
                    self.keep_value(key, number, members, packet);
                }
                ChannelVoice::AssignableController {
                    controller,
                    value: _,
                } => {
                    let number = (true, controller.bank().get(), controller.index().get());
                    self.keep_value(key, number, 0, packet);
                }
                ChannelVoice::RelativeRegisteredController { controller, data } => {
                    let subject = Subject::Step {
                        assignable: false,
                        bank: controller.bank().get(),
                        index: controller.index().get(),
                        is_relative: true,
                        is_before_lsb: false,
                    };
                    self.add_relative(key(subject), to, data, |data| {
                        ChannelVoice::RelativeRegisteredController { controller, data }
                    });
                }
                ChannelVoice::RelativeAssignableController { controller, data } => {
                    let subject = Subject::Step {
                        assignable: true,
                        bank: controller.bank().get(),
                        index: controller.index().get(),
                        is_relative: true,
                        is_before_lsb: false,
                    };
                    self.add_relative(key(subject), to, data, |data| {
                        ChannelVoice::RelativeAssignableController { controller, data }
                    });
                }
                ChannelVoice::ControlChange { controller, value } => {
                    let value = value.to_u7().get();
                    return self.take_control(source, packet, to, controller.get(), value);
                }
                ChannelVoice::ProgramChange { bank, .. } => {
                    self.keep_program(key, packet, true, bank.is_some());
                }
                ChannelVoice::ChannelPressure(_) => self.keep(key(Subject::Pressure), &[packet]),
                ChannelVoice::PitchBend(_) => self.keep(key(Subject::Bend), &[packet]),
                ChannelVoice::PerNoteManagement { .. }
                | ChannelVoice::NoteOn { .. }
                | ChannelVoice::NoteOff { .. } => {}
            },
            _ => {}
        }
        Keys::Unchanged
    }

    /// Keeps the Note On `packet` of the key `note`.
    fn strike(&mut self, note: Key, packet: Ump) {
        self.keep(note, &[packet]);
        // The note that sounds is the latest struck, whichever inputs hold the key.
        if let Some(&struck) = self.set.get(&note) {
            for (of, setting) in &mut self.set {
                if (of.group, of.channel, of.subject) == (note.group, note.channel, note.subject) {
                    *setting = struck;
                }
            }
        }
    }

    fn keep_per_note(
        &mut self,
        key: impl Fn(Subject) -> Key,
        note: u8,
        value: PerNoteValue,
        packet: Ump,
    ) {
        self.keep(key(Subject::PerNote { note, value }), &[packet]);
    }

    /// Keeps a MIDI 2.0 value of a parameter, given as whether it is assignable, its bank and
    /// its index.
    fn keep_value(
        &mut self,
        key: impl Fn(Subject) -> Key,
        (assignable, bank, index): (bool, u8, u8),
        members: u8,
        packet: Ump,
    ) {
        let subject = Subject::Parameter {
            assignable,
            bank,
            index,
            part: 0,
            members,
        };
        self.drop_steps(key(subject));
        self.keep(key(subject), &[packet]);
    }

    /// Adds `data` to the relative controller kept at `key`, which `message` writes.
    fn add_relative(
        &mut self,
        key: Key,
        to: Address,
        data: i32,
        message: impl Fn(i32) -> ChannelVoice,
    ) {
        let before = self.set.get(&key).map_or(0, relative_data);
        let sum = before.saturating_add(data);
        self.keep(key, &[Ump::from(Message::midi2(to, message(sum)))]);
    }

    /// Keeps the Program Change `packet` with what gives it its bank.
    fn keep_program(
        &mut self,
        key: impl Fn(Subject) -> Key,
        packet: Ump,
        is_midi2: bool,
        names_bank: bool,
    ) {
        let mut packets = Vec::with_capacity(PACKETS);
        // A MIDI 1.0 program takes the bank that the controllers selected.
        if !is_midi2 {
            for controller in [0, 32] {
                let setting = self.set.get(&key(Subject::Controller(controller)));
                packets.extend(setting.map(Setting::last));
            }
        }
        if !names_bank && packets.is_empty() {
            // The bank stays what the program before made it.
            if let Some(before) = self.set.get(&key(Subject::Program)) {
                packets.extend_from_slice(before.packets());
                // A program there that neither named a bank nor took one from
                // the controllers says nothing of it.
                let before_it = packets.len().checked_sub(2);
                let before_it = before_it.and_then(|at| packets.get(at));
                let takes = before_it.is_some_and(|&packet| control_change(packet).is_some());
                let leaves = packets
                    .last()
                    .is_some_and(|&last| says_no_bank(last, takes));
                if leaves {
                    packets.pop();
                }
            }
        }
        packets.push(packet);
        self.keep(key(Subject::Program), &packets);
    }

    fn take_control(
        &mut self,
        source: InputId,
        packet: Ump,
        to: Address,
        controller: u8,
        value: u8,
    ) -> Keys {
        let (group, channel) = (to.group.get(), to.channel.get());
        let is_midi2 = packet.message_type() == MessageType::Midi2ChannelVoice;
        let key = |subject| Key::new(source, group, channel, subject);
        let channel_key = (group, channel);
        // A MIDI 2.0 receiver ignores bank select, data entry and the selection of a parameter
        // as Control Changes: it has messages of their own for them.
        if is_midi2 && matches!(controller, 0 | 6 | 32 | 38 | 98..=101) {
            return Keys::Unchanged;
        }
        match controller {
            // The halves of a parameter's number.
            98..=101 => {
                let selection = self.selections.entry(channel_key).or_default();
                selection.select(controller, packet);
                selection.order = self.count;
                self.count += 1;
            }
            // A MIDI 2.0 receiver takes no step from a Control Change: it has the relative
            // controllers for that. To it 96 and 97 are controllers like any other.
            96 | 97 if is_midi2 => self.keep(key(Subject::Controller(controller)), &[packet]),
            // Data entry, and its increment and decrement.
            6 | 38 | 96 | 97 => {
                let selection = self.selections.get(&channel_key).copied();
                let selection = selection.unwrap_or_default();
                let (bank, index) = selection.parameter();
                if (bank, index) == (127, 127) {
                    return Keys::Unchanged;
                }
                let is_zone =
                    !selection.is_assignable && (bank, index) == (0, 6) && controller == 6;
                if controller >= 96 {
                    let subject = Subject::Step {
                        assignable: selection.is_assignable,
                        bank,
                        index,
                        is_relative: false,
                        is_before_lsb: false,
                    };
                    let by = if controller == 96 { 1 } else { -1 };
                    self.step(key(subject), &selection, packet, by);
                    return Keys::Unchanged;
                }
                let subject = {
                    Subject::Parameter {
                        assignable: selection.is_assignable,
                        bank,
                        index,
                        part: controller,
                        members: if is_zone { value } else { 0 },
                    }
                };
                let halves = selection.halves[usize::from(selection.is_assignable)];
                let mut packets: Vec<Ump> = halves.into_iter().flatten().collect();
                packets.push(packet);
                if controller == 6 {
                    self.drop_steps(key(subject));
                    // A new MSB clears the LSB.
                    if let Subject::Parameter {
                        assignable,
                        bank,
                        index,
                        members,
                        ..
                    } = subject
                    {
                        self.set.remove(&key(Subject::Parameter {
                            assignable,
                            bank,
                            index,
                            part: 38,
                            members,
                        }));
                    }
                } else {
                    self.end_sums(key(subject));
                }
                self.keep(key(subject), &packets);
            }
            // All Sound Off and All Notes Off: they set nothing.
            120 | 123 => return self.let_go(source, group, channel),
            // Omni off and on, mono and poly: each pair is one setting, and ends the notes.
            124..=127 => {
                self.set.remove(&key(Subject::Controller(controller ^ 1)));
                self.keep(key(Subject::Controller(controller)), &[packet]);
                return self.let_go(source, group, channel);
            }
            121 => {
                // What a receiver does with the selection: none is selected.
                let selection = self.selections.get_mut(&channel_key);
                if let Some(selection) = selection.filter(|_| !is_midi2) {
                    let msb = control_like(packet, to, 101, 127);
                    let lsb = control_like(packet, to, 100, 127);
                    selection.halves = [[Some(msb), Some(lsb)], [None, None]];
                    selection.is_assignable = false;
                }
                // It puts poly pressure at 0, also that of keys that are down, which would
                // otherwise follow their Note Ons again.
                self.set.retain(|of, _| {
                    let is_pressure = matches!(
                        of.subject,
                        Subject::PerNote {
                            value: PerNoteValue::Pressure,
                            ..
                        }
                    );
                    (of.group, of.channel) != channel_key || !is_pressure
                });
                self.keep(key(Subject::Controller(controller)), &[packet]);
            }
            _ => self.keep(key(Subject::Controller(controller)), &[packet]),
        }
        Keys::Unchanged
    }

    fn let_go(&mut self, source: InputId, group: u8, channel: u8) -> Keys {
        self.set.retain(|key, _| {
            (key.source, key.group, key.channel) != (source, group, channel)
                || !matches!(key.subject, Subject::Note(_))
        });
        Keys::LetGo {
            channel: Some(channel),
        }
    }

    /// Adds a Data Increment or Decrement to the steps of `key`.
    fn step(&mut self, key: Key, selection: &Selection, packet: Ump, by: i16) {
        let before = self.set.get(&key).map_or(0, net_steps);
        let halves = selection.halves[usize::from(selection.is_assignable)];
        let mut packets: Vec<Ump> = halves.into_iter().flatten().collect();
        packets.push(packet);
        self.keep_steps(key, packets, before + by);
    }

    /// Keeps `net` steps of `key`, up if it is positive. `packets` are a step and, ahead of it,
    /// what selects its parameter.
    fn keep_steps(&mut self, key: Key, mut packets: Vec<Ump>, net: i16) {
        let net = net.clamp(-127, 127);
        let Some(step) = packets.last_mut().filter(|_| net != 0) else {
            self.set.remove(&key);
            return;
        };
        // The step in the direction of what is left.
        let controller = if net > 0 {
            ControllerNumber::DATA_INCREMENT
        } else {
            ControllerNumber::DATA_DECREMENT
        };
        *step = with_controller(*step, controller);
        self.keep(key, &packets);
        if let Some(setting) = self.set.get_mut(&key) {
            setting.times = u8::try_from(net.unsigned_abs()).unwrap_or(u8::MAX);
        }
    }

    /// Ends the sums of the steps of the parameter whose LSB `of` sets: those so far go ahead of
    /// it, and those that come after are added up on their own.
    fn end_sums(&mut self, of: Key) {
        let Subject::Parameter {
            assignable,
            bank,
            index,
            ..
        } = of.subject
        else {
            return;
        };
        let parameter = (assignable, bank, index);
        let after: Vec<Key> = self
            .set
            .keys()
            .filter(|key| (key.group, key.channel) == (of.group, of.channel))
            .filter(|key| {
                matches!(key.subject, Subject::Step { assignable, bank, index, is_before_lsb: false, .. }
                    if (assignable, bank, index) == parameter)
            })
            .copied()
            .collect();
        for key in after {
            let Some(later) = self.set.remove(&key) else {
                continue;
            };
            let mut before = key;
            let Subject::Step {
                is_relative,
                is_before_lsb,
                ..
            } = &mut before.subject
            else {
                continue;
            };
            *is_before_lsb = true;
            let is_relative = *is_relative;
            let earlier = self.set.remove(&before);
            if is_relative {
                let sum = earlier
                    .as_ref()
                    .map_or(0, relative_data)
                    .saturating_add(relative_data(&later));
                self.keep(before, &[with_relative_data(later.last(), sum)]);
            } else {
                let net = earlier.as_ref().map_or(0, net_steps) + net_steps(&later);
                self.keep_steps(before, later.packets().to_vec(), net);
            }
        }
    }

    /// Forgets the steps of the parameter that `of` sets: its new value leaves nothing of them.
    fn drop_steps(&mut self, of: Key) {
        let Subject::Parameter {
            assignable,
            bank,
            index,
            ..
        } = of.subject
        else {
            return;
        };
        let parameter = (assignable, bank, index);
        self.set.retain(|key, _| {
            (key.group, key.channel) != (of.group, of.channel)
                || !matches!(key.subject, Subject::Step { assignable, bank, index, .. }
                    if (assignable, bank, index) == parameter)
        });
    }

    fn keep(&mut self, key: Key, packets: &[Ump]) {
        // Keys and pedals have their room apart from what else is set.
        let is_held = |subject: &Subject| match subject {
            Subject::Note(_) => true,
            Subject::Controller(controller) => PEDALS.contains(controller),
            _ => false,
        };
        let is_full = self.set.len() >= Self::CAPACITY
            && !self.set.contains_key(&key)
            && self
                .set
                .keys()
                .filter(|other| is_held(&other.subject) == is_held(&key.subject))
                .count()
                >= Self::CAPACITY;
        let Some(&first) = packets.first().filter(|_| !is_full) else {
            self.lost = self.lost.saturating_add(u64::from(is_full));
            return;
        };
        let mut setting = Setting {
            order: self.count,
            packets: [first; PACKETS],
            len: packets.len().min(PACKETS),
            times: 1,
        };
        for (to, from) in setting.packets.iter_mut().zip(packets) {
            *to = *from;
        }
        self.count += 1;
        self.set.insert(key, setting);
    }

    /// The things that are set of which `is_taken` says so, in the order they were set.
    fn in_order(&self, is_taken: impl Fn(&Subject) -> bool) -> Vec<(&Key, &Setting)> {
        let taken = self.set.iter().filter(|(key, _)| is_taken(&key.subject));
        let mut taken: Vec<_> = taken.collect();
        taken.sort_by_key(|(_, setting)| setting.order);
        taken
    }

    /// The messages that bring a receiver to what is set, the keys aside.
    pub(crate) fn settings(&self) -> Vec<Ump> {
        // What was set for a note that is down follows its Note On (`per_note`).
        let mut set = self.in_order(|subject| !matches!(subject, Subject::Note(_)));
        let down = self.keys_down();
        set.retain(|(key, _)| !is_of_a_note_down(&down, key));
        let mut packets: Vec<Ump> = set.iter().flat_map(|(_, setting)| setting.said()).collect();
        // A program above brought the bank it took with it: the bank selected now comes after.
        let programmed = |of: &Key| {
            self.set.contains_key(&Key {
                subject: Subject::Program,
                ..*of
            })
        };
        let banks = set.iter().filter(|(key, _)| {
            matches!(key.subject, Subject::Controller(0 | 32)) && programmed(key)
        });
        packets.extend(banks.flat_map(|(_, setting)| setting.packets().iter().copied()));
        // What the data entry of each channel goes to now, after the values set above.
        let mut selections: Vec<&Selection> = self.selections.values().collect();
        selections.sort_by_key(|selection| selection.order);
        packets.extend(selections.into_iter().flat_map(Selection::packets));
        packets
    }

    /// The keys that are down, each with its input and its Note On, in the order they were struck.
    pub(crate) fn notes_down(&self) -> Vec<(InputId, Ump)> {
        let notes = self.in_order(|subject| matches!(subject, Subject::Note(_)));
        notes
            .into_iter()
            .map(|(key, setting)| (key.source, setting.last()))
            .collect()
    }

    /// The Group, Channel and number of each key that is down.
    fn keys_down(&self) -> BTreeSet<(u8, u8, u8)> {
        let keys = self.set.keys();
        keys.filter_map(|key| match key.subject {
            Subject::Note(note) => Some((key.group, key.channel, note)),
            _ => None,
        })
        .collect()
    }

    /// What was set for single notes among those that are down.
    pub(crate) fn per_note(&self) -> Vec<Ump> {
        let per_note = self.in_order(|subject| matches!(subject, Subject::PerNote { .. }));
        let down = self.keys_down();
        per_note
            .into_iter()
            .filter(|(key, _)| is_of_a_note_down(&down, key))
            .map(|(_, setting)| setting.last())
            .collect()
    }

    /// The pedals that are down, of `source` or of every input: each with the message that lifts
    /// it, and the one that put it down.
    pub(crate) fn pedals_down(&self, source: Option<InputId>) -> Vec<(InputId, Ump, Ump)> {
        let pedals = self.in_order(|subject| {
            matches!(subject, Subject::Controller(controller) if PEDALS.contains(controller))
        });
        let is_reset_after = |key: &Key, order: u64| {
            let reset = self.set.get(&Key {
                subject: Subject::Controller(121),
                ..*key
            });
            reset.is_some_and(|reset| reset.order > order)
        };
        pedals
            .into_iter()
            .filter(|(key, setting)| {
                source.is_none_or(|source| key.source == source)
                    && !is_reset_after(key, setting.order)
            })
            .filter_map(|(key, setting)| {
                let down = setting.last();
                let (to, controller, value) = control_change(down)?;
                let lift = control_like(down, to, controller, 0);
                (value >= 64).then_some((key.source, lift, down))
            })
            .collect()
    }
}

/// Whether `of` is something set for a single note that one of the keys `down` sounds.
fn is_of_a_note_down(down: &BTreeSet<(u8, u8, u8)>, of: &Key) -> bool {
    let Subject::PerNote { note, value } = of.subject else {
        return false;
    };
    // A reset goes ahead of every Note On, so that it takes away no value set after it.
    value != PerNoteValue::Reset && down.contains(&(of.group, of.channel, note))
}

/// How many more Data Increments than Decrements `setting` has, which is one of them.
fn net_steps(setting: &Setting) -> i16 {
    let is_up = control_change(setting.last()).is_some_and(|(_, controller, _)| controller == 96);
    let sign = if is_up { 1 } else { -1 };
    i16::from(setting.times) * sign
}

/// The change that the relative controller `setting` says.
fn relative_data(setting: &Setting) -> i32 {
    match setting.last().decode() {
        Ok(Message::Midi2ChannelVoice(
            _,
            ChannelVoice::RelativeRegisteredController { data, .. }
            | ChannelVoice::RelativeAssignableController { data, .. },
        )) => data,
        _ => 0,
    }
}

/// The relative controller `packet` with `sum` as the change it says.
fn with_relative_data(packet: Ump, sum: i32) -> Ump {
    let Ok(Message::Midi2ChannelVoice(to, mut voice)) = packet.decode() else {
        return packet;
    };
    if let ChannelVoice::RelativeRegisteredController { data, .. }
    | ChannelVoice::RelativeAssignableController { data, .. } = &mut voice
    {
        *data = sum;
    }
    Ump::from(Message::midi2(to, voice))
}

/// Whether the Program Change `packet` says nothing of its bank: it names none, and, being of
/// MIDI 1.0, `takes_bank` none from the controllers before it either.
fn says_no_bank(packet: Ump, takes_bank: bool) -> bool {
    match packet.decode() {
        Ok(Message::Midi2ChannelVoice(_, ChannelVoice::ProgramChange { bank, .. })) => {
            bank.is_none()
        }
        Ok(Message::Midi1ChannelVoice(..)) => !takes_bank,
        _ => false,
    }
}

/// Returns whether `packet` is a System Reset.
pub(crate) fn is_system_reset(packet: Ump) -> bool {
    matches!(
        packet.decode(),
        Ok(Message::System(
            _,
            system::Message::RealTime(RealTime::Reset)
        ))
    )
}

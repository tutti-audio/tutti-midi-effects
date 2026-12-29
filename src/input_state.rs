//! [`InputState`]: what the inputs of a player have set and hold down.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tutti_ump::{MessageType, Ump};
use tutti_units::Losses;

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
/// receiver of all of them has it.
///
/// A System Reset and a General MIDI System On forget what was set in their Group. Other System
/// Exclusive settings, such as a tuning or the master volume, are not kept.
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
#[derive(Clone, Debug, Default)]
pub struct InputState {
    /// The last message of each thing that is set, and of each key that is down.
    set: BTreeMap<Key, Setting>,
    /// The parameter that the data entry of each Group and Channel goes to.
    selections: BTreeMap<(u8, u8), Selection>,
    /// How many messages were kept: each has its number, which gives their order.
    count: u64,
    lost: u64,
}

/// What a message sets: a later message with the same key says it anew.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    source: InputId,
    group: u8,
    channel: u8,
    subject: Subject,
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
        status: u8,
        index: u8,
    },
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

    /// Takes a Control Change that selects half of a parameter's number.
    fn select(&mut self, packet: Ump) {
        // 99 and 98 are assignable, 101 and 100 registered.
        let controller = index(packet);
        self.is_assignable = controller < 100;
        let half = usize::from(controller == 98 || controller == 100);
        self.halves[usize::from(self.is_assignable)][half] = Some(packet);
    }

    /// The number of the parameter selected, in its two halves: 127 where none was given.
    fn parameter(&self) -> (u8, u8) {
        let [msb, lsb] = self.halves[usize::from(self.is_assignable)];
        let number = |half: Option<Ump>| half.map_or(127, value_7);
        (number(msb), number(lsb))
    }
}

pub(crate) fn is_voice(packet: Ump) -> bool {
    matches!(
        packet.message_type(),
        MessageType::Midi1ChannelVoice | MessageType::Midi2ChannelVoice
    )
}

fn is_midi1(packet: Ump) -> bool {
    packet.message_type() == MessageType::Midi1ChannelVoice
}

fn is_midi2(packet: Ump) -> bool {
    packet.message_type() == MessageType::Midi2ChannelVoice
}

pub(crate) fn group(packet: Ump) -> u8 {
    (packet.words()[0] >> 24) as u8 & 0xF
}

/// The status of a channel voice message, without its channel.
pub(crate) fn status(packet: Ump) -> u8 {
    (packet.words()[0] >> 20) as u8 & 0xF
}

pub(crate) fn channel(packet: Ump) -> u8 {
    (packet.words()[0] >> 16) as u8 & 0xF
}

/// The note of a note's message, or the controller of a Control Change.
pub(crate) fn index(packet: Ump) -> u8 {
    (packet.words()[0] >> 8) as u8 & 0x7F
}

/// The value of a Control Change, in the seven bits of MIDI 1.0.
fn value_7(packet: Ump) -> u8 {
    if is_midi1(packet) {
        packet.words()[0] as u8 & 0x7F
    } else {
        (packet.words()[1] >> 25) as u8
    }
}

/// Returns whether `packet` is a Program Change that names no bank.
fn is_bankless(packet: Ump) -> bool {
    is_midi2(packet) && status(packet) == 0xC && packet.words()[0] & 1 == 0
}

/// Returns whether `packet` starts a note.
pub(crate) fn is_note_on(packet: Ump) -> bool {
    status(packet) == 0x9 && (is_midi2(packet) || is_midi1(packet) && packet.words()[0] & 0x7F != 0)
}

/// Returns whether `packet` ends a note.
pub(crate) fn is_note_off(packet: Ump) -> bool {
    match status(packet) {
        0x8 => is_voice(packet),
        0x9 => is_midi1(packet) && packet.words()[0] & 0x7F == 0,
        _ => false,
    }
}

/// Returns the Note Off that ends the note that `on` started.
pub(crate) fn note_off_for(on: Ump) -> Ump {
    let word = on.words()[0] & 0xFF0F_7F00 | 0x0080_0000;
    if is_midi1(on) {
        Ump::masked([word | 64, 0, 0, 0])
    } else {
        Ump::masked([word, 0x8000_0000, 0, 0])
    }
}

/// Returns a Control Change like `packet`, for `controller` and with `value`: 0 or 127.
fn control_like(packet: Ump, controller: u8, value: u8) -> Ump {
    let word = packet.words()[0] & 0xFF0F_0000 | 0x00B0_0000 | u32::from(controller) << 8;
    if is_midi1(packet) {
        Ump::masked([word | u32::from(value), 0, 0, 0])
    } else {
        let value = if value == 0 { 0 } else { u32::MAX };
        Ump::masked([word, value, 0, 0])
    }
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
    /// messages were lost. Its controllers and pitch bend stay.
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
        self.set.retain(|key, _| {
            key.source != source
                || !matches!(key.subject, Subject::Note(_) | Subject::PerNote { .. })
        });
        for (_, lift, down) in self.pedals_down(Some(source)) {
            if self.is_held_by_another(source, down) {
                self.set.remove(&Key {
                    source,
                    group: group(down),
                    channel: channel(down),
                    subject: Subject::Controller(index(down)),
                });
            } else {
                let _ = self.take(source, lift);
            }
        }
    }

    /// Whether an input other than `source` holds down the pedal that `down` put down.
    fn is_held_by_another(&self, source: InputId, down: Ump) -> bool {
        self.pedals_down(None).iter().any(|&(of, _, other)| {
            of != source
                && (group(other), channel(other), index(other))
                    == (group(down), channel(down), index(down))
        })
    }

    /// The messages that lift what only `source` holds down.
    pub(crate) fn lifts_of(&self, source: InputId) -> Vec<Ump> {
        self.pedals_down(Some(source))
            .into_iter()
            .filter(|&(_, _, down)| !self.is_held_by_another(source, down))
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
        let group = group(packet);
        if is_voice(packet) {
            return self.take_voice(source, packet);
        }
        if !is_reset(packet) {
            return Keys::Unchanged;
        }
        self.forget(group);
        Keys::LetGo { channel: None }
    }

    fn forget(&mut self, group: u8) {
        self.set.retain(|key, _| key.group != group);
        self.selections.retain(|&(of, _), _| of != group);
    }

    fn take_voice(&mut self, source: InputId, packet: Ump) -> Keys {
        let (group, channel, note) = (group(packet), channel(packet), index(packet));
        let key = |subject| Key {
            source,
            group,
            channel,
            subject,
        };
        let is_midi2 = is_midi2(packet);
        match status(packet) {
            _ if is_note_off(packet) => {
                self.set.remove(&key(Subject::Note(note)));
            }
            0x9 => {
                self.keep(key(Subject::Note(note)), &[packet]);
                // The note that sounds is the latest struck, whichever inputs hold the key.
                if let Some(&struck) = self.set.get(&key(Subject::Note(note))) {
                    for (of, setting) in &mut self.set {
                        if (of.group, of.channel, of.subject)
                            == (group, channel, Subject::Note(note))
                        {
                            *setting = struck;
                        }
                    }
                }
            }
            // Per-note controllers and pitch bend, and poly pressure.
            status @ (0x0 | 0x1 | 0x6 | 0xA) => {
                let index = if status < 2 {
                    packet.words()[0] as u8
                } else {
                    0
                };
                let subject = Subject::PerNote {
                    note,
                    status,
                    index,
                };
                self.keep(key(subject), &[packet]);
            }
            // Per-note management: with its reset bit the note's values are gone.
            0xF if packet.words()[0] & 1 != 0 => self.set.retain(|of, _| {
                of.source != source
                    || of.group != group
                    || of.channel != channel
                    || !matches!(of.subject, Subject::PerNote { note: of, .. } if of == note)
            }),
            0xB => return self.take_control(source, packet),
            // A registered or assignable controller of MIDI 2.0.
            status @ (0x2 | 0x3) => {
                let (bank, index) = (note, packet.words()[0] as u8 & 0x7F);
                let is_zone = status == 0x2 && bank == 0 && index == 6;
                let subject = Subject::Parameter {
                    assignable: status == 0x3,
                    bank,
                    index,
                    part: 0,
                    members: if is_zone {
                        (packet.words()[1] >> 25) as u8
                    } else {
                        0
                    },
                };
                self.drop_steps(key(subject));
                self.keep(key(subject), &[packet]);
            }
            status @ (0x4 | 0x5) => {
                let subject = Subject::Step {
                    assignable: status == 0x5,
                    bank: note,
                    index: packet.words()[0] as u8 & 0x7F,
                    is_relative: true,
                    is_before_lsb: false,
                };
                // Each says a change in two's complement, so their sum is one too.
                let before = self
                    .set
                    .get(&key(subject))
                    .map_or(0, |setting| setting.last().words()[1].cast_signed());
                let [word, by, ..] = *packet.words() else {
                    return Keys::Unchanged;
                };
                let sum = before.saturating_add(by.cast_signed());
                let packet = Ump::masked([word, sum.cast_unsigned(), 0, 0]);
                self.keep(key(subject), &[packet]);
            }
            0xC => {
                let names_bank = is_midi2 && packet.words()[0] & 1 != 0;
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
                        let takes = before_it.is_some_and(|&packet| status(packet) == 0xB);
                        let leaves = packets
                            .last()
                            .is_some_and(|&last| is_bankless(last) || (is_midi1(last) && !takes));
                        if leaves {
                            packets.pop();
                        }
                    }
                }
                packets.push(packet);
                self.keep(key(Subject::Program), &packets);
            }
            0xD => self.keep(key(Subject::Pressure), &[packet]),
            0xE => self.keep(key(Subject::Bend), &[packet]),
            _ => {}
        }
        Keys::Unchanged
    }

    fn take_control(&mut self, source: InputId, packet: Ump) -> Keys {
        let (group, channel, controller) = (group(packet), channel(packet), index(packet));
        let key = |subject| Key {
            source,
            group,
            channel,
            subject,
        };
        let channel_key = (group, channel);
        // A MIDI 2.0 receiver ignores bank select, data entry and the selection of a parameter
        // as Control Changes: it has messages of their own for them.
        if is_midi2(packet) && matches!(controller, 0 | 6 | 32 | 38 | 98..=101) {
            return Keys::Unchanged;
        }
        match controller {
            // The halves of a parameter's number.
            98..=101 => {
                let selection = self.selections.entry(channel_key).or_default();
                selection.select(packet);
                selection.order = self.count;
                self.count += 1;
            }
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
                    self.step(key(subject), &selection, packet);
                    return Keys::Unchanged;
                }
                let subject = {
                    Subject::Parameter {
                        assignable: selection.is_assignable,
                        bank,
                        index,
                        part: controller,
                        members: if is_zone { value_7(packet) } else { 0 },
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
                if let Some(selection) = selection.filter(|_| is_midi1(packet)) {
                    let msb = control_like(packet, 101, 127);
                    let lsb = control_like(packet, 100, 127);
                    selection.halves = [[Some(msb), Some(lsb)], [None, None]];
                    selection.is_assignable = false;
                }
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
    fn step(&mut self, key: Key, selection: &Selection, packet: Ump) {
        let sign = |packet: Ump| if index(packet) == 96 { 1 } else { -1 };
        let before = self.set.get(&key).map_or(0, net_steps);
        let halves = selection.halves[usize::from(selection.is_assignable)];
        let mut packets: Vec<Ump> = halves.into_iter().flatten().collect();
        packets.push(packet);
        self.keep_steps(key, packets, before + sign(packet));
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
        let controller = if net > 0 { 96 } else { 97 };
        *step = Ump::masked([
            step.words()[0] & !0x7F00 | controller << 8,
            step.words().get(1).copied().unwrap_or(0),
            0,
            0,
        ]);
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
                let by = |setting: &Setting| setting.last().words()[1].cast_signed();
                let sum = earlier.as_ref().map_or(0, by).saturating_add(by(&later));
                let word = later.last().words()[0];
                self.keep(before, &[Ump::masked([word, sum.cast_unsigned(), 0, 0])]);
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
        set.retain(|(key, _)| !self.is_of_a_note_down(key));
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

    /// Whether `of` is something set for a single note that its input holds down.
    fn is_of_a_note_down(&self, of: &Key) -> bool {
        let Subject::PerNote { note, .. } = of.subject else {
            return false;
        };
        self.set.contains_key(&Key {
            subject: Subject::Note(note),
            ..*of
        })
    }

    /// What was set for single notes among those that are down.
    pub(crate) fn per_note(&self) -> Vec<Ump> {
        let per_note = self.in_order(|subject| matches!(subject, Subject::PerNote { .. }));
        per_note
            .into_iter()
            .filter(|(key, _)| self.is_of_a_note_down(key))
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
                    && value_7(setting.last()) >= 64
                    && !is_reset_after(key, setting.order)
            })
            .map(|(key, setting)| {
                let down = setting.last();
                let lift = control_like(down, index(down), 0);
                (key.source, lift, down)
            })
            .collect()
    }
}

/// How many more Data Increments than Decrements `setting` has, which is one of them.
fn net_steps(setting: &Setting) -> i16 {
    let sign = if index(setting.last()) == 96 { 1 } else { -1 };
    i16::from(setting.times) * sign
}

/// Returns whether `packet` is a System Reset, or a General MIDI System On or Off, which is whole
/// in one packet.
pub(crate) fn is_reset(packet: Ump) -> bool {
    match packet.message_type() {
        MessageType::System => (packet.words()[0] >> 16) as u8 == 0xFF,
        MessageType::SysEx7 => is_general_midi_reset(packet),
        _ => false,
    }
}

/// Returns whether `packet` is a whole General MIDI System On or Off.
fn is_general_midi_reset(packet: Ump) -> bool {
    let &[first, second, ..] = packet.words() else {
        return false;
    };
    let is_whole = (first >> 20) & 0xF == 0;
    let universal = (first >> 8) as u8 == 0x7E;
    let general_midi = (second >> 24) as u8 == 0x09;
    is_whole && universal && general_midi
}

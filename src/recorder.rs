//! [`ClipRecorder`]: what is played, taken into a clip.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::ops::{Bound, Range, RangeBounds};

use tutti_timeline::{BeatRangeTracker, LocateId, Pass, PassEnd, Playback, Transport};
use tutti_ump::{MessageType, Ump};
use tutti_units::{Beat, BeatDuration, Frame, Losses, Seconds};

use crate::input_state::{
    InputId, InputState, Keys, is_note_on, is_system_reset, is_voice, note_key, note_off_ending,
};
use crate::{ClipTimeline, MidiClipConfig};

/// Records what is played into a clip: the messages of the inputs, each on the beat of the song
/// that was heard when it was played.
///
/// It has no thread and no clock. Tell it what the song does ([`follow`](Self::follow)), give it
/// each message with its frame ([`receive`](Self::receive)), and say up to where nothing more is to
/// come ([`advance`](Self::advance)). What it recorded comes out as it goes
/// ([`try_next`](Self::try_next)), and as a clip at any time ([`to_clip`](Self::to_clip)). It
/// allocates, so it is not for the audio thread.
///
/// # The frame of a message
///
/// Every frame given to a recorder is a frame of the song, whatever the message comes from: a
/// frame of the [`Transport`] given to `follow`, whose position there is the beat the message is
/// recorded on. For a message taken from a node, such as an arpeggiator that follows the song, it
/// is the frame the node sent it on. For a player at a keyboard it is the song frame that was
/// heard when the key was struck, which is earlier than the frame being rendered then, by the
/// latency of what plays the song.
///
/// # What is recorded
///
/// Channel voice messages of MIDI 1.0 and 2.0 and System Exclusive messages, as they are.
/// System messages, such as Clock and Active Sensing, Utility messages and MIDI-CI are not. A
/// System Exclusive message is recorded whole where it ends; one that never ends is left out and
/// counted as [lost](Self::losses).
///
/// # The edges
///
/// One *lap* is one time through the range of beats. Without [`every_lap`](Self::every_lap) there
/// is one.
///
/// | When | What the lap has |
/// |---|---|
/// | a key is down where it begins | a Note On on its first beat, with its velocity |
/// | a key was struck and let go before it begins | nothing of it |
/// | pedals, controllers, bend, programs and parameters were set before | they, on its first beat, ahead of the notes |
/// | a key is down where it ends | a Note Off on its last beat |
/// | a pedal is down where it ends | the pedal lifted on its last beat; controllers and bend stay |
/// | a key is down where the song wraps into the next lap, struck less than [`EARLY_DOWNBEAT`](Self::EARLY_DOWNBEAT) before | nothing of it: it begins the next lap, on its first beat |
/// | the same, struck earlier | a Note Off on its last beat, and the next lap a Note On on its first |
/// | a key let go before the wrap | its notes where they were, however short |
/// | an input is let go ([`release_all`](Self::release_all)) | its Note Offs and lifted pedals there; the others go on |
/// | the song stops or is moved, between two laps too | the recording ends there |
/// | you end it ([`finish`](Self::finish)) | the recording ends where [`advance`](Self::advance) has taken it |
///
/// A recording whose song has not come to the range yet waits for it, over stops and moves.
///
/// The early downbeat is a matter of time and not of beats, and not quantizing: nothing else is
/// moved. [`try_next`](Self::try_next) gives the note where it was struck too, since it may have
/// done so before the wrap, and its Note Off on the lap's last beat, so that no key stays down in
/// what is drawn from it. The clip and the takes have the note in the next lap alone.
/// At the very end of a recording there is no next lap, and such a note stays, short.
///
/// # Laps over one another
///
/// [`to_clip`](Self::to_clip) puts all laps into one clip, as an overdub: where two laps hold one
/// key at the same time, the earlier note ends where the later one begins.
/// [`to_takes`](Self::to_takes) gives a clip for each lap.
///
/// # Examples
///
/// A note played on beat 1 of a bar, at 120 BPM and 48 kHz:
///
/// ```
/// use tutti_midi_effects::{ClipRecorder, InputId, InputState};
/// use tutti_midi_effects::tutti_timeline::{Playback, Transport};
/// use tutti_units::{Beat, Frame};
/// # use tutti_midi_effects::tutti_ump::Ump;
/// # use tutti_music::MeterMap;
/// # use tutti_tempo::TempoMap;
/// # use tutti_units::{Bpm, SampleRate, Samples};
/// # // A MIDI 1.0 Note On and Note Off of middle C.
/// # let on = Ump::masked([0x2090_3C64, 0, 0, 0]);
/// # let off = Ump::masked([0x2080_3C40, 0, 0, 0]);
/// # let tempo = TempoMap::constant(Bpm::new(120.0).unwrap());
/// # let transport = Transport::new(tempo, MeterMap::default(), SampleRate::HZ_48000, Samples::new(512));
///
/// let playing = Playback::Playing { since: Frame::ZERO, from: Beat::ZERO };
/// let transport = transport.with_playback(playing)?;
///
/// let range = Beat::ZERO..Beat::new(4.0);
/// let mut recorder = ClipRecorder::new(range, &InputState::new()).ok_or("an empty range")?;
/// recorder.follow(&transport, Frame::ZERO..Frame::new(100_000));
/// recorder.receive(InputId(0), Frame::new(24_000), on);
/// recorder.receive(InputId(0), Frame::new(36_000), off);
/// recorder.advance(Frame::new(100_000));
///
/// assert!(recorder.is_finished());
/// let (clip, config) = recorder.to_clip();
/// assert_eq!(clip.packets(), [(Beat::new(1.0), on), (Beat::new(1.5), off)]);
/// assert_eq!(config.start, Beat::ZERO);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug)]
pub struct ClipRecorder {
    tracker: BeatRangeTracker,
    every_lap: bool,
    /// The last move of the newest transport followed.
    locate_id: Option<LocateId>,
    /// Whether the song was in the range yet.
    has_begun: bool,
    /// What the inputs have set and hold, up to the last message taken.
    state: InputState,
    /// The messages still to be taken, each on its frame.
    inputs: VecDeque<(Frame, InputId, Option<Ump>, Arrival)>,
    /// The spans followed and not yet passed, each with its transport.
    spans: VecDeque<(Range<Frame>, Transport)>,
    /// The starts and ends of laps still to be taken.
    passes: VecDeque<Pass>,
    laps: Vec<Lap>,
    /// The keys of the lap being recorded, or `None` between laps.
    recording: Option<KeysDown>,
    /// The System Exclusive messages part way through, by input, Group and stream.
    messages: BTreeMap<(InputId, u8, Option<u8>), Vec<Ump>>,
    /// How many packets those have together.
    partial: usize,
    /// Where the next item of `try_next` is: a lap, and an item of it.
    read: (usize, usize),
    /// Up to where everything was taken.
    heard: Frame,
    /// How many messages the laps have.
    kept: usize,
    lost: u64,
    /// How many messages came after an `advance` had passed their frame, of those recorded or
    /// that changed what the inputs have set or hold.
    late: u64,
    is_finished: bool,
}

/// When a message was given, against what had been taken by then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arrival {
    /// Its frame was still to be taken.
    InTime,
    /// An `advance` had passed its frame.
    Late,
}

/// One time through the range.
#[derive(Clone, Debug)]
struct Lap {
    first: Beat,
    /// The beat it ends on, or `None` while it is recorded.
    last: Option<Beat>,
    /// What was set where it began.
    settings: Vec<Ump>,
    /// The pedals that the end of the lap before lifted and that are down again. It has these in
    /// place of `settings` where it follows that lap.
    pedals_again: Vec<Ump>,
    items: Vec<Item>,
}

#[derive(Clone, Copy, Debug)]
struct Item {
    beat: Beat,
    packet: Ump,
    /// Whether it went to the next lap, as part of an early downbeat: the clip and the takes leave
    /// it out, and `try_next` still gives it.
    is_moved: bool,
}

/// The keys down in the lap being recorded, by Group, channel and note.
type KeysDown = BTreeMap<(u8, u8, u8), KeyDown>;

#[derive(Clone, Debug)]
struct KeyDown {
    /// The inputs that hold it.
    inputs: Vec<InputId>,
    /// The Note Off that ends it, in the protocol of its Note On.
    off: Ump,
    /// Where it was struck and which item has its Note On, for a note struck in this lap.
    struck: Option<(Frame, usize)>,
}

impl ClipRecorder {
    /// How long before a wrap a key that stays down is taken for the downbeat of the next lap,
    /// played early: 50 ms of what is heard, at any tempo. See [the edges](Self#the-edges).
    pub const EARLY_DOWNBEAT: Seconds = Seconds::new(0.05);

    /// The most messages a recording holds, about an hour of 500 a second in 67 MB. Further ones
    /// are [lost](Self::losses), but for those that end notes.
    pub const CAPACITY: usize = 1 << 21;

    /// The most packets of one System Exclusive message.
    const MESSAGE_PACKETS: usize = 8192;

    /// The most packets of the System Exclusive messages that are part way through, together.
    const PARTIAL_PACKETS: usize = 4 * Self::MESSAGE_PACKETS;

    /// Creates a recorder for the beats `beats`, with what the inputs have set and hold by now.
    ///
    /// A range with no start begins where the song plays, and one with no end goes on until the
    /// song stops or is moved. Returns `None` if a bound is not finite, or the end is not after
    /// the start.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputState};
    /// use tutti_units::Beat;
    ///
    /// let state = InputState::new();
    /// assert!(ClipRecorder::new(Beat::new(4.0).., &state).is_some());
    /// assert!(ClipRecorder::new(Beat::new(4.0)..Beat::new(4.0), &state).is_none());
    /// ```
    #[must_use]
    pub fn new(beats: impl RangeBounds<Beat>, before: &InputState) -> Option<Self> {
        let bound = |bound: Bound<&Beat>| match bound {
            Bound::Included(&beat) => Bound::Included(beat),
            Bound::Excluded(&beat) => Bound::Excluded(beat),
            Bound::Unbounded => Bound::Unbounded,
        };
        let tracker =
            BeatRangeTracker::new((bound(beats.start_bound()), bound(beats.end_bound())))?;
        Some(Self {
            tracker,
            every_lap: false,
            locate_id: None,
            has_begun: false,
            state: before.clone(),
            inputs: VecDeque::new(),
            spans: VecDeque::new(),
            passes: VecDeque::new(),
            laps: Vec::new(),
            recording: None,
            messages: BTreeMap::new(),
            partial: 0,
            read: (0, 0),
            heard: Frame::ZERO,
            kept: 0,
            lost: 0,
            late: 0,
            is_finished: false,
        })
    }

    /// Returns the recorder going on over each lap of a loop, until the song stops or is moved.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputState};
    /// use tutti_units::Beat;
    ///
    /// let range = Beat::ZERO..Beat::new(8.0);
    /// let recorder = ClipRecorder::new(range, &InputState::new()).map(ClipRecorder::every_lap);
    /// assert!(recorder.is_some());
    /// ```
    #[must_use]
    pub fn every_lap(mut self) -> Self {
        self.every_lap = true;
        self
    }

    /// Follows the song over `frames` under `transport`.
    ///
    /// Give it each span once and in order, as
    /// [`BeatRangeTracker::follow`](tutti_timeline::BeatRangeTracker::follow) takes them, before
    /// `advance` passes it.
    ///
    /// # Examples
    ///
    /// See [`ClipRecorder`](Self#examples).
    pub fn follow(&mut self, transport: &Transport, frames: Range<Frame>) {
        if self.is_finished {
            return;
        }
        // Changes that still wait in `transport` take effect on their frames.
        for (frames, transport) in transport.spans(frames) {
            self.follow_span(transport, frames);
        }
    }

    /// Follows frames in which `transport` has no change.
    fn follow_span(&mut self, transport: &Transport, frames: Range<Frame>) {
        // The tracker says nothing of a stop or a move between two laps, which end it too.
        let locate_id = transport.locate_id();
        let is_moved = self
            .locate_id
            .replace(locate_id)
            .is_some_and(|id| id != locate_id);
        let is_stopped = matches!(transport.playback(), Playback::Stopped { .. });
        if self.has_begun && !self.tracker.is_inside() && (is_moved || is_stopped) {
            let end = if is_stopped {
                PassEnd::Stopped
            } else {
                PassEnd::Moved
            };
            self.passes.push_back(Pass::Ended {
                frame: frames.start,
                end,
            });
            self.has_begun = false;
        }
        for pass in self.tracker.follow(transport, frames.clone()) {
            self.has_begun |= matches!(pass, Pass::Began { .. });
            self.passes.push_back(pass);
        }
        self.spans.push_back((frames, transport.clone()));
    }

    /// Takes a message of the input `source`, played on frame `at`
    /// ([the frame of a message](Self#the-frame-of-a-message)).
    ///
    /// It takes effect with the [`advance`](Self::advance) that passes `at`. If an `advance` has
    /// passed `at` already, the message counts as played on the frame that one took up to. The
    /// `advance` that then takes it counts it as [late](Self::losses), if it records it or it
    /// changes what the inputs have set or hold.
    ///
    /// # Examples
    ///
    /// See [`ClipRecorder`](Self#examples).
    pub fn receive(&mut self, source: InputId, at: Frame, packet: Ump) {
        self.queue(source, at, Some(packet));
    }

    /// Lets go of what the input `source` holds on frame `at`: its notes end and its pedals lift.
    /// For an input that was unplugged, or one of which messages were lost.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputId, InputState};
    /// use tutti_units::{Beat, Frame};
    ///
    /// let range = Beat::ZERO..;
    /// let mut recorder = ClipRecorder::new(range, &InputState::new()).ok_or("an empty range")?;
    /// recorder.release_all(InputId(0), Frame::new(512));
    /// # Ok::<(), &str>(())
    /// ```
    pub fn release_all(&mut self, source: InputId, at: Frame) {
        self.queue(source, at, None);
    }

    fn queue(&mut self, source: InputId, at: Frame, packet: Option<Ump>) {
        if self.is_finished {
            return;
        }
        // What was before `heard` is taken. A later beat cannot go back to it.
        let arrival = if at < self.heard {
            Arrival::Late
        } else {
            Arrival::InTime
        };
        let at = at.max(self.heard);
        let after = self.inputs.partition_point(|&(frame, ..)| frame <= at);
        self.inputs.insert(after, (at, source, packet, arrival));
    }

    /// Takes all that was before frame `to`: nothing earlier is still to come.
    ///
    /// It takes no further than the song has been [followed](Self::follow): what is after that
    /// is taken by a later call. Before the first `follow` it takes nothing, and the messages wait
    /// meanwhile.
    ///
    /// # Examples
    ///
    /// See [`ClipRecorder`](Self#examples).
    pub fn advance(&mut self, to: Frame) {
        // A lap can end on a frame whose next lap is not followed yet.
        let Some((followed, _)) = self.spans.back() else {
            return;
        };
        let to = to.min(followed.end);
        while !self.is_finished {
            let pass = self.passes.front().copied().map(|pass| match pass {
                Pass::Began { frame } | Pass::Ended { frame, .. } => (frame, pass),
            });
            let input = self.inputs.front().map(|&(frame, ..)| frame);
            // A lap begins or ends ahead of the messages of its frame.
            match (pass, input) {
                (Some((frame, pass)), input)
                    if frame < to && input.is_none_or(|input| frame <= input) =>
                {
                    self.passes.pop_front();
                    self.take_pass(pass);
                }
                (_, Some(frame)) if frame < to => {
                    if let Some((frame, source, packet, arrival)) = self.inputs.pop_front() {
                        self.take_input(source, frame, packet, arrival);
                    }
                }
                _ => break,
            }
        }
        self.heard = self.heard.max(to);
        while self
            .spans
            .front()
            .is_some_and(|(frames, _)| frames.end < self.heard)
        {
            self.spans.pop_front();
        }
    }

    /// The transport of the span that has `frame`, or of the nearest one.
    fn transport_at(&self, frame: Frame) -> Option<&Transport> {
        let having = self.spans.iter().find(|(frames, _)| frame < frames.end);
        having.or(self.spans.back()).map(|(_, transport)| transport)
    }

    /// The beat on `frame`, inside `lap`.
    fn beat_at(&self, frame: Frame, lap: &Lap) -> Beat {
        let beat = self
            .transport_at(frame)
            .map_or(lap.first, |transport| transport.position_at(frame).beat);
        let beat = beat.max(lap.first);
        match self.tracker.end() {
            Some(end) => beat.min(end),
            None => beat,
        }
    }

    fn take_pass(&mut self, pass: Pass) {
        match pass {
            Pass::Began { frame } => self.begin_lap(frame),
            Pass::Ended { frame, end } => {
                // A wrap: the next lap begins on the frame this one ends on.
                let next = self.passes.front().copied();
                let wraps = matches!(end, PassEnd::Looped | PassEnd::Reached)
                    && next == Some(Pass::Began { frame });
                if wraps && self.every_lap {
                    self.passes.pop_front();
                    self.end_lap(frame, end, true);
                    self.begin_lap(frame);
                } else {
                    self.end_lap(frame, end, false);
                    // The loop may be taken away on the very frame it wraps.
                    let loops = self
                        .transport_at(frame_before(frame))
                        .is_some_and(|transport| transport.loop_region().is_some());
                    let goes_on = self.every_lap
                        && loops
                        && matches!(end, PassEnd::Looped | PassEnd::Reached);
                    if !goes_on {
                        self.end_recording();
                    }
                }
            }
        }
    }

    /// Takes nothing more.
    fn end_recording(&mut self) {
        self.is_finished = true;
        self.inputs.clear();
        self.passes.clear();
        self.lost = self.lost.saturating_add(self.messages.len() as u64);
        self.messages.clear();
        self.partial = 0;
    }

    // The edges, all of them: see the table on `ClipRecorder`.

    /// Begins a lap on `frame`, with what is set and what keys are down.
    fn begin_lap(&mut self, frame: Frame) {
        let Some(transport) = self.transport_at(frame) else {
            return;
        };
        let position = transport.position_at(frame).beat;
        // The range's own start, where the song came to it less than a frame after.
        let first = match self.tracker.start() {
            Some(start) => {
                let next = Frame::new(frame.get().saturating_add(1));
                let beat_of_frame = (transport.position_at(next).beat - position).get();
                let is_at_start = (position - start).get() <= beat_of_frame.max(0.0);
                if is_at_start { start } else { position }
            }
            None => position,
        };
        let mut lap = Lap {
            first,
            last: None,
            settings: Vec::new(),
            pedals_again: Vec::new(),
            items: Vec::new(),
        };
        let mut keys = KeysDown::new();
        let has_room = self.kept < Self::CAPACITY;
        if has_room {
            lap.settings = self.state.settings();
        }
        let follows_a_lap = !self.laps.is_empty();
        if has_room && follows_a_lap {
            let pedals = self.state.pedals_down(None).into_iter();
            lap.pedals_again = pedals.map(|(_, _, down)| down).collect();
        }
        // Where inputs hold one key, the latest struck is the note that sounds.
        let down = self.state.notes_down();
        for &(input, on) in down.iter().rev() {
            let (Some(key), Some(off)) = (note_key(on), note_off_ending(on)) else {
                continue;
            };
            let key = keys.entry(key).or_insert_with(|| {
                lap.items.push(Item::new(first, on));
                KeyDown {
                    inputs: Vec::new(),
                    off,
                    struck: None,
                }
            });
            if !key.inputs.contains(&input) {
                key.inputs.push(input);
            }
        }
        lap.items.reverse();
        for packet in self.state.per_note() {
            lap.items.push(Item::new(first, packet));
        }
        self.kept += lap.items.len() + lap.settings.len() + lap.pedals_again.len();
        self.laps.push(lap);
        self.recording = Some(keys);
    }

    /// Ends the lap on `frame`: what is still down ends, but for early downbeats where it
    /// `wraps`, which the next lap begins with.
    fn end_lap(&mut self, frame: Frame, end: PassEnd, wraps: bool) {
        let Some(keys) = self.recording.take() else {
            return;
        };
        // The span before the frame says where the song was: the one from it on has moved.
        let before = frame_before(frame);
        let Some(transport) = self.transport_at(before) else {
            return;
        };
        let early = Self::EARLY_DOWNBEAT.get() * transport.sample_rate().get();
        let range_end = self.tracker.end();
        let last = match end {
            PassEnd::Reached => range_end.unwrap_or_else(|| transport.position_at(frame).beat),
            PassEnd::Looped => {
                let loop_end = transport.loop_region().map(|region| region.end());
                let reached = loop_end.unwrap_or_else(|| transport.position_at(frame).beat);
                range_end.map_or(reached, |end| end.min(reached))
            }
            // Where the song would have been.
            PassEnd::Moved | PassEnd::Stopped | PassEnd::Missed => {
                let reached = beat_reached(transport, frame);
                range_end.map_or(reached, |end| end.min(reached))
            }
        };
        let Some(lap) = self.laps.last_mut() else {
            return;
        };
        let last = last.max(lap.items.last().map_or(lap.first, |item| item.beat));
        for (key, down) in keys {
            let early_downbeat = down.struck.filter(|&(struck, _)| {
                wraps && (frame.get().saturating_sub(struck.get()) as f64) < early
            });
            if let Some((_, at)) = early_downbeat {
                let after = lap.items.iter_mut().skip(at);
                for item in after.filter(|item| is_of_note(item.packet, key)) {
                    item.is_moved = true;
                }
            }
            // An early downbeat ends here too, for `try_next`, which gives its Note On.
            let mut off = Item::new(last, down.off);
            off.is_moved = early_downbeat.is_some();
            lap.items.push(off);
        }
        for (_, lift, _) in self.state.pedals_down(None) {
            lap.items.push(Item::new(last, lift));
        }
        lap.last = Some(last);
    }

    fn take_input(&mut self, source: InputId, frame: Frame, packet: Option<Ump>, arrival: Arrival) {
        let Some(packet) = packet else {
            self.release(source, frame);
            return;
        };
        match packet.message_type() {
            MessageType::Midi1ChannelVoice | MessageType::Midi2ChannelVoice => {
                self.take_voice(source, frame, packet);
                self.count_late(arrival);
            }
            // A System Reset ends the notes and lifts the pedals; it is not recorded.
            MessageType::System if is_system_reset(packet) => {
                self.reset(source, frame, packet);
                self.count_late(arrival);
            }
            MessageType::SysEx7 | MessageType::Data => {
                self.take_data(source, frame, packet, arrival);
            }
            _ => {}
        }
    }

    /// Takes `packet` if it is a reset, or ends one: what it forgets is ended first. Returns
    /// whether it did.
    fn reset(&mut self, source: InputId, frame: Frame, packet: Ump) -> bool {
        let is_reset = self.state.completes_reset(source, packet);
        let Some(of) = packet.group().filter(|_| is_reset).map(|group| group.get()) else {
            return false;
        };
        let lifts: Vec<Ump> = self
            .state
            .pedals_down(None)
            .into_iter()
            .map(|(_, lift, _)| lift)
            .filter(|lift| lift.group().is_some_and(|group| group.get() == of))
            .collect();
        self.state.forget(of);
        // Those of every input: a receiver has one of each.
        let inputs: Vec<InputId> = self
            .recording
            .iter()
            .flat_map(KeysDown::values)
            .flat_map(|down| down.inputs.iter().copied())
            .collect();
        for input in inputs.into_iter().chain([source]) {
            self.end_held(input, frame, |key| key.0 == of);
        }
        // Where two inputs held one pedal, it is lifted once.
        for (at, &lift) in lifts.iter().enumerate() {
            if !lifts.iter().take(at).any(|&before| before == lift) {
                self.write(frame, lift);
            }
        }
        true
    }

    fn take_voice(&mut self, source: InputId, frame: Frame, packet: Ump) {
        if let Keys::LetGo { channel: let_go } = self.state.take(source, packet)
            && let Some(of) = packet.group().map(|group| group.get())
        {
            self.end_held(source, frame, |key| {
                key.0 == of && let_go.is_none_or(|channel| key.1 == channel)
            });
        }
        if self.recording.is_none() {
            return;
        }
        match note_key(packet) {
            Some(key) if packet.is_note_off() => self.release_key(source, frame, key, packet),
            Some(key) if is_note_on(packet) => self.strike(source, frame, key, packet),
            _ => self.write(frame, packet),
        }
    }

    fn strike(&mut self, source: InputId, frame: Frame, key: (u8, u8, u8), on: Ump) {
        if self.kept >= Self::CAPACITY {
            self.lost = self.lost.saturating_add(1);
            return;
        }
        let Some(off) = note_off_ending(on) else {
            return;
        };
        let Some(keys) = &mut self.recording else {
            return;
        };
        let mut inputs = Vec::new();
        // A key that is down is struck again: the note before ends first.
        if let Some(down) = keys.remove(&key) {
            inputs = down.inputs;
            self.write(frame, down.off);
        }
        if !inputs.contains(&source) {
            inputs.push(source);
        }
        let at = self.laps.last().map_or(0, |lap| lap.items.len());
        self.write(frame, on);
        if let Some(keys) = &mut self.recording {
            let struck = Some((frame, at));
            keys.insert(
                key,
                KeyDown {
                    inputs,
                    off,
                    struck,
                },
            );
        }
    }

    /// `source` lets `key` go: the note ends when no input holds it.
    fn release_key(&mut self, source: InputId, frame: Frame, key: (u8, u8, u8), off: Ump) {
        let Some(keys) = &mut self.recording else {
            return;
        };
        let Some(down) = keys.get_mut(&key) else {
            return;
        };
        down.inputs.retain(|&input| input != source);
        if down.inputs.is_empty() {
            keys.remove(&key);
            self.write(frame, off);
        }
    }

    /// Ends the notes of `source` whose keys `is_ended` says.
    fn end_held(
        &mut self,
        source: InputId,
        frame: Frame,
        is_ended: impl Fn(&(u8, u8, u8)) -> bool,
    ) {
        let Some(keys) = &self.recording else {
            return;
        };
        let ended: Vec<_> = keys
            .iter()
            .filter(|(key, down)| is_ended(key) && down.inputs.contains(&source))
            .map(|(&key, down)| (key, down.off))
            .collect();
        for (key, off) in ended {
            self.release_key(source, frame, key, off);
        }
    }

    fn release(&mut self, source: InputId, frame: Frame) {
        let lifts = self.state.lifts_of(source);
        self.state.release_all(source);
        self.end_held(source, frame, |_| true);
        for lift in lifts {
            self.write(frame, lift);
        }
        let messages = self.messages.len();
        self.messages.retain(|&(of, ..), _| of != source);
        self.partial = self.messages.values().map(Vec::len).sum();
        self.lost = self
            .lost
            .saturating_add((messages - self.messages.len()) as u64);
    }

    /// Forgets the message part way through at `message`, if there is one.
    fn drop_message(&mut self, message: (InputId, u8, Option<u8>)) -> Option<Vec<Ump>> {
        let parts = self.messages.remove(&message)?;
        self.partial -= parts.len();
        Some(parts)
    }

    /// Takes a packet of System Exclusive: the message is written where it ends.
    fn take_data(&mut self, source: InputId, frame: Frame, packet: Ump, arrival: Arrival) {
        let &[first, second, ..] = packet.words() else {
            return;
        };
        let status = (first >> 20) as u8 & 0xF;
        // Mixed Data Sets are not System Exclusive.
        if status > 3 {
            return;
        }
        let is_sysex7 = packet.message_type() == MessageType::SysEx7;
        let stream = (!is_sysex7).then_some((first >> 8) as u8);
        let Some(group) = packet.group().map(|group| group.get()) else {
            return;
        };
        // Read here too: a General MIDI message that comes in several packets ends the notes
        // where it ends, ahead of its packets.
        let is_reset = is_sysex7 && self.reset(source, frame, packet);
        let message = (source, group, stream);
        let is_whole_or_start = status <= 1;
        // MIDI-CI: a universal message whose first sub-id is 0x0D.
        let is_midi_ci = is_sysex7
            && is_whole_or_start
            && matches!((first >> 8) as u8, 0x7E | 0x7F)
            && (second >> 24) as u8 == 0x0D;
        if is_midi_ci {
            return;
        }
        match status {
            0 => {
                // A General MIDI System On forgets what was set, and ends the notes.
                self.write(frame, packet);
                if self.recording.is_some() || is_reset {
                    self.count_late(arrival);
                }
            }
            1 => {
                if self.drop_message(message).is_some() {
                    self.lost = self.lost.saturating_add(1);
                }
                if self.partial >= Self::PARTIAL_PACKETS {
                    self.lost = self.lost.saturating_add(1);
                } else {
                    self.partial += 1;
                    self.messages.insert(message, Vec::from([packet]));
                }
            }
            _ => {
                let Some(parts) = self.messages.get_mut(&message) else {
                    return;
                };
                parts.push(packet);
                self.partial += 1;
                if parts.len() > Self::MESSAGE_PACKETS || self.partial > Self::PARTIAL_PACKETS {
                    self.drop_message(message);
                    self.lost = self.lost.saturating_add(1);
                } else if status == 3 {
                    for part in self.drop_message(message).unwrap_or_default() {
                        self.write(frame, part);
                    }
                    // The message came when its last packet did.
                    if self.recording.is_some() {
                        self.count_late(arrival);
                    }
                }
            }
        }
    }

    /// Counts a message that was recorded or changed the inputs' state, if it came late.
    fn count_late(&mut self, arrival: Arrival) {
        if arrival == Arrival::Late {
            self.late = self.late.saturating_add(1);
        }
    }

    /// Records `packet` on the beat of `frame`, if a lap is being recorded.
    fn write(&mut self, frame: Frame, packet: Ump) {
        if self.recording.is_none() {
            return;
        }
        if self.kept >= Self::CAPACITY && !packet.is_note_off() {
            self.lost = self.lost.saturating_add(1);
            return;
        }
        let Some(lap) = self.laps.last() else {
            return;
        };
        // Beats do not go back within a lap.
        let after = lap.items.last().map_or(lap.first, |item| item.beat);
        let beat = self.beat_at(frame, lap).max(after);
        if let Some(lap) = self.laps.last_mut() {
            lap.items.push(Item::new(beat, packet));
            self.kept += 1;
        }
    }

    /// Returns the next message of the recording with its beat, or `None` if there is no new one.
    ///
    /// They come as they were recorded, so the beats go back where a lap begins. First comes what
    /// was set where the recording began.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputState};
    /// use tutti_units::Beat;
    ///
    /// let range = Beat::ZERO..;
    /// let mut recorder = ClipRecorder::new(range, &InputState::new()).ok_or("an empty range")?;
    /// assert_eq!(recorder.try_next(), None);
    /// # Ok::<(), &str>(())
    /// ```
    pub fn try_next(&mut self) -> Option<(Beat, Ump)> {
        loop {
            let (at, item) = self.read;
            let lap = self.laps.get(at)?;
            // What was set comes once, with the first lap.
            let ahead = if at == 0 {
                &lap.settings
            } else {
                &lap.pedals_again
            };
            let next = if item < ahead.len() {
                ahead.get(item).map(|&packet| (lap.first, packet))
            } else {
                let item = lap.items.get(item - ahead.len());
                item.map(|item| (item.beat, item.packet))
            };
            if next.is_some() {
                self.read = (at, item + 1);
                return next;
            }
            if at + 1 == self.laps.len() {
                return None;
            }
            self.read = (at + 1, 0);
        }
    }

    /// Ends the recording where it has got to: the frame the last [`advance`](Self::advance) took
    /// it up to. Call it before you drop a recorder that is not [finished](Self::is_finished), and
    /// then read [`try_next`](Self::try_next) to its end, so that what is drawn from it has no key
    /// or pedal left down.
    ///
    /// The lap being recorded ends on the beat the song has reached there, and its keys and pedals
    /// are let go on it, in `try_next` as in the clip. The clip and the takes are those that
    /// [`to_clip`](Self::to_clip) and [`to_takes`](Self::to_takes) give just before the call. What
    /// waits for a later `advance` is left out, and from then on the recorder takes nothing.
    ///
    /// - Calling it again, or on a finished recorder, does nothing.
    /// - Before the song came to the range, the recording is over with nothing in it.
    /// - On the frame a loop wraps, the lap ends on the loop's end and no next one begins.
    /// - A key that would be the next lap's [early downbeat](Self::EARLY_DOWNBEAT) stays where it
    ///   was struck, short, as there is no next lap.
    ///
    /// To take all that was played before now, first call `advance` with the frame the song has
    /// reached. A message on that frame itself is left out.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputState};
    /// use tutti_units::Beat;
    ///
    /// let range = Beat::ZERO..;
    /// let mut recorder = ClipRecorder::new(range, &InputState::new()).ok_or("an empty range")?;
    /// recorder.finish();
    /// assert!(recorder.is_finished());
    /// # Ok::<(), &str>(())
    /// ```
    pub fn finish(&mut self) {
        if self.is_finished {
            return;
        }
        if let Some(lap) = self.laps.last()
            && lap.last.is_none()
        {
            let (last, ends) = self.closing(lap);
            if let Some(lap) = self.laps.last_mut() {
                lap.items
                    .extend(ends.into_iter().map(|packet| Item::new(last, packet)));
                lap.last = Some(last);
            }
        }
        self.recording = None;
        self.end_recording();
    }

    /// Returns whether the recording is over: nothing more will be recorded.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputState};
    /// use tutti_units::Beat;
    ///
    /// let range = Beat::ZERO..;
    /// let recorder = ClipRecorder::new(range, &InputState::new()).ok_or("an empty range")?;
    /// assert!(!recorder.is_finished());
    /// # Ok::<(), &str>(())
    /// ```
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.is_finished
    }

    /// Returns how many messages were lost or came late.
    ///
    /// A message is *lost* past a capacity, or where it is System Exclusive that never ended. It is
    /// *late* where [`receive`](Self::receive) got it, or the last of its packets, after an
    /// [`advance`](Self::advance) had passed its frame: it takes effect later than it was played.
    /// The `advance` that takes it counts it.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputState};
    /// use tutti_units::Beat;
    ///
    /// let range = Beat::ZERO..;
    /// let recorder = ClipRecorder::new(range, &InputState::new()).ok_or("an empty range")?;
    /// assert_eq!(recorder.losses().lost, 0);
    /// # Ok::<(), &str>(())
    /// ```
    #[must_use]
    pub fn losses(&self) -> Losses {
        Losses::lost(self.lost) + Losses::late(self.late) + self.state.losses()
    }

    /// The beat a lap ends on, and the messages that would end it now.
    fn closing(&self, lap: &Lap) -> (Beat, Vec<Ump>) {
        let recorded = lap.items.last().map_or(lap.first, |item| item.beat);
        if let Some(last) = lap.last {
            return (last, Vec::new());
        }
        // A loop may take the song back on the frame that comes next.
        let reached = self
            .transport_at(frame_before(self.heard))
            .map_or(lap.first, |transport| beat_reached(transport, self.heard));
        let end = self.tracker.end();
        let reached = end.map_or(reached, |end| end.min(reached));
        let now = reached.max(recorded);
        let down = self.recording.iter().flat_map(KeysDown::values);
        let mut ends: Vec<Ump> = down.map(|down| down.off).collect();
        ends.extend(
            self.state
                .pedals_down(None)
                .into_iter()
                .map(|pedal| pedal.1),
        );
        (now, ends)
    }

    /// What a lap has and what ends it: on its own, or following the lap before.
    fn packets_of(&self, lap: &Lap, is_alone: bool) -> Vec<(Beat, Ump)> {
        let (last, ends) = self.closing(lap);
        let ahead = if is_alone {
            &lap.settings
        } else {
            &lap.pedals_again
        };
        let mut packets: Vec<_> = ahead.iter().map(|&packet| (lap.first, packet)).collect();
        let items = lap.items.iter().filter(|item| !item.is_moved);
        packets.extend(items.map(|item| (item.beat, item.packet)));
        packets.extend(ends.into_iter().map(|packet| (last, packet)));
        packets
    }

    /// The config of a clip that has the laps `laps`.
    fn config_of<'a>(&self, laps: impl Iterator<Item = &'a Lap>) -> MidiClipConfig {
        let mut bounds: Option<(Beat, Beat)> = None;
        for lap in laps {
            let (last, _) = self.closing(lap);
            let (first, end) = bounds.unwrap_or((lap.first, last));
            bounds = Some((first.min(lap.first), end.max(last)));
        }
        let length = |from: Beat, to: Beat| BeatDuration::new((to - from).get());
        if let Some((first, last)) = bounds
            && last > first
        {
            let config = MidiClipConfig::new(first).with_content_start(first);
            return config.with_length(length(first, last));
        }
        // Nothing is recorded yet: the range, where it says.
        let (start, end) = (self.tracker.start(), self.tracker.end());
        let first = start.or(bounds.map(|(first, _)| first));
        let first = first.unwrap_or(Beat::ZERO);
        let config = MidiClipConfig::new(first).with_content_start(first);
        match start.zip(end) {
            Some((start, end)) => config.with_length(length(start, end)),
            None => config,
        }
    }

    /// Returns the recording as one clip, with the laps over one another, and the config that
    /// plays it where it was recorded. While it is recorded, this is the clip as it would be if it
    /// ended now.
    ///
    /// The notes are on the song's beats, so the config's
    /// [`content_start`](MidiClipConfig::content_start) is its start. Its start and length are
    /// those of what was recorded so far. While that is nothing, they are those of a range with
    /// both bounds, and with another range the config has no length and starts where the range
    /// does, or on beat 0. [`MidiClipConfig::check`] takes it in every case. Making the clip costs time
    /// in proportion to the recording: draw what [`try_next`](Self::try_next) gives, and do not
    /// call this for each picture of a long one.
    ///
    /// # Examples
    ///
    /// See [`ClipRecorder`](Self#examples).
    #[must_use]
    pub fn to_clip(&self) -> (ClipTimeline, MidiClipConfig) {
        let config = self.config_of(self.laps.iter());
        let laps = self.laps.iter().enumerate();
        let laps: Vec<_> = laps
            .map(|(at, lap)| self.packets_of(lap, at == 0))
            .collect();
        (clip_of(&overdubbed(laps)), config)
    }

    /// Returns a clip for each lap, and the config that plays any of them where it was recorded.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{ClipRecorder, InputState};
    /// use tutti_units::Beat;
    ///
    /// let range = Beat::ZERO..;
    /// let recorder = ClipRecorder::new(range, &InputState::new()).ok_or("an empty range")?;
    /// let (takes, _) = recorder.to_takes();
    /// assert!(takes.is_empty());
    /// # Ok::<(), &str>(())
    /// ```
    #[must_use]
    pub fn to_takes(&self) -> (Vec<ClipTimeline>, MidiClipConfig) {
        let takes = self.laps.iter();
        let takes = takes.map(|lap| clip_of(&self.packets_of(lap, true)));
        (takes.collect(), self.config_of(self.laps.iter()))
    }
}

impl Item {
    fn new(beat: Beat, packet: Ump) -> Self {
        Self {
            beat,
            packet,
            is_moved: false,
        }
    }
}

/// Returns whether `packet` is a message about the note `key`.
fn is_of_note(packet: Ump, key: (u8, u8, u8)) -> bool {
    note_key(packet) == Some(key)
}

fn frame_before(frame: Frame) -> Frame {
    Frame::new(frame.get().saturating_sub(1))
}

/// The beat that the song has reached on `frame` under `transport`, which played up to it. On
/// the frame on which its loop wraps, that is the end of the loop and not the start.
fn beat_reached(transport: &Transport, frame: Frame) -> Beat {
    let now = transport.position_at(frame).beat;
    let before = transport.position_at(frame_before(frame)).beat;
    match transport.loop_region() {
        Some(region) if now < before => region.end(),
        _ => now,
    }
}

fn clip_of(packets: &[(Beat, Ump)]) -> ClipTimeline {
    // Beats are those of a transport, which are finite.
    ClipTimeline::ordered(packets).unwrap_or_default()
}

/// Puts the laps over one another: a note ends where a later lap's note of its key begins.
fn overdubbed(laps: Vec<Vec<(Beat, Ump)>>) -> Vec<(Beat, Ump)> {
    if laps.len() < 2 {
        return laps.into_iter().flatten().collect();
    }
    // Where each note is among all packets: its Note On, and its Note Off.
    let mut notes: BTreeMap<(u8, u8, u8), Vec<(usize, usize)>> = BTreeMap::new();
    let mut packets: Vec<(Beat, Ump)> = Vec::new();
    for lap in laps {
        let mut open = BTreeMap::new();
        for (beat, packet) in lap {
            let at = packets.len();
            packets.push((beat, packet));
            if !is_voice(packet) {
                continue;
            }
            let Some(key) = note_key(packet) else {
                continue;
            };
            if is_note_on(packet) {
                open.insert(key, at);
            } else if packet.is_note_off()
                && let Some(on) = open.remove(&key)
            {
                notes.entry(key).or_default().push((on, at));
            }
        }
    }
    // Where each packet goes: its beat, and its place among those of that beat.
    let mut places: Vec<Option<(Beat, usize)>> = packets
        .iter()
        .enumerate()
        .map(|(at, &(beat, _))| Some((beat, 2 * at + 1)))
        .collect();
    let beat_of = |at: usize| packets.get(at).map_or(Beat::ZERO, |&(beat, _)| beat);
    for of_a_key in notes.values_mut() {
        of_a_key.sort_by_key(|&(on, _)| (ordered(beat_of(on)), on));
        for pair in of_a_key.windows(2) {
            let &[(on, off), (next, _)] = pair else {
                continue;
            };
            // It is over before the next begins, or ahead of it on the same beat.
            if (ordered(beat_of(off)), off) < (ordered(beat_of(next)), next) {
                continue;
            }
            let ends = if beat_of(on) == beat_of(next) {
                // Two that begin together are one.
                [Some(on), Some(off)]
            } else {
                if let Some(place) = places.get_mut(off) {
                    // Just ahead of the Note On that ends it.
                    *place = Some((beat_of(next), 2 * next));
                }
                [None, None]
            };
            for gone in ends.into_iter().flatten() {
                if let Some(place) = places.get_mut(gone) {
                    *place = None;
                }
            }
        }
    }
    let placed = places.into_iter().zip(&packets);
    let mut placed: Vec<_> = placed
        .filter_map(|(place, &(_, packet))| place.map(|place| (place, packet)))
        .collect();
    placed.sort_by_key(|&((beat, place), _)| (ordered(beat), place));
    placed
        .into_iter()
        .map(|((beat, _), packet)| (beat, packet))
        .collect()
}

/// A beat as a number that sorts as it does.
fn ordered(beat: Beat) -> i64 {
    let bits = beat.get().to_bits() as i64;
    bits ^ (((bits >> 63) as u64) >> 1) as i64
}

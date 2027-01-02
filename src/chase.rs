//! What a [`ClipPlayer`](crate::ClipPlayer) sends to bring its output where its clip is: the
//! paced chase of the General MIDI 2 MPE receiver that reads the clip, against a record of what
//! the output was sent, for each Group.

use alloc::boxed::Box;
use core::ops::ControlFlow;

use tutti_general_midi::mpe::{self, ChaseCursor};
use tutti_general_midi::receiver::Modes;
use tutti_ump::stream::Protocol;
use tutti_ump::{Form, Group, Message, Ump};
use tutti_universal_sysex::tuning::Capacity;
use tutti_universal_sysex::{DeviceId, universal};

use crate::clip::ClipTimeline;
use crate::index::{is_of_a_note, place};
use crate::reading::{GROUPS, Reading, config};

/// The packets of a chase one call writes.
const PACKETS: usize = 4096;

/// What a call may still read and write of a chase.
#[derive(Clone, Copy, Default)]
pub(crate) struct Budget {
    /// The steps the receiver that reads may still take.
    steps: usize,
    /// The packets that may still be written.
    writes: usize,
}

impl Budget {
    /// What one call may read, `steps`, and write, [`PACKETS`].
    pub(crate) const fn for_call(steps: usize) -> Self {
        Self {
            steps,
            writes: PACKETS,
        }
    }
}

/// Where a chase of the position stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    /// Settings that the notes at the position sound by are yet to be sent.
    Settings,
    /// Only tuning programs that no Channel has selected are.
    Tunings,
    Done,
}

/// The Group whose state [`Chase::reading`] has, and how far it has read.
#[derive(Clone, Copy)]
struct Loaded {
    group: usize,
    checkpoint: Option<usize>,
    /// How many of the checkpoint's packets are read.
    applied: usize,
    /// Whether all of the checkpoint is.
    restored: bool,
    /// How many of the Group's events in the clip that a chase reads are.
    read: usize,
}

/// What the output was sent of each Group.
mod records {
    use alloc::boxed::Box;

    use tutti_general_midi::mpe;
    use tutti_universal_sysex::universal;

    /// What the output was sent of one Group.
    pub(super) struct Told {
        pub(super) record: Box<mpe::Checkpoint>,
        /// The System Exclusive messages of the clip on their way into the record.
        pub(super) reader: universal::Reader,
    }

    /// The record of each Group, handed out by [`of`](Self::of) only, so that none is read or
    /// written as if its instrument were still as it was left.
    pub(super) struct Records {
        told: Box<[Told]>,
        /// Bit `g`: the instrument of Group `g` may have changed since its record was last
        /// handed out.
        changed: u16,
    }

    impl Records {
        pub(super) fn new(told: Box<[Told]>) -> Self {
            Self { told, changed: 0 }
        }

        /// What Group `group` was sent. Where its instrument may have changed, the record
        /// forgets all of it first.
        pub(super) fn of(&mut self, group: usize) -> Option<&mut Told> {
            let told = self.told.get_mut(group)?;
            let bit = 1 << group;
            if self.changed & bit != 0 {
                self.changed &= !bit;
                told.record.forget_instrument();
            }
            Some(told)
        }

        /// Says that something else may have sent to any instrument. Of every Group: it may
        /// have sent to one this player never did.
        pub(super) fn instruments_may_have_changed(&mut self) {
            self.changed = u16::MAX;
        }

        /// Drops what the readers of the Groups of `groups` have of a message.
        pub(super) fn reset_readers(&mut self, groups: u16) {
            for (group, told) in self.told.iter_mut().enumerate() {
                if groups & (1 << group) != 0 {
                    told.reader.reset();
                }
            }
        }
    }
}

/// The passes of a job over its Groups.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// The pedals and switches left down are lifted.
    Lift,
    /// All that notes sound by.
    Settings,
    /// The tuning programs no Channel has selected, while the clip plays on.
    Tunings,
    /// The pedals and switches left down are lifted, at a stop.
    LiftToStart,
    /// Everything back to where a receiver starts.
    Back,
}

#[derive(Clone, Copy)]
struct Job {
    pass: Pass,
    /// The clip's first event that is not before the position.
    end: usize,
    /// Bit `g`: Group `g` is yet to be walked in this pass.
    next: u16,
}

/// The walk of one Group that is part way.
#[derive(Clone, Copy)]
struct Walk {
    group: usize,
    to_start: bool,
    cursor: ChaseCursor,
    /// Its job was dropped: the walk ends with the message it is part way through.
    dropped: bool,
}

/// What a clip has told the channels up to a position, and what is yet to be sent of it.
pub(crate) struct Chase {
    /// The room for tuning programs, and the modes, that it was made with.
    made: (Capacity, Modes),
    reading: Reading,
    told: Records,
    /// Bit `g`: the output was sent something of Group `g` since it was last at the start.
    sounding: u16,
    /// Bit `g`: it may have been sent a tuning program of Group `g`.
    tuned: u16,
    /// Bit `g`: the output has what the clip states of Group `g` before event `start` of it, and was
    /// sent nothing but notes since. So a jump back there, as each repeat of a loop is, reads
    /// nothing of the Group.
    up_to_date: u16,
    /// The clip's first event that is not before the position last chased.
    start: usize,
    /// The clip's next event.
    played: usize,
    loaded: Option<Loaded>,
    job: Option<Job>,
    walk: Option<Walk>,
    /// A packet of a walk that the output refused. The record has it, so it goes first.
    pending: Option<Ump>,
    /// Whether a System Exclusive message of a walk is part way sent.
    open: bool,
    /// The packets of a stop that the output refused.
    refused: u64,
}

use records::{Records, Told};

impl Told {
    fn sent(&mut self, packet: Ump) {
        self.record.record_sent_ump(&mut self.reader, packet);
    }
}

impl Chase {
    /// A chase for receivers in `modes` with room for `tuning`. Allocates; nothing else does.
    pub(crate) fn new(tuning: Capacity, modes: Modes) -> Self {
        let told = (0..16)
            .filter_map(Group::new)
            .map(|group| Told {
                record: Box::new(mpe::Checkpoint::new(config(tuning, modes))),
                reader: universal::Reader::new(group, DeviceId::DEFAULT),
            })
            .collect();
        const { assert!(GROUPS == 16) };
        Self {
            made: (tuning, modes),
            reading: Reading::new(tuning, modes),
            told: Records::new(told),
            sounding: 0,
            tuned: 0,
            up_to_date: 0,
            start: 0,
            played: 0,
            loaded: None,
            job: None,
            walk: None,
            pending: None,
            open: false,
            refused: 0,
        }
    }

    /// The room for tuning programs, and the modes, it was made with.
    pub(crate) const fn made_with(&self) -> (Capacity, Modes) {
        self.made
    }

    /// What the receiver reading the clip refused, and the output of a stop, cumulative.
    pub(crate) fn losses(&self) -> u64 {
        let losses = self.reading.losses();
        let lost = losses.refused.saturating_add(losses.lost);
        lost.saturating_add(self.refused)
    }

    /// Records a packet of the clip, or of the end of its notes, that the output took.
    pub(crate) fn sent(&mut self, packet: Ump) {
        let Some(group) = packet.group().map(|group| usize::from(group.get())) else {
            return;
        };
        if let Some(told) = self.told.of(group) {
            told.sent(packet);
            self.sounding |= 1 << group;
            if !is_of_a_note(&packet) {
                self.up_to_date &= !(1 << group);
            }
        }
    }

    /// Says the clip is another one.
    pub(crate) fn forget(&mut self) {
        self.replace_job(None);
        self.loaded = None;
        self.up_to_date = 0;
        self.played = 0;
    }

    /// Drops the chase under way, for a player that sends nothing more of its clip. A System
    /// Exclusive message part way sent is finished first
    /// ([`finish_message`](Self::finish_message)).
    pub(crate) fn drop_job(&mut self) {
        self.replace_job(None);
        if !self.open {
            self.walk = None;
            self.pending = None;
        }
    }

    /// Forgets what the output was sent, as something else may have sent to it since: the next
    /// chase sends all that the clip states.
    pub(crate) fn reset_record(&mut self) {
        self.drop_job();
        self.loaded = None;
        self.up_to_date = 0;
        self.played = 0;
        self.told.reset_readers(self.sounding);
        // Each record forgets when it is next handed out, not all 16 in this call.
        self.told.instruments_may_have_changed();
        self.sounding = 0;
    }

    /// Takes up `job` in place of the one under way. A message its walk is part way through is
    /// finished first, by that walk ([`finish_message`](Self::finish_message)).
    fn replace_job(&mut self, job: Option<Job>) {
        self.job = job;
        if let Some(walk) = &mut self.walk {
            walk.dropped = true;
        }
    }

    /// Whether the chase under way is of the position before event `cursor` of `clip`, with
    /// nothing of the clip played since it started: a jump there goes on with it.
    pub(crate) fn resumes(&self, clip: &ClipTimeline, cursor: usize) -> bool {
        self.progress() == Progress::Settings
            && self
                .job
                .is_some_and(|job| chases_the_same(clip, job.end, cursor))
    }

    /// Starts the chase of the position before event `cursor` of `clip`, or goes on with the
    /// one [`resumes`](Self::resumes) says it may.
    pub(crate) fn start(&mut self, clip: &ClipTimeline, cursor: usize) {
        if self.resumes(clip, cursor) {
            return;
        }
        if !chases_the_same(clip, self.start, cursor) {
            self.up_to_date = 0;
        }
        self.start = cursor;
        self.tuned |= clip.index().tuned;
        self.played = cursor;
        self.replace_job(Some(Job {
            pass: Pass::Lift,
            end: cursor,
            next: self.sounding,
        }));
    }

    /// Starts to bring the output back to where a receiver starts, if it was sent anything.
    pub(crate) fn go_back(&mut self) {
        let returning = self
            .job
            .is_some_and(|job| matches!(job.pass, Pass::LiftToStart | Pass::Back));
        if returning || (self.job.is_none() && self.sounding == 0) {
            return;
        }
        self.up_to_date = 0;
        self.replace_job(Some(Job {
            pass: Pass::LiftToStart,
            end: 0,
            next: self.sounding,
        }));
    }

    /// Says that the clip's events up to `cursor` went out.
    pub(crate) fn played_to(&mut self, cursor: usize) {
        self.played = cursor;
    }

    pub(crate) fn progress(&self) -> Progress {
        match self.job.map(|job| job.pass) {
            None | Some(Pass::LiftToStart | Pass::Back) => Progress::Done,
            Some(Pass::Lift | Pass::Settings) => Progress::Settings,
            Some(Pass::Tunings) => Progress::Tunings,
        }
    }

    /// Whether nothing is to be sent, and nothing to be returned at a stop.
    pub(crate) fn is_idle(&self) -> bool {
        self.job.is_none() && self.pending.is_none() && !self.open && self.sounding == 0
    }

    /// Sends the rest of the message a walk is part way through. Returns whether no System
    /// Exclusive message is part way sent, which nothing may cut.
    pub(crate) fn finish_message(&mut self, send: &mut dyn FnMut(Ump) -> bool) -> bool {
        if !self.flush(send) {
            return !self.open;
        }
        let Self {
            reading,
            told,
            walk,
            pending,
            open,
            ..
        } = self;
        if let Some(part) = walk
            && let Some(told) = told.of(part.group)
        {
            // A message is a few packets, so it is not paced.
            let mut budget = Budget {
                writes: usize::MAX,
                ..Budget::default()
            };
            let emit = emitter(pending, open, &mut budget, send);
            // The record has the reading receiver's room.
            let _ = reading
                .receiver
                .finish_message(&mut *told.record, &mut part.cursor, emit);
            if pending.is_none() && part.dropped {
                *walk = None;
            }
        }
        !*open
    }

    /// Sends the packet the output last refused. Returns whether none is left.
    fn flush(&mut self, send: &mut dyn FnMut(Ump) -> bool) -> bool {
        if let Some(packet) = self.pending {
            if !send(packet) {
                return false;
            }
            self.pending = None;
            self.open = opens(packet, self.open);
        }
        true
    }

    /// Reads and sends on towards the position while `budget` lasts and `send` takes what it is
    /// given; the unselected tuning programs only when `tunings`.
    pub(crate) fn work(
        &mut self,
        clip: &ClipTimeline,
        midi1: bool,
        tunings: bool,
        budget: &mut Budget,
        send: &mut dyn FnMut(Ump) -> bool,
    ) {
        // What a dropped walk began goes before a new one is made.
        if !self.finish_message(send) || self.pending.is_some() {
            return;
        }
        while let Some(job) = self.job {
            if job.pass == Pass::Tunings && !tunings {
                return;
            }
            if job.next == 0 {
                self.next_pass(clip, job);
                continue;
            }
            if budget.writes == 0 {
                return;
            }
            let group = job.next.trailing_zeros() as usize;
            // The second walk reads the clip on to where it has played, so that its source has
            // heard what the record has.
            let end = match job.pass {
                Pass::Settings => Some(job.end),
                Pass::Tunings => Some(self.played),
                Pass::Lift | Pass::LiftToStart | Pass::Back => None,
            };
            if let Some(end) = end
                && !self.load(clip, group, end, budget)
            {
                return;
            }
            let done = if matches!(job.pass, Pass::Lift | Pass::LiftToStart) {
                let writes = budget.writes;
                let done = self.lift(group, midi1, budget, send);
                if budget.writes != writes {
                    self.up_to_date &= !(1 << group);
                }
                done
            } else {
                self.walk_on(group, job.pass == Pass::Back, midi1, budget, send)
            };
            if !done {
                let stopping = matches!(job.pass, Pass::LiftToStart | Pass::Back);
                if stopping && self.pending.is_some() {
                    self.refused = self.refused.saturating_add(1);
                }
                return;
            }
            self.walk = None;
            if job.pass == Pass::Settings {
                self.up_to_date |= 1 << group;
            }
            if job.pass == Pass::Back {
                self.sounding &= !(1 << group);
                // The next chase writes all it wrote to a fresh output.
                if let Some(told) = self.told.of(group) {
                    told.record.reset();
                    told.reader.reset();
                }
            }
            self.job = Some(Job {
                next: job.next & !(1 << group),
                ..job
            });
        }
    }

    /// Goes on from a pass that has walked all its Groups.
    fn next_pass(&mut self, clip: &ClipTimeline, job: Job) {
        let groups = self.sounding | clip.index().groups;
        self.job = match job.pass {
            Pass::Lift => Some(Job {
                pass: Pass::Settings,
                next: groups & !self.up_to_date,
                ..job
            }),
            // Only a Group that may have a tuning program stored has any for a second walk.
            Pass::Settings => Some(Job {
                pass: Pass::Tunings,
                next: groups & self.tuned,
                ..job
            }),
            Pass::Tunings => None,
            Pass::LiftToStart => Some(Job {
                pass: Pass::Back,
                next: self.sounding,
                ..job
            }),
            Pass::Back => {
                self.tuned = 0;
                None
            }
        };
    }

    /// Lifts the switches the output has down on `group`. Returns whether all are.
    fn lift(
        &mut self,
        group: usize,
        midi1: bool,
        budget: &mut Budget,
        send: &mut dyn FnMut(Ump) -> bool,
    ) -> bool {
        let Self {
            reading,
            told,
            pending,
            open,
            ..
        } = self;
        let (Some(cursor), Some(told)) = (cursor(group, midi1), told.of(group)) else {
            return true;
        };
        let emit = emitter(pending, open, budget, send);
        // The record has the reading receiver's room.
        reading
            .receiver
            .lift_switches(&mut *told.record, &cursor, emit)
            .map_or(true, |flow| flow.is_continue())
    }

    /// Walks `group` on: towards where the reading receiver is, or back to its start. A walk
    /// part way goes on in the protocol it was made with; `midi1` is for a new one. Returns
    /// whether the walk is over.
    fn walk_on(
        &mut self,
        group: usize,
        to_start: bool,
        midi1: bool,
        budget: &mut Budget,
        send: &mut dyn FnMut(Ump) -> bool,
    ) -> bool {
        let going = self
            .walk
            .is_some_and(|walk| walk.group == group && walk.to_start == to_start);
        if !going {
            let Some(mut cursor) = cursor(group, midi1) else {
                return true;
            };
            if self.job.is_some_and(|job| job.pass == Pass::Settings) {
                cursor = cursor.without_unselected_tuning();
            }
            self.walk = Some(Walk {
                group,
                to_start,
                cursor,
                dropped: false,
            });
        }
        let Self {
            reading,
            told,
            walk,
            pending,
            open,
            sounding,
            ..
        } = self;
        let (Some(walk), Some(told)) = (walk, told.of(group)) else {
            return true;
        };
        *sounding |= 1 << group;
        let emit = emitter(pending, open, budget, send);
        let receiver = &reading.receiver;
        let flow = if walk.to_start {
            receiver.chase_to_start_paced(&mut *told.record, &mut walk.cursor, emit)
        } else {
            receiver.chase_paced(&mut *told.record, &mut walk.cursor, emit)
        };
        // The record has the reading receiver's room.
        flow.map_or(true, |flow| flow.is_continue())
    }

    /// Brings the receiver to Group `group`'s state before event `next` of the clip: from the
    /// checkpoint before, or on from where it is when that is nearer. Returns whether it is
    /// there.
    fn load(
        &mut self,
        clip: &ClipTimeline,
        group: usize,
        next: usize,
        budget: &mut Budget,
    ) -> bool {
        let index = clip.index();
        let uses = index.groups & (1 << group) != 0;
        let chased = index.chased(group);
        // How many of the Group's events are before `next`.
        let end = chased.partition_point(|&place| place < next);
        // Checkpoints read in other modes are not what this receiver would have: the clip is
        // read from its start.
        let checkpoint = if uses && index.modes == self.made.1 {
            index
                .checkpoints
                .partition_point(|checkpoint| checkpoint.next <= next)
                .checked_sub(1)
        } else {
            None
        };
        let state = checkpoint.and_then(|at| {
            let checkpoint = index.checkpoints.get(at)?;
            checkpoint.groups.get(place(index.groups, group))
        });
        let from = state.map_or(0, |state| state.read);
        let goes_on = self.loaded.filter(|loaded| {
            loaded.group == group
                && loaded.read <= end
                && if loaded.restored {
                    loaded.read >= from
                } else {
                    loaded.checkpoint == checkpoint
                }
        });
        let mut loaded = match goes_on {
            Some(loaded) => loaded,
            None => {
                self.reading.reset();
                Loaded {
                    group,
                    checkpoint,
                    applied: 0,
                    restored: false,
                    read: from,
                }
            }
        };
        if !loaded.restored {
            if let Some(state) = state {
                while budget.steps > 0
                    && let Some(&packet) = state.packets.get(loaded.applied)
                {
                    budget.steps = budget.steps.saturating_sub(self.reading.feed(packet).steps);
                    loaded.applied += 1;
                }
                if loaded.applied == state.packets.len() {
                    self.reading.receiver.restore_parser_state(&state.parser);
                    loaded.restored = true;
                }
            } else {
                loaded.restored = true;
            }
        }
        while loaded.restored
            && loaded.read < end
            && budget.steps > 0
            && let Some(&(_, packet)) = chased
                .get(loaded.read)
                .and_then(|&place| clip.packets().get(place))
        {
            budget.steps = budget.steps.saturating_sub(self.reading.feed(packet).steps);
            loaded.read += 1;
        }
        self.loaded = Some(loaded);
        loaded.restored && loaded.read == end
    }
}

/// A new walk of Group `group`.
fn cursor(group: usize, midi1: bool) -> Option<ChaseCursor> {
    let group = u8::try_from(group).ok().and_then(Group::new)?;
    let protocol = if midi1 {
        Protocol::Midi1
    } else {
        Protocol::Midi2
    };
    Some(ChaseCursor::new(protocol).with_group(group))
}

/// Whether a System Exclusive message is part way sent after `packet`, where `open` says it was
/// before.
fn opens(packet: Ump, open: bool) -> bool {
    match packet.decode() {
        Ok(Message::SysEx7(_, sent)) => matches!(sent.form(), Form::Start | Form::Continue),
        _ => open,
    }
}

/// The visitor of a walk: it sends each packet, keeps one the output refuses, and stops with the
/// last packet of the budget.
fn emitter<'a>(
    pending: &'a mut Option<Ump>,
    open: &'a mut bool,
    budget: &'a mut Budget,
    send: &'a mut dyn FnMut(Ump) -> bool,
) -> impl FnMut(Ump) -> ControlFlow<()> + 'a {
    move |packet| {
        budget.writes = budget.writes.saturating_sub(1);
        if !send(packet) {
            *pending = Some(packet);
            return ControlFlow::Break(());
        }
        *open = opens(packet, *open);
        if budget.writes == 0 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// Whether a chase of the position before event `one` of `clip` reads the same events as one
/// before event `other`: only notes are between the two.
fn chases_the_same(clip: &ClipTimeline, one: usize, other: usize) -> bool {
    let (first, last) = (one.min(other), one.max(other));
    (0..GROUPS).all(|group| {
        let chased = clip.index().chased(group);
        chased
            .get(chased.partition_point(|&place| place < first))
            .is_none_or(|&place| place >= last)
    })
}

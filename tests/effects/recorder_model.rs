//! [`ClipRecorder`] against a model that goes through the song frame by frame: tempo changes,
//! loops, seeks, stops, several inputs, inputs let go, both protocols.

use std::collections::{BTreeMap, BTreeSet};

use tutti_midi_effects::tutti_timeline::{
    Command, LoopRegion, Machine, Playback, StopMode, Transport,
};
use tutti_midi_effects::tutti_ump::Ump;
use tutti_midi_effects::{ClipRecorder, InputId, InputState};
use tutti_music::MeterMap;
use tutti_tempo::{TempoMap, TempoPoint};
use tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};

use crate::recorder::ended;
use crate::recorder_state::Random;

/// The frames of the song that each case goes over.
const FRAMES: u64 = 6000;

/// A key: its Channel and note.
type Key = (u8, u8);

#[derive(Clone, Copy, Debug)]
enum Played {
    On(Key, u32),
    Off(Key),
    /// The sustain pedal, which only the first input has.
    Pedal(bool),
    ReleaseAll,
}

#[derive(Clone, Copy, Debug)]
struct Event {
    frame: u64,
    input: u32,
    played: Played,
}

struct Case {
    from: f64,
    to: Option<f64>,
    every_lap: bool,
    loop_end: Option<f64>,
    /// The frame on which the song is moved or stopped.
    halt: u64,
    spans: Vec<(u64, u64, Transport)>,
    /// The transport with the seek or the stop still to come.
    queued: Transport,
    /// Whether the recorder is given that, not the spans between the changes.
    is_queued: bool,
    events: Vec<Event>,
    is_midi2: bool,
}

impl Case {
    fn packet(&self, played: Played) -> Ump {
        let protocol = if self.is_midi2 {
            0x4000_0000
        } else {
            0x2000_0000
        };
        let note = |status: u32, (channel, note): Key| {
            protocol | status << 20 | u32::from(channel) << 16 | u32::from(note) << 8
        };
        let words = match played {
            Played::On(key, velocity) if self.is_midi2 => [note(9, key), velocity << 16],
            Played::On(key, velocity) => [note(9, key) | velocity, 0],
            Played::Off(key) if self.is_midi2 => [note(8, key), 0x1234_0000],
            Played::Off(key) => [note(8, key) | 30, 0],
            Played::Pedal(down) if self.is_midi2 => {
                [protocol | 0xB0_4000, if down { u32::MAX } else { 0 }]
            }
            Played::Pedal(down) => [protocol | 0xB0_4000 | if down { 127 } else { 0 }, 0],
            Played::ReleaseAll => [0, 0],
        };
        Ump::masked([words[0], words[1], 0, 0])
    }

    /// The Note Off that the recorder ends a note of `key` with.
    fn end_of(&self, key: Key) -> Ump {
        if self.is_midi2 {
            let word = 0x4080_0000 | u32::from(key.0) << 16 | u32::from(key.1) << 8;
            Ump::masked([word, 0x8000_0000, 0, 0])
        } else {
            let mut words = ended(key.1).words().to_vec();
            words[0] |= u32::from(key.0) << 16;
            Ump::masked([words[0], 0, 0, 0])
        }
    }
}

fn case(random: &mut Random) -> Case {
    let bpm = |bpm| Bpm::new(bpm).unwrap();
    let tempo = match random.below(3) {
        0 => TempoMap::constant(bpm(120.0)),
        1 => TempoMap::new([
            TempoPoint::step(Beat::ZERO, bpm(120.0)),
            TempoPoint::step(Beat::new(1.0), bpm(60.0)),
        ])
        .unwrap(),
        _ => TempoMap::new([
            TempoPoint::ramp_time(Beat::ZERO, bpm(90.0)),
            TempoPoint::step(Beat::new(3.0), bpm(200.0)),
        ])
        .unwrap(),
    };
    let rate = SampleRate::new(1000.0).unwrap();
    let loop_end = [None, Some(2.0), Some(3.0), Some(4.0)][random.below(4) as usize];
    let region = loop_end.map(|end| LoopRegion::new(Beat::ZERO, Beat::new(end)).unwrap());
    let transport = Transport::new(tempo, MeterMap::default(), rate, Samples::new(64))
        .with_playback(Playback::Playing {
            since: Frame::ZERO,
            from: Beat::ZERO,
        })
        .unwrap()
        .with_loop(region)
        .unwrap();
    let mut machine = Machine::new(transport);
    let halt = if random.below(2) == 0 {
        FRAMES - 100
    } else {
        200 + random.below(FRAMES - 300)
    };
    let at = Frame::new(halt).into();
    let command = if random.below(2) == 0 {
        Command::Seek { to: Beat::ZERO, at }
    } else {
        Command::Stop {
            at,
            mode: StopMode::Pause,
        }
    };
    machine.command(command, Frame::ZERO).unwrap();
    let spans = machine
        .transport()
        .spans(Frame::ZERO..Frame::new(FRAMES))
        .map(|(frames, transport)| (frames.start.get(), frames.end.get(), transport.clone()))
        .collect();

    let from = [0.0, 0.0, 0.5, 1.0][random.below(4) as usize];
    let length = [None, Some(1.0), Some(1.5), Some(2.0), Some(4.0)][random.below(5) as usize];
    let mut events = Vec::new();
    let mut frame = 0;
    // Often a few frames apart, so that some fall close before a wrap.
    loop {
        let near = [3, 20, 60, 300][random.below(4) as usize];
        frame += random.below(near);
        if frame >= FRAMES {
            break;
        }
        let input = random.below(3) as u32;
        let key = (random.below(2) as u8, 60 + random.below(3) as u8);
        let played = match random.below(12) {
            0..=4 => Played::On(key, 1 + random.below(127) as u32),
            5..=8 => Played::Off(key),
            9 | 10 => Played::Pedal(random.below(2) == 0),
            _ => Played::ReleaseAll,
        };
        let input = match played {
            Played::Pedal(_) => 0,
            _ => input,
        };
        events.push(Event {
            frame,
            input,
            played,
        });
    }
    Case {
        from,
        to: length.map(|length| from + length),
        every_lap: random.below(3) != 0,
        loop_end,
        halt,
        spans,
        queued: machine.transport().clone(),
        is_queued: random.below(2) == 0,
        events,
        is_midi2: random.below(2) == 0,
    }
}

type Take = Vec<(f64, Ump)>;

/// What is down, as the model has it.
#[derive(Default)]
struct Down {
    /// The keys, each with the inputs that hold it, its latest velocity and when that was.
    keys: BTreeMap<Key, (BTreeSet<u32>, u32, usize)>,
    /// The pedal, or `None` while none was ever moved.
    pedal: Option<bool>,
}

/// The lap the model records.
struct Lap {
    take: Take,
    /// The keys struck in it: the frame, and where its Note On is.
    struck: BTreeMap<Key, (u64, usize)>,
}

/// Where the song has got to on `frame` under `transport`, which played up to it: on the frame of
/// a wrap, that is the end of the loop.
fn reached(case: &Case, transport: &Transport, frame: u64) -> f64 {
    let position = |frame: u64| transport.position_at(Frame::new(frame)).beat.get();
    let now = position(frame);
    if now < position(frame - 1) {
        case.loop_end.unwrap()
    } else {
        now
    }
}

fn model(case: &Case) -> Vec<Take> {
    let transport = |frame: u64| {
        let span = case.spans.iter().find(|span| frame < span.1);
        &span.unwrap().2
    };
    let position = |frame: u64| transport(frame).position_at(Frame::new(frame));
    let is_rolling = |frame: u64| matches!(transport(frame).playback(), Playback::Playing { .. });
    let to = case.to.unwrap_or(f64::INFINITY);
    let is_inside = |frame: u64| {
        let beat = position(frame).beat.get();
        is_rolling(frame) && beat >= case.from - 1e-9 && beat < to - 1e-9
    };
    let mut takes = Vec::new();
    let mut down = Down::default();
    let mut lap: Option<Lap> = None;
    let mut events = case.events.iter().enumerate().peekable();
    for frame in 0..FRAMES {
        let is_halted = frame == case.halt;
        let beat = position(frame).beat.get();
        let is_wrap = !is_halted
            && frame > 0
            && is_rolling(frame)
            && is_rolling(frame - 1)
            && beat < position(frame - 1).beat.get() - 1e-9;
        let inside = is_inside(frame);
        if is_halted && lap.is_none() && !takes.is_empty() {
            break;
        }
        let mut is_over = false;
        if let Some(mut open) = lap.take_if(|_| !inside || is_wrap || is_halted) {
            let goes_on_the_frame = inside && is_wrap && case.every_lap;
            let old = transport(frame - 1);
            let last = if is_halted {
                reached(case, old, frame)
            } else if is_wrap {
                case.loop_end.unwrap()
            } else {
                to
            };
            let last = last.min(to);
            let last = last.max(open.take.last().map_or(last, |item| item.0));
            let mut moved = BTreeSet::new();
            for &key in down.keys.keys() {
                let early = open
                    .struck
                    .get(&key)
                    .filter(|&&(struck, _)| goes_on_the_frame && frame - struck < 50);
                match early {
                    Some(&(_, at)) => {
                        let after = open.take.iter().enumerate().skip(at);
                        let of_key = after.filter(|(_, item)| key_of(item.1) == Some(key));
                        moved.extend(of_key.map(|(at, _)| at));
                    }
                    None => open.take.push((last, case.end_of(key))),
                }
            }
            let mut at = 0;
            open.take.retain(|_| {
                at += 1;
                !moved.contains(&(at - 1))
            });
            if down.pedal == Some(true) {
                open.take.push((last, lift(case)));
            }
            takes.push(open.take);
            is_over = !(case.every_lap && case.loop_end.is_some() && !is_halted);
        }
        if is_over {
            break;
        }
        if lap.is_none() && inside {
            let first = if (beat - case.from).abs() < 0.01 {
                case.from
            } else {
                beat
            };
            let mut take = Vec::new();
            if let Some(pedal) = down.pedal {
                take.push((first, case.packet(Played::Pedal(pedal))));
            }
            let mut keys: Vec<_> = down.keys.iter().collect();
            keys.sort_by_key(|(_, held)| held.2);
            for (&key, held) in keys {
                take.push((first, case.packet(Played::On(key, held.1))));
            }
            lap = Some(Lap {
                take,
                struck: BTreeMap::new(),
            });
        }
        while let Some((order, event)) = events.next_if(|(_, event)| event.frame == frame) {
            let now = lap.as_ref().map(|lap| {
                let after = lap.take.last().map_or(beat, |item| item.0);
                beat.max(after).min(to)
            });
            take_event(case, &mut down, &mut lap, now.unwrap_or(beat), order, event);
        }
    }
    // A lap still open is given as it would be if it ended now.
    if let Some(mut open) = lap {
        let old = transport(FRAMES - 1);
        let now = reached(case, old, FRAMES).min(to);
        let now = now.max(open.take.last().map_or(now, |item| item.0));
        open.take
            .extend(down.keys.keys().map(|&key| (now, case.end_of(key))));
        if down.pedal == Some(true) {
            open.take.push((now, lift(case)));
        }
        takes.push(open.take);
    }
    takes
}

fn lift(case: &Case) -> Ump {
    case.packet(Played::Pedal(false))
}

fn take_event(
    case: &Case,
    down: &mut Down,
    lap: &mut Option<Lap>,
    beat: f64,
    order: usize,
    event: &Event,
) {
    let write = |lap: &mut Option<Lap>, packet| {
        if let Some(lap) = lap {
            lap.take.push((beat, packet));
        }
    };
    let input = event.input;
    match event.played {
        Played::On(key, velocity) => {
            let mut inputs = BTreeSet::new();
            if let Some(held) = down.keys.remove(&key) {
                inputs = held.0;
                write(lap, case.end_of(key));
            }
            inputs.insert(input);
            down.keys.insert(key, (inputs, velocity, order));
            if let Some(lap) = lap {
                lap.struck.insert(key, (event.frame, lap.take.len()));
            }
            write(lap, case.packet(event.played));
        }
        Played::Off(key) => {
            let Some(held) = down.keys.get_mut(&key) else {
                return;
            };
            if held.0.remove(&input) && held.0.is_empty() {
                down.keys.remove(&key);
                write(lap, case.packet(event.played));
            }
        }
        Played::Pedal(is_down) => {
            down.pedal = Some(is_down);
            write(lap, case.packet(event.played));
        }
        Played::ReleaseAll => {
            let keys: Vec<Key> = down.keys.keys().copied().collect();
            for key in keys {
                let held = down.keys.get_mut(&key).unwrap();
                if held.0.remove(&input) && held.0.is_empty() {
                    down.keys.remove(&key);
                    write(lap, case.end_of(key));
                }
            }
            if input == 0 && down.pedal == Some(true) {
                down.pedal = Some(false);
                write(lap, lift(case));
            }
        }
    }
}

fn key_of(packet: Ump) -> Option<Key> {
    let word = packet.words()[0];
    matches!((word >> 20) & 0xF, 8 | 9)
        .then_some(((word >> 16) as u8 & 0xF, (word >> 8) as u8 & 0x7F))
}

/// The recorder that was given `case` in pieces. With `is_checked`, the config is looked at after
/// each.
fn recorded(case: &Case, random: &mut Random, is_checked: bool) -> ClipRecorder {
    let from = Beat::new(case.from);
    let state = InputState::new();
    let recorder = match case.to {
        Some(to) => ClipRecorder::new(from..Beat::new(to), &state),
        None => ClipRecorder::new(from.., &state),
    };
    let mut recorder = recorder.unwrap();
    if case.every_lap {
        recorder = recorder.every_lap();
    }
    let mut events = case.events.iter().peekable();
    let whole = [(0, FRAMES, case.queued.clone())];
    let spans = if case.is_queued {
        &whole[..]
    } else {
        &case.spans
    };
    for (start, end, transport) in spans {
        let mut at = *start;
        while at < *end {
            let next = (at + 1 + random.below(200)).min(*end);
            recorder.follow(transport, Frame::new(at)..Frame::new(next));
            while let Some(event) = events.next_if(|event| event.frame < next) {
                let input = InputId(event.input);
                let frame = Frame::new(event.frame);
                match event.played {
                    Played::ReleaseAll => recorder.release_all(input, frame),
                    played => recorder.receive(input, frame, case.packet(played)),
                }
            }
            if random.below(3) != 0 {
                recorder.advance(Frame::new(next - random.below(next - at)));
                if is_checked {
                    assert_eq!(recorder.to_takes().1.check(), Ok(()));
                }
            }
            at = next;
        }
    }
    recorder.advance(Frame::new(FRAMES));
    recorder
}

fn assert_takes_are(actual: &[Take], expected: &[Take], what: &str) {
    let close = actual.len() == expected.len()
        && actual.iter().zip(expected).all(|(actual, expected)| {
            actual.len() == expected.len()
                && actual
                    .iter()
                    .zip(expected)
                    .all(|(a, e)| (a.0 - e.0).abs() < 1e-6 && a.1 == e.1)
        });
    if !close {
        for (at, (a, e)) in actual.iter().zip(expected).enumerate() {
            let same = |a: &(f64, Ump), e: &(f64, Ump)| (a.0 - e.0).abs() < 1e-6 && a.1 == e.1;
            let first = a.iter().zip(e).position(|(a, e)| !same(a, e));
            if first.is_some() || a.len() != e.len() {
                let first = first.unwrap_or(a.len().min(e.len()));
                let from = first.saturating_sub(4);
                panic!(
                    "{what} take {at} at {first}, lens {} {}\n  actual {:?}\nexpected {:?}",
                    a.len(),
                    e.len(),
                    &a[from..(first + 4).min(a.len())],
                    &e[from..(first + 4).min(e.len())]
                );
            }
        }
        panic!(
            "{what}: {} takes, {} expected",
            actual.len(),
            expected.len()
        );
    }
}

/// The notes of a clip, each with its key and the beats it begins and ends on. Fails where a key
/// begins while it sounds, or does not end.
fn notes(take: &Take, what: &str) -> Vec<(Key, f64, f64)> {
    let mut sounding = BTreeMap::new();
    let mut notes = Vec::new();
    for &(beat, packet) in take {
        let Some(key) = key_of(packet) else {
            continue;
        };
        if (packet.words()[0] >> 20) & 0xF == 9 {
            if sounding.insert(key, beat).is_some() {
                let of_key: Vec<_> = take
                    .iter()
                    .filter(|p| key_of(p.1) == Some(key) && (p.0 - beat).abs() < 0.3)
                    .collect();
                panic!("{what}: {key:?} struck at {beat} while it sounds: {of_key:?}");
            }
        } else {
            let from = sounding.remove(&key);
            let from = from.unwrap_or_else(|| panic!("{what}: {take:?}"));
            notes.push((key, from, beat));
        }
    }
    assert!(sounding.is_empty(), "{what}: {take:?}");
    notes.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    notes
}

/// The notes of the takes over one another: a note ends where the next of its key begins.
fn overdubbed(takes: &[Take]) -> Vec<(Key, f64, f64)> {
    let mut all: Vec<_> = takes
        .iter()
        .flat_map(|take| notes(take, "a take"))
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut over: Vec<(Key, f64, f64)> = Vec::new();
    for note in all {
        if let Some(before) = over.last_mut()
            && before.0 == note.0
            && before.2 > note.1
        {
            if before.1 == note.1 {
                over.pop();
            } else {
                before.2 = note.1;
            }
        }
        over.push(note);
    }
    over
}

#[test]
fn takes_are_those_of_the_model() {
    let mut random = Random(0xC11F);
    let mut laps = 0;
    for round in 0..1600 {
        let case = case(&mut random);
        // A clip after every step takes long, so one case in sixteen has them.
        let recorder = recorded(&case, &mut random, round % 32 == 0);
        let what = format!(
            "round {round}: {}..{:?}, every lap {}, loop {:?}, halt {}",
            case.from, case.to, case.every_lap, case.loop_end, case.halt
        );
        let take_of = |clip: &tutti_midi_effects::ClipTimeline| {
            clip.packets()
                .iter()
                .map(|&(beat, packet)| (beat.get(), packet))
                .collect::<Take>()
        };
        let (takes, config) = recorder.to_takes();
        let takes: Vec<Take> = takes.iter().map(take_of).collect();
        let expected = model(&case);
        assert_takes_are(&takes, &expected, &what);
        laps += takes.len();
        let (clip, clip_config) = recorder.to_clip();
        let clip = take_of(&clip);
        assert_eq!(clip_config, config, "{what}");
        assert_eq!(notes(&clip, &what), overdubbed(&takes), "{what}");
        for &(beat, _) in &clip {
            let start = config.start.get();
            let end = start + config.length.map_or(0.0, |length| length.get());
            assert!(beat >= start - 1e-9 && beat <= end + 1e-9, "{what}: {beat}");
        }
    }
    assert!(laps > 1600, "{laps} laps");
}

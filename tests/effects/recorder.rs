//! [`ClipRecorder`] at its edges. The sample rate is 1000 Hz, so a frame is a millisecond, and at
//! 120 BPM a beat is 500 frames.

use tutti_midi_effects::tutti_timeline::{
    Command, LoopRegion, Machine, Playback, StopMode, Transport,
};
use tutti_midi_effects::tutti_ump::Ump;
use tutti_midi_effects::{ClipRecorder, InputId, InputState};
use tutti_music::MeterMap;
use tutti_tempo::TempoMap;
use tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};

use crate::common::{control, off, on};

const KEYBOARD: InputId = InputId(0);
const PADS: InputId = InputId(1);

pub(crate) fn transport() -> Transport {
    let tempo = TempoMap::constant(Bpm::new(120.0).unwrap());
    let rate = SampleRate::new(1000.0).unwrap();
    Transport::new(tempo, MeterMap::default(), rate, Samples::new(64))
}

pub(crate) fn playing(since: u64, from: f64) -> Transport {
    transport()
        .with_playback(Playback::Playing {
            since: Frame::new(since),
            from: Beat::new(from),
        })
        .unwrap()
}

fn looping(end: f64) -> Transport {
    let region = LoopRegion::new(Beat::ZERO, Beat::new(end)).unwrap();
    playing(0, 0.0).with_loop(Some(region)).unwrap()
}

fn beat(beat: f64) -> Beat {
    Beat::new(beat)
}

fn frame(frame: u64) -> Frame {
    Frame::new(frame)
}

fn pedal(value: u8) -> Ump {
    control(64, value)
}

/// The Note Off the recorder ends a note with: released at the velocity in the middle.
pub(crate) fn ended(number: u8) -> Ump {
    Ump::masked([0x2080_0040 | u32::from(number) << 8, 0, 0, 0])
}

fn recorder(from: f64, to: f64, before: &InputState) -> ClipRecorder {
    ClipRecorder::new(beat(from)..beat(to), before).unwrap()
}

/// Gives the recorder the events, follows `transport` to `end` and takes all of it.
fn record(recorder: &mut ClipRecorder, transport: &Transport, events: &[(u64, Ump)], end: u64) {
    recorder.follow(transport, frame(0)..frame(end));
    for &(at, packet) in events {
        recorder.receive(KEYBOARD, frame(at), packet);
    }
    recorder.advance(frame(end));
}

fn clip(recorder: &ClipRecorder) -> Vec<(f64, Ump)> {
    let (clip, _) = recorder.to_clip();
    clip.packets()
        .iter()
        .map(|&(beat, packet)| (beat.get(), packet))
        .collect()
}

fn takes(recorder: &ClipRecorder) -> Vec<Vec<(f64, Ump)>> {
    let (takes, _) = recorder.to_takes();
    takes
        .iter()
        .map(|take| {
            take.packets()
                .iter()
                .map(|&(beat, packet)| (beat.get(), packet))
                .collect()
        })
        .collect()
}

#[test]
fn a_note_is_on_the_beat_of_its_frame_under_a_changing_tempo() {
    let tempo = TempoMap::new([
        tutti_tempo::TempoPoint::step(Beat::ZERO, Bpm::new(120.0).unwrap()),
        tutti_tempo::TempoPoint::step(beat(2.0), Bpm::new(60.0).unwrap()),
    ])
    .unwrap();
    let rate = SampleRate::new(1000.0).unwrap();
    let transport = Transport::new(tempo, MeterMap::default(), rate, Samples::new(64))
        .with_playback(Playback::Playing {
            since: frame(0),
            from: Beat::ZERO,
        })
        .unwrap();
    let mut recorder = recorder(0.0, 8.0, &InputState::new());
    record(
        &mut recorder,
        &transport,
        &[(500, on(60)), (2000, off(60))],
        3000,
    );
    assert_eq!(clip(&recorder), [(1.0, on(60)), (3.0, off(60))]);
}

#[test]
fn what_is_down_where_it_begins_is_on_the_first_beat() {
    let mut before = InputState::new();
    before.receive(KEYBOARD, control(7, 90));
    before.receive(KEYBOARD, pedal(127));
    before.receive(KEYBOARD, on(60));
    // Struck and let go before it begins.
    before.receive(KEYBOARD, on(62));
    before.receive(KEYBOARD, off(62));
    let mut recorder = recorder(1.0, 4.0, &before);
    record(&mut recorder, &playing(0, 0.0), &[(1000, off(60))], 1200);
    assert_eq!(
        clip(&recorder),
        [
            (1.0, control(7, 90)),
            (1.0, pedal(127)),
            (1.0, on(60)),
            (2.0, off(60)),
            (2.4, pedal(0)),
        ]
    );
}

#[test]
fn what_is_played_between_arming_and_the_first_beat_counts_as_set_before() {
    let mut recorder = recorder(2.0, 4.0, &InputState::new());
    let events = [
        (100, pedal(127)),
        (200, on(60)),
        (300, off(60)),
        (400, on(62)),
    ];
    record(&mut recorder, &playing(0, 0.0), &events, 3000);
    assert!(recorder.is_finished());
    assert_eq!(
        clip(&recorder),
        [
            (2.0, pedal(127)),
            (2.0, on(62)),
            (4.0, ended(62)),
            (4.0, pedal(0)),
        ]
    );
}

#[test]
fn a_key_and_a_pedal_down_at_the_end_are_ended_there() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    let events = [(100, control(1, 9)), (100, pedal(127)), (900, on(60))];
    record(&mut recorder, &playing(0, 0.0), &events, 2000);
    assert!(recorder.is_finished());
    assert_eq!(
        clip(&recorder),
        [
            (0.2, control(1, 9)),
            (0.2, pedal(127)),
            (1.8, on(60)),
            (2.0, ended(60)),
            (2.0, pedal(0)),
        ]
    );
    let (_, config) = recorder.to_clip();
    assert_eq!(config.start, beat(0.0));
    assert_eq!(config.content_start, beat(0.0));
    assert_eq!(config.length, Some(tutti_units::BeatDuration::new(2.0)));
}

#[test]
fn a_message_on_the_last_frame_of_the_range_is_outside() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    record(
        &mut recorder,
        &playing(0, 0.0),
        &[(999, on(60)), (1000, on(62))],
        2000,
    );
    assert_eq!(clip(&recorder), [(1.998, on(60)), (2.0, ended(60))]);
}

#[test]
fn stopping_and_seeking_end_it_where_the_song_was() {
    let stop = Command::Stop {
        at: frame(700).into(),
        mode: StopMode::Pause,
    };
    let seek = Command::Seek {
        to: Beat::ZERO,
        at: frame(700).into(),
    };
    for command in [stop, seek] {
        let mut machine = Machine::new(playing(0, 0.0));
        machine.command(command.clone(), frame(0)).unwrap();
        let mut recorder = recorder(0.0, 8.0, &InputState::new());
        recorder.receive(KEYBOARD, frame(100), on(60));
        recorder.receive(KEYBOARD, frame(800), on(62));
        recorder.follow(&playing(0, 0.0), frame(0)..frame(700));
        for (span, after) in machine.transport().spans(frame(700)..frame(1000)) {
            recorder.follow(after, span);
        }
        recorder.advance(frame(1000));
        assert!(recorder.is_finished(), "{command:?}");
        assert_eq!(clip(&recorder), [(0.2, on(60)), (1.4, ended(60))]);
    }
}

#[test]
fn without_every_lap_it_ends_where_the_loop_does() {
    let mut recorder = recorder(0.0, 8.0, &InputState::new());
    let events = [(100, on(60)), (1500, on(62))];
    record(&mut recorder, &looping(2.0), &events, 3000);
    assert!(recorder.is_finished());
    assert_eq!(clip(&recorder), [(0.2, on(60)), (2.0, ended(60))]);
}

#[test]
fn a_key_struck_just_before_a_wrap_begins_the_next_lap() {
    let early = (ClipRecorder::EARLY_DOWNBEAT.get() * 1000.0) as u64;
    // Struck 49 frames before the wrap at 1000, and 50 before it.
    for (before, moves) in [(early - 1, true), (early, false)] {
        let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
        let struck = 1000 - before;
        let events = [(struck, on(60)), (1200, off(60))];
        record(&mut recorder, &looping(2.0), &events, 1500);
        let at = struck as f64 / 500.0;
        let second = vec![(0.0, on(60)), (0.4, off(60))];
        let first = if moves {
            vec![]
        } else {
            vec![(at, on(60)), (2.0, ended(60))]
        };
        assert_eq!(takes(&recorder), [first, second], "{before} frames before");
        // What was given as it was played is not taken back, and it is ended there.
        let given: Vec<_> = std::iter::from_fn(|| recorder.try_next()).collect();
        let expected = [
            (beat(at), on(60)),
            (beat(2.0), ended(60)),
            (beat(0.0), on(60)),
            (beat(0.4), off(60)),
        ];
        assert_eq!(given, expected, "{before} frames before");
    }
}

/// Every key `packets` strikes is let go again in them, once, and no other is.
fn assert_every_note_ends(packets: &[(Beat, Ump)], round: u64) {
    let mut down = [false; 128];
    for &(at, packet) in packets {
        let word = packet.words()[0];
        let number = (word >> 8 & 0x7F) as usize;
        match word >> 20 & 0xF {
            0x9 => {
                assert!(
                    !down[number],
                    "round {round}: {number} struck while down at {at:?}"
                );
                down[number] = true;
            }
            0x8 => {
                assert!(
                    down[number],
                    "round {round}: {number} let go while up at {at:?}"
                );
                down[number] = false;
            }
            _ => {}
        }
    }
    assert_eq!(down, [false; 128], "round {round}: {packets:?}");
}

#[test]
fn what_try_next_gives_ends_every_note_however_late_it_is_read() {
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut below = |limit: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % limit
    };
    for round in 0..300 {
        let mut frames: Vec<u64> = (0..40)
            .map(|_| match below(3) {
                // Around a wrap, one each 1000 frames.
                0 => (below(8) + 1) * 1000 - 60 + below(70),
                _ => below(8000),
            })
            .collect();
        frames.sort_unstable();
        let events: Vec<(u64, InputId, Ump)> = frames
            .into_iter()
            .map(|at| {
                let input = if below(4) == 0 { PADS } else { KEYBOARD };
                let number = 60 + below(3) as u8;
                let packet = if below(2) == 0 {
                    on(number)
                } else {
                    off(number)
                };
                (at, input, packet)
            })
            .collect();
        // Read after every step of at most `step` frames, or all at the end.
        let given = |step: Option<u64>, below: &mut dyn FnMut(u64) -> u64| {
            let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
            for &(at, input, packet) in &events {
                recorder.receive(input, frame(at), packet);
            }
            recorder.follow(&looping(2.0), frame(0)..frame(8000));
            recorder.follow(&transport(), frame(8000)..frame(8100));
            let mut given = Vec::new();
            let mut to = 0;
            while to < 8100 {
                to += step.map_or(8100, |step| below(step) + 1);
                recorder.advance(frame(to));
                if step.is_some() {
                    given.extend(std::iter::from_fn(|| recorder.try_next()));
                }
            }
            given.extend(std::iter::from_fn(|| recorder.try_next()));
            assert!(recorder.is_finished());
            given
        };
        let at_the_end = given(None, &mut below);
        let as_it_went = given(Some(60), &mut below);
        assert_eq!(as_it_went, at_the_end, "round {round}");
        assert_every_note_ends(&at_the_end, round);
    }
}

fn given(recorder: &mut ClipRecorder) -> Vec<(Beat, Ump)> {
    std::iter::from_fn(|| recorder.try_next()).collect()
}

#[test]
fn finishing_gives_the_clip_of_that_place_and_ends_the_stream() {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut below = |limit: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % limit
    };
    for round in 0..600 {
        let mut frames: Vec<u64> = (0..24)
            .map(|_| match below(3) {
                0 => (below(5) + 1) * 1000 - 60 + below(70),
                _ => below(5000),
            })
            .collect();
        frames.sort_unstable();
        let events: Vec<(u64, InputId, Ump)> = frames
            .into_iter()
            .map(|at| {
                let input = if below(4) == 0 { PADS } else { KEYBOARD };
                let number = 60 + below(3) as u8;
                let packet = match below(5) {
                    0 => pedal(127),
                    1 => pedal(0),
                    2 => off(number),
                    _ => on(number),
                };
                (at, input, packet)
            })
            .collect();
        // Where it is finished: near a wrap or anywhere.
        let to = match below(3) {
            0 => (below(5) + 1) * 1000 - 2 + below(5),
            _ => below(5000),
        };
        let every_lap = below(4) != 0;
        let from = if below(3) == 0 { 1.0 } else { 0.0 };
        let mut recorder = recorder(from, 2.0, &InputState::new());
        if every_lap {
            recorder = recorder.every_lap();
        }
        for &(at, input, packet) in &events {
            recorder.receive(input, frame(at), packet);
        }
        recorder.follow(&looping(2.0), frame(0)..frame(5100));
        let mut stream = Vec::new();
        let mut reached = 0;
        while reached < to {
            reached = (reached + 1 + below(700)).min(to);
            recorder.advance(frame(reached));
            if below(2) == 0 {
                stream.extend(given(&mut recorder));
            }
        }
        let case = format!("round {round}, at {to}");
        let (clip_there, takes_there) = (recorder.to_clip(), recorder.to_takes());
        recorder.finish();
        assert!(recorder.is_finished(), "{case}");
        assert_eq!(
            recorder.to_clip().0.packets(),
            clip_there.0.packets(),
            "{case}"
        );
        assert_eq!(recorder.to_clip().1, clip_there.1, "{case}");
        assert_eq!(takes(&recorder).len(), takes_there.0.len(), "{case}");
        for (after, before) in recorder.to_takes().0.iter().zip(&takes_there.0) {
            assert_eq!(after.packets(), before.packets(), "{case}");
        }
        stream.extend(given(&mut recorder));
        assert_every_note_ends(&stream, round);
        let pedal_left = stream
            .iter()
            .rfind(|(_, packet)| packet.words()[0] >> 8 & 0xF0FF == 0xB040)
            .map_or(0, |(_, packet)| packet.words()[0] & 0x7F);
        assert_eq!(pedal_left, 0, "{case}: {stream:?}");

        // A second time, and whatever comes later, changes nothing.
        recorder.finish();
        recorder.receive(KEYBOARD, frame(to), on(72));
        recorder.advance(frame(5100));
        assert_eq!(given(&mut recorder), [], "{case}");
        assert_eq!(
            recorder.to_clip().0.packets(),
            clip_there.0.packets(),
            "{case}"
        );
    }
}

#[test]
fn finishing_before_the_range_records_nothing() {
    let mut recorder = recorder(1.0, 2.0, &InputState::new());
    recorder.receive(KEYBOARD, frame(100), on(60));
    recorder.follow(&looping(4.0), frame(0)..frame(2000));
    recorder.advance(frame(200));
    recorder.finish();
    recorder.advance(frame(2000));
    assert!(recorder.is_finished());
    assert_eq!((clip(&recorder), recorder.try_next()), (vec![], None));
}

#[test]
fn finishing_on_a_wrap_ends_the_lap_on_the_loops_end() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    // The key would be the next lap's early downbeat.
    recorder.receive(KEYBOARD, frame(990), on(60));
    recorder.follow(&looping(2.0), frame(0)..frame(1500));
    recorder.advance(frame(1000));
    recorder.finish();
    assert_eq!(takes(&recorder), [vec![(1.98, on(60)), (2.0, ended(60))]]);
    assert_eq!(
        given(&mut recorder),
        [(beat(1.98), on(60)), (beat(2.0), ended(60))]
    );
}

#[test]
fn a_key_let_go_before_the_wrap_stays_where_it_was() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    let events = [(990, on(60)), (995, off(60))];
    record(&mut recorder, &looping(2.0), &events, 1500);
    assert_eq!(
        takes(&recorder),
        [vec![(1.98, on(60)), (1.99, off(60))], vec![]]
    );
}

#[test]
fn a_key_struck_just_before_the_end_of_the_recording_stays() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    recorder.receive(KEYBOARD, frame(990), on(60));
    recorder.follow(&looping(2.0), frame(0)..frame(995));
    recorder.follow(&transport(), frame(995)..frame(1100));
    recorder.advance(frame(1100));
    assert_eq!(takes(&recorder), [vec![(1.98, on(60)), (1.99, ended(60))]]);
}

#[test]
fn a_key_held_over_a_wrap_is_in_both_laps_with_its_pedal() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    let events = [(100, pedal(127)), (200, on(60)), (1200, off(60))];
    record(&mut recorder, &looping(2.0), &events, 1500);
    assert_eq!(
        takes(&recorder),
        [
            vec![
                (0.2, pedal(127)),
                (0.4, on(60)),
                (2.0, ended(60)),
                (2.0, pedal(0)),
            ],
            vec![
                (0.0, pedal(127)),
                (0.0, on(60)),
                (0.4, off(60)),
                (1.0, pedal(0)),
            ],
        ]
    );
    let given: Vec<_> = std::iter::from_fn(|| recorder.try_next()).collect();
    assert_eq!(given.len(), 7);
    assert_eq!(given[4], (beat(0.0), pedal(127)));
}

#[test]
fn laps_over_one_another_end_a_note_where_the_next_begins() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    // Lap one holds the key from 0.6 to 1.6; lap two from 1.0 to 1.8.
    let events = [
        (300, on(60)),
        (800, off(60)),
        (1500, on(60)),
        (1900, off(60)),
    ];
    record(&mut recorder, &looping(2.0), &events, 2000);
    assert_eq!(
        clip(&recorder),
        [(0.6, on(60)), (1.0, off(60)), (1.0, on(60)), (1.8, off(60))]
    );
}

#[test]
fn two_laps_that_strike_a_key_on_one_beat_give_one_note() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    let events = [
        (300, on(60)),
        (800, off(60)),
        (1300, on(60)),
        (1400, off(60)),
    ];
    record(&mut recorder, &looping(2.0), &events, 2000);
    assert_eq!(clip(&recorder), [(0.6, on(60)), (0.8, off(60))]);
}

#[test]
fn an_input_let_go_ends_its_notes_and_lifts_its_pedals_alone() {
    let mut recorder = recorder(0.0, 4.0, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.receive(KEYBOARD, frame(100), on(60));
    recorder.receive(KEYBOARD, frame(100), pedal(127));
    recorder.receive(PADS, frame(100), on(62));
    // Both hold 64: one of them letting go is not the end of it.
    recorder.receive(KEYBOARD, frame(100), on(64));
    recorder.receive(PADS, frame(100), on(64));
    recorder.release_all(KEYBOARD, frame(300));
    recorder.receive(PADS, frame(400), off(62));
    recorder.receive(PADS, frame(500), off(64));
    recorder.advance(frame(600));
    let given: Vec<_> = std::iter::from_fn(|| recorder.try_next())
        .map(|(beat, packet)| (beat.get(), packet))
        .collect();
    let restruck = [(0.2, ended(64)), (0.2, on(64))];
    assert_eq!(
        given[..3],
        [(0.2, on(60)), (0.2, pedal(127)), (0.2, on(62))]
    );
    assert_eq!(given[3..6], [(0.2, on(64)), restruck[0], restruck[1]]);
    assert_eq!(
        given[6..],
        [
            (0.6, ended(60)),
            (0.6, pedal(0)),
            (0.8, off(62)),
            (1.0, off(64))
        ]
    );
}

#[test]
fn a_message_takes_effect_in_the_order_of_its_frame() {
    let mut recorder = recorder(0.0, 4.0, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.receive(KEYBOARD, frame(300), off(60));
    recorder.receive(PADS, frame(100), on(60));
    recorder.receive(KEYBOARD, frame(100), on(60));
    recorder.advance(frame(300));
    // The off has its frame yet to be passed.
    let (first, _) = recorder.to_clip();
    assert_eq!(first.packets().len(), 4);
    assert_eq!(first.packets()[3], (beat(0.6), ended(60)));
    recorder.receive(PADS, frame(350), off(60));
    recorder.advance(frame(400));
    assert_eq!(recorder.try_next(), Some((beat(0.2), on(60))));
    assert_eq!(clip(&recorder).last(), Some(&(0.7, off(60))));
}

/// A packet of System Exclusive of 7-bit bytes: 0 whole, 1 start, 2 continue, 3 end.
fn sysex(status: u32, bytes: [u8; 6]) -> Ump {
    let [a, b, c, d, e, f] = bytes.map(u32::from);
    let first = 0x3000_0000 | status << 20 | 6 << 16 | a << 8 | b;
    Ump::masked([first, c << 24 | d << 16 | e << 8 | f, 0, 0])
}

#[test]
fn system_exclusive_is_whole_where_it_ends() {
    let parts = [sysex(1, [0x43; 6]), sysex(2, [2; 6]), sysex(3, [3; 6])];
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    let events = [(990, parts[0]), (995, parts[1]), (1100, parts[2])];
    record(&mut recorder, &looping(2.0), &events, 1500);
    let second: Vec<_> = parts.iter().map(|&part| (0.2, part)).collect();
    assert_eq!(takes(&recorder), [vec![], second]);
    assert_eq!(recorder.losses().lost, 0);
}

#[test]
fn system_exclusive_that_never_ends_is_lost() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    let events = [
        (100, sysex(1, [0x43; 6])),
        // Another begins before the first ended, and never ends either.
        (200, sysex(1, [0x41; 6])),
        (300, sysex(2, [2; 6])),
    ];
    record(&mut recorder, &playing(0, 0.0), &events, 1500);
    assert_eq!(clip(&recorder), []);
    assert_eq!(recorder.losses().lost, 2);
}

#[test]
fn system_messages_and_midi_ci_are_not_recorded() {
    let clock = Ump::masked([0x10F8_0000, 0, 0, 0]);
    let sensing = Ump::masked([0x10FE_0000, 0, 0, 0]);
    let utility = Ump::masked([0x0020_0000, 0, 0, 0]);
    let discovery = sysex(0, [0x7E, 0x7F, 0x0D, 0x70, 0x02, 0]);
    let other = sysex(0, [0x7E, 0x7F, 0x06, 0x01, 0, 0]);
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    let events = [clock, sensing, utility, discovery, other].map(|packet| (100, packet));
    record(&mut recorder, &playing(0, 0.0), &events, 1500);
    assert_eq!(clip(&recorder), [(0.2, other)]);
}

#[test]
fn a_reset_ends_the_notes() {
    let system_reset = Ump::masked([0x10FF_0000, 0, 0, 0]);
    let general_midi_on = Ump::masked([0x3004_7E7F, 0x0901_0000, 0, 0]);
    for reset in [system_reset, general_midi_on] {
        let mut recorder = recorder(0.0, 2.0, &InputState::new());
        record(
            &mut recorder,
            &playing(0, 0.0),
            &[(100, on(60)), (300, reset)],
            500,
        );
        assert_eq!(clip(&recorder)[..2], [(0.2, on(60)), (0.6, ended(60))]);
    }
}

#[test]
fn all_notes_off_ends_the_notes_and_is_recorded() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    let events = [(100, on(60)), (300, control(123, 0))];
    record(&mut recorder, &playing(0, 0.0), &events, 500);
    assert_eq!(
        clip(&recorder),
        [(0.2, on(60)), (0.6, ended(60)), (0.6, control(123, 0))]
    );
}

#[test]
fn a_full_recording_still_ends_its_notes() {
    let mut recorder = recorder(0.0, 1e9, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.receive(KEYBOARD, frame(1), on(60));
    for _ in 0..ClipRecorder::CAPACITY {
        recorder.receive(KEYBOARD, frame(2), control(1, 1));
        recorder.advance(frame(3));
    }
    recorder.receive(KEYBOARD, frame(4), on(62));
    recorder.receive(KEYBOARD, frame(5), off(60));
    recorder.advance(frame(6));
    assert_eq!(recorder.losses().lost, 2);
    let (clip, _) = recorder.to_clip();
    assert_eq!(clip.packets().len(), ClipRecorder::CAPACITY + 1);
    assert_eq!(clip.packets().last(), Some(&(beat(0.01), off(60))));
}

#[test]
fn a_stop_between_two_laps_ends_it() {
    let region = LoopRegion::new(Beat::ZERO, beat(4.0)).unwrap();
    let transport = playing(0, 0.0).with_loop(Some(region)).unwrap();
    for command in [
        Command::Stop {
            at: frame(1200).into(),
            mode: StopMode::Pause,
        },
        Command::Seek {
            to: Beat::ZERO,
            at: frame(1200).into(),
        },
    ] {
        let mut machine = Machine::new(transport.clone());
        machine.command(command.clone(), frame(0)).unwrap();
        let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
        recorder.receive(KEYBOARD, frame(100), on(60));
        recorder.receive(KEYBOARD, frame(200), off(60));
        for (span, after) in machine.transport().spans(frame(0)..frame(2000)) {
            recorder.follow(after, span);
        }
        recorder.advance(frame(2000));
        assert!(recorder.is_finished(), "{command:?}");
        assert_eq!(takes(&recorder).len(), 1, "{command:?}");
    }
}

#[test]
fn a_range_with_no_start_begins_where_the_song_plays() {
    let mut recorder = ClipRecorder::new(.., &InputState::new()).unwrap();
    recorder.receive(KEYBOARD, frame(50), on(62));
    recorder.follow(&transport(), frame(0)..frame(100));
    recorder.follow(&playing(100, 3.0), frame(100)..frame(600));
    recorder.receive(KEYBOARD, frame(600), off(62));
    recorder.follow(&playing(100, 3.0), frame(600)..frame(700));
    recorder.advance(frame(700));
    assert_eq!(clip(&recorder), [(3.0, on(62)), (4.0, off(62))]);
    let (_, config) = recorder.to_clip();
    assert_eq!(config.start, beat(3.0));
}

/// A MIDI 2.0 per-note pitch bend of middle C.
fn note_bend(value: u32) -> Ump {
    Ump::masked([0x4060_3C00, value, 0, 0])
}

#[test]
fn what_was_set_for_a_note_goes_with_it_into_the_next_lap() {
    let on = Ump::masked([0x4090_3C00, 0xABCD_0000, 0, 0]);
    let off = Ump::masked([0x4080_3C00, 0x1234_0000, 0, 0]);
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    // Struck 10 frames before the wrap, and bent before it.
    let events = [(990, on), (995, note_bend(0x9000_0000)), (1200, off)];
    record(&mut recorder, &looping(2.0), &events, 1500);
    let second = vec![(0.0, on), (0.0, note_bend(0x9000_0000)), (0.4, off)];
    assert_eq!(takes(&recorder), [vec![], second]);
}

#[test]
fn mpe_zones_and_what_their_channels_hold_are_said_ahead() {
    // The MPE Configuration Message: 15 member channels in the lower zone.
    let zone = [control(101, 0), control(100, 6), control(6, 15)];
    let member_bend = Ump::masked([0x20E1_0050, 0, 0, 0]);
    let member_pressure = Ump::masked([0x20D1_4000, 0, 0, 0]);
    let mut before = InputState::new();
    for packet in zone.into_iter().chain([member_bend, member_pressure]) {
        before.receive(KEYBOARD, packet);
    }
    let mut recorder = recorder(0.0, 2.0, &before);
    record(&mut recorder, &playing(0, 0.0), &[], 100);
    let said: Vec<_> = clip(&recorder).into_iter().map(|(_, p)| p).collect();
    // The selection that the data entry goes to now comes last.
    let selection = [zone[0], zone[1]];
    let expected: Vec<_> = zone
        .into_iter()
        .chain([member_bend, member_pressure])
        .chain(selection)
        .collect();
    assert_eq!(said, expected);
}

#[test]
fn system_exclusive_of_two_inputs_is_kept_apart() {
    let parts = |byte| [sysex(1, [byte; 6]), sysex(3, [byte; 6])];
    let (keys, pads) = (parts(1), parts(2));
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.receive(KEYBOARD, frame(100), keys[0]);
    recorder.receive(PADS, frame(200), pads[0]);
    recorder.receive(KEYBOARD, frame(300), keys[1]);
    recorder.receive(PADS, frame(400), pads[1]);
    recorder.advance(frame(1000));
    let whole = [
        (0.6, keys[0]),
        (0.6, keys[1]),
        (0.8, pads[0]),
        (0.8, pads[1]),
    ];
    assert_eq!(clip(&recorder)[..4], whole);
}

#[test]
fn an_input_let_go_loses_its_unended_system_exclusive() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.receive(KEYBOARD, frame(100), sysex(1, [1; 6]));
    recorder.release_all(KEYBOARD, frame(200));
    recorder.receive(KEYBOARD, frame(300), sysex(3, [1; 6]));
    recorder.advance(frame(1000));
    assert_eq!(clip(&recorder), []);
    assert_eq!(recorder.losses().lost, 1);
}

#[test]
fn what_is_given_as_it_goes_is_what_the_clip_has() {
    let mut recorder = recorder(0.0, 4.0, &InputState::new());
    let events = [(100, on(60)), (200, pedal(127)), (300, off(60))];
    record(&mut recorder, &playing(0, 0.0), &events, 3000);
    let given: Vec<_> = std::iter::from_fn(|| recorder.try_next())
        .map(|(beat, packet)| (beat.get(), packet))
        .collect();
    assert_eq!(given, clip(&recorder));
    assert_eq!(recorder.try_next(), None);
}

#[test]
fn a_stop_on_the_wrap_ends_it_at_the_end_of_the_loop() {
    let mut machine = Machine::new(looping(2.0));
    let command = Command::Stop {
        at: frame(1000).into(),
        mode: StopMode::Pause,
    };
    machine.command(command, frame(0)).unwrap();
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    recorder.receive(KEYBOARD, frame(100), on(60));
    for (span, after) in machine.transport().spans(frame(0)..frame(1200)) {
        recorder.follow(after, span);
    }
    recorder.advance(frame(1200));
    assert!(recorder.is_finished());
    assert_eq!(takes(&recorder), [vec![(0.2, on(60)), (2.0, ended(60))]]);
}

#[test]
fn a_pedal_that_a_reset_lifted_is_not_lifted_again() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    let events = [(100, pedal(127)), (200, control(121, 0))];
    record(&mut recorder, &playing(0, 0.0), &events, 1500);
    assert_eq!(clip(&recorder), [(0.2, pedal(127)), (0.4, control(121, 0))]);
}

#[test]
fn the_clip_so_far_ends_the_notes_where_it_was_taken_to() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    recorder.follow(&looping(2.0), frame(0)..frame(1500));
    recorder.receive(KEYBOARD, frame(100), on(60));
    // Taken up to the frame on which the loop wraps.
    recorder.advance(frame(1000));
    assert_eq!(clip(&recorder), [(0.2, on(60)), (2.0, ended(60))]);
}

#[test]
fn every_lap_without_a_loop_ends_with_the_range() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    record(&mut recorder, &playing(0, 0.0), &[], 1500);
    assert!(recorder.is_finished());
}

#[test]
fn changes_that_still_wait_in_the_transport_are_on_their_frames() {
    let stop = |at| Command::Stop {
        at: frame(at).into(),
        mode: StopMode::Pause,
    };
    let play = |at| Command::Play {
        at: frame(at).into(),
    };
    let seek = |at, to| Command::Seek {
        to: beat(to),
        at: frame(at).into(),
    };
    let changes = [
        vec![seek(1200, 0.0)],
        vec![seek(1200, 3.0)],
        vec![stop(1200)],
        vec![stop(1200), play(1300)],
        vec![seek(300, 1.0)],
    ];
    for commands in changes {
        let mut machine = Machine::new(looping(4.0));
        for command in &commands {
            machine.command(command.clone(), frame(0)).unwrap();
        }
        let [cut, whole] = [true, false].map(|is_cut| {
            let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
            for at in [100, 400, 1250, 1500, 2100, 2300] {
                recorder.receive(KEYBOARD, frame(at), on(60));
                recorder.receive(KEYBOARD, frame(at + 20), off(60));
            }
            if is_cut {
                for (span, after) in machine.transport().spans(frame(0)..frame(5000)) {
                    recorder.follow(after, span);
                }
            } else {
                recorder.follow(machine.transport(), frame(0)..frame(5000));
            }
            recorder.advance(frame(5000));
            (recorder.is_finished(), takes(&recorder))
        });
        assert_eq!(whole, cut, "{commands:?}");
    }
}

#[test]
fn a_message_that_comes_after_its_frame_was_taken_counts_as_of_now() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    recorder.follow(&looping(2.0), frame(0)..frame(2000));
    recorder.advance(frame(1010));
    // Played before the wrap on frame 1000, and here after it was taken.
    recorder.receive(KEYBOARD, frame(995), on(60));
    recorder.receive(KEYBOARD, frame(1100), off(60));
    recorder.receive(KEYBOARD, frame(1250), on(62));
    recorder.receive(KEYBOARD, frame(1500), off(62));
    recorder.advance(frame(2000));
    let second = vec![
        (0.02, on(60)),
        (0.2, off(60)),
        (0.5, on(62)),
        (1.0, off(62)),
    ];
    assert_eq!(takes(&recorder), [Vec::new(), second]);
}

/// The wrap on frame 1000 is the last frame followed when a lap of the loop ends.
#[test]
fn an_advance_past_what_was_followed_waits_for_it() {
    let transport = looping(2.0);
    let mut recorder = recorder(0.0, 2.0, &InputState::new()).every_lap();
    recorder.receive(KEYBOARD, frame(970), on(60));
    recorder.receive(KEYBOARD, frame(1200), off(60));
    for block in 0..20 {
        let end = (block + 1) * 100;
        recorder.follow(&transport, frame(block * 100)..frame(end));
        recorder.advance(frame(end + 50));
    }
    // An early downbeat: it is the first note of the second lap.
    assert_eq!(
        takes(&recorder)[..2],
        [Vec::new(), vec![(0.0, on(60)), (0.4, off(60))]]
    );
}

/// A stop or a seek on the very frame the loop wraps, where the range does not end with the loop:
/// the lap has reached the loop's end.
#[test]
fn a_stop_or_a_seek_on_a_wrap_ends_the_lap_at_the_end_of_the_loop() {
    let stop = Command::Stop {
        at: frame(1000).into(),
        mode: StopMode::Pause,
    };
    let seek = Command::Seek {
        to: beat(1.0),
        at: frame(1000).into(),
    };
    for command in [stop, seek] {
        for range in [(None, None), (Some(0.0), None), (Some(0.0), Some(8.0))] {
            let mut machine = Machine::new(looping(2.0));
            machine.command(command.clone(), frame(0)).unwrap();
            let state = InputState::new();
            let mut recorder = match range {
                (None, _) => ClipRecorder::new(.., &state),
                (Some(from), None) => ClipRecorder::new(beat(from).., &state),
                (Some(from), Some(to)) => ClipRecorder::new(beat(from)..beat(to), &state),
            }
            .unwrap();
            recorder.receive(KEYBOARD, frame(100), on(60));
            recorder.receive(KEYBOARD, frame(150), pedal(127));
            recorder.follow(machine.transport(), frame(0)..frame(1200));
            recorder.advance(frame(1200));
            assert!(recorder.is_finished());
            let lap = vec![
                (0.2, on(60)),
                (0.3, pedal(127)),
                (2.0, ended(60)),
                (2.0, pedal(0)),
            ];
            assert_eq!(takes(&recorder), [lap], "{command:?} {range:?}");
        }
    }
}

/// The start and the length of the config, which [`MidiClipConfig::check`] takes.
fn config(recorder: &ClipRecorder) -> (f64, Option<f64>) {
    let (_, config) = recorder.to_clip();
    assert_eq!(recorder.to_takes().1, config);
    assert_eq!(config.check(), Ok(()));
    assert_eq!(config.content_start, config.start);
    (config.start.get(), config.length.map(|length| length.get()))
}

#[test]
fn the_config_of_nothing_is_one_that_plays() {
    let state = InputState::new();
    let both = recorder(4.0, 8.0, &state);
    assert_eq!(config(&both), (4.0, Some(4.0)));
    let from = ClipRecorder::new(beat(4.0).., &state).unwrap();
    assert_eq!(config(&from), (4.0, None));
    let to = ClipRecorder::new(..beat(4.0), &state).unwrap();
    assert_eq!(config(&to), (0.0, None));
    let open = ClipRecorder::new(.., &state).unwrap();
    assert_eq!(config(&open), (0.0, None));

    // Stopped in the count-in.
    let mut recorder = recorder(4.0, 8.0, &state);
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.follow(&transport(), frame(1000)..frame(1500));
    recorder.advance(frame(1500));
    assert_eq!(config(&recorder), (4.0, Some(4.0)));
}

#[test]
fn the_config_of_something_is_what_was_recorded_so_far() {
    let mut recorder = recorder(0.0, 8.0, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.receive(KEYBOARD, frame(0), on(60));
    // Nothing has any length yet.
    recorder.advance(frame(1));
    assert_eq!(config(&recorder).0, 0.0);
    recorder.advance(frame(750));
    assert_eq!(config(&recorder), (0.0, Some(1.5)));
    // Stopped in the middle.
    recorder.follow(&transport(), frame(1000)..frame(1200));
    recorder.advance(frame(1200));
    assert!(recorder.is_finished());
    assert_eq!(config(&recorder), (0.0, Some(2.0)));
}

#[test]
fn a_reset_lifts_the_pedals_in_the_take() {
    let system_reset = Ump::masked([0x10FF_0000, 0, 0, 0]);
    let general_midi_on = Ump::masked([0x3004_7E7F, 0x0901_0000, 0, 0]);
    for reset in [system_reset, general_midi_on] {
        let mut recorder = recorder(0.0, 2.0, &InputState::new());
        record(
            &mut recorder,
            &playing(0, 0.0),
            &[(100, pedal(127)), (300, reset)],
            1500,
        );
        let clip = clip(&recorder);
        assert_eq!(clip[..2], [(0.2, pedal(127)), (0.6, pedal(0))]);
        let lifts = clip.iter().filter(|item| item.1 == pedal(0));
        assert_eq!(lifts.count(), 1, "{clip:?}");
    }
}

#[test]
fn a_pedal_is_lifted_by_the_last_input_that_holds_it() {
    let mut recorder = recorder(0.0, 4.0, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1500));
    recorder.receive(KEYBOARD, frame(100), pedal(127));
    recorder.receive(PADS, frame(200), pedal(127));
    recorder.release_all(PADS, frame(300));
    recorder.advance(frame(500));
    let held = [(0.2, pedal(127)), (0.4, pedal(127))];
    // Ended here, it is lifted once.
    assert_eq!(clip(&recorder)[..2], held);
    assert_eq!(clip(&recorder).len(), 3, "{:?}", clip(&recorder));
    recorder.release_all(KEYBOARD, frame(600));
    recorder.advance(frame(1500));
    assert_eq!(clip(&recorder), [held[0], held[1], (1.2, pedal(0))]);
}

#[test]
fn a_pedal_that_another_input_holds_is_still_down_where_a_lap_begins() {
    let mut state = InputState::new();
    state.receive(KEYBOARD, pedal(127));
    state.receive(PADS, pedal(127));
    state.release_all(PADS);
    let mut recorder = recorder(0.0, 2.0, &state);
    record(&mut recorder, &playing(0, 0.0), &[], 1500);
    assert_eq!(clip(&recorder), [(0.0, pedal(127)), (2.0, pedal(0))]);
}

#[test]
fn system_exclusive_that_never_ends_has_a_bound_over_all_inputs() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    // Each input begins a message and never ends it.
    for input in 0..40_000 {
        recorder.receive(InputId(input), frame(100), sysex(1, [0x43; 6]));
    }
    recorder.advance(frame(200));
    let lost = recorder.losses().lost;
    assert_eq!(lost, 40_000 - 4 * 8192);
}

#[test]
fn an_advance_before_the_song_is_followed_takes_nothing() {
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    recorder.receive(KEYBOARD, frame(100), on(60));
    recorder.advance(frame(500));
    recorder.follow(&playing(0, 0.0), frame(0)..frame(1000));
    recorder.advance(frame(500));
    assert_eq!(clip(&recorder)[0], (0.2, on(60)));
}

/// A loop that is taken away on the very frame it wraps has wrapped: the song plays on, and so
/// does the recording.
#[test]
fn a_loop_taken_away_on_a_wrap_has_wrapped() {
    for range_end in [None, Some(4.0)] {
        for at in [1999, 2000, 2001] {
            let mut machine = Machine::new(looping(4.0));
            let command = Command::Loop {
                region: None,
                at: frame(at).into(),
            };
            machine.command(command, frame(0)).unwrap();
            let state = InputState::new();
            let mut recorder = match range_end {
                None => ClipRecorder::new(beat(1.0).., &state),
                Some(end) => ClipRecorder::new(beat(1.0)..beat(end), &state),
            }
            .unwrap()
            .every_lap();
            for (number, down) in [(60, 600), (62, 2600)] {
                recorder.receive(KEYBOARD, frame(down), on(number));
                recorder.receive(KEYBOARD, frame(down + 100), off(number));
            }
            recorder.follow(machine.transport(), frame(0)..frame(3000));
            recorder.advance(frame(3000));
            // Taken away before the wrap, the song goes on past the loop's end.
            let has_wrapped = at >= 2000;
            let laps = if has_wrapped { 2 } else { 1 };
            assert_eq!(takes(&recorder).len(), laps, "{at} {range_end:?}");
            let is_finished = !has_wrapped && range_end.is_some();
            assert_eq!(recorder.is_finished(), is_finished, "{at} {range_end:?}");
        }
    }
}

/// A message given after `advance` has passed its frame is recorded where that one took up to, and
/// counted as late.
#[test]
fn a_message_moved_because_it_came_late_is_counted() {
    let clock = Ump::masked([0x10F8_0000, 0, 0, 0]);
    let mut recorder = ClipRecorder::new(Beat::ZERO.., &InputState::new()).unwrap();
    // Nothing is taken before the first `follow`, so nothing is late yet.
    recorder.advance(frame(1000));
    recorder.receive(KEYBOARD, frame(100), on(60));
    recorder.follow(
        &transport()
            .with_playback(Playback::Playing {
                since: frame(0),
                from: Beat::ZERO,
            })
            .unwrap(),
        frame(0)..frame(2000),
    );
    recorder.advance(frame(1000));
    // Frame 1000 is still to be taken.
    recorder.receive(KEYBOARD, frame(1000), on(62));
    assert_eq!(recorder.losses().late, 0);

    recorder.receive(KEYBOARD, frame(900), off(60));
    // What the recorder never records loses nothing by its time.
    recorder.receive(KEYBOARD, frame(900), clock);
    recorder.release_all(PADS, frame(900));

    recorder.advance(frame(2000));
    assert_eq!(recorder.losses().late, 1);
    assert_eq!(recorder.losses().lost, 0);
    assert!(
        clip(&recorder).contains(&(2.0, off(60))),
        "moved to frame 1000"
    );
}

/// `late` counts messages, not their packets, and only those that the recorder records or acts
/// on.
#[test]
fn a_late_message_of_many_packets_is_counted_once() {
    let packet = |words: [u32; 2]| Ump::masked([words[0], words[1], 0, 0]);
    // System Exclusive of one, three and no more packets, MIDI-CI in one and in two, and a whole
    // Mixed Data Set packet.
    let whole = [packet([0x3002_7D01, 0])];
    let long = [
        packet([0x3016_7D01, 0x0203_0405]),
        packet([0x3026_0607, 0x0809_0A0B]),
        packet([0x3032_0C0D, 0]),
    ];
    let ci = [packet([0x3006_7E7F, 0x0D70_0102])];
    let long_ci = [packet([0x3016_7E7F, 0x0D70_0102]), packet([0x3032_0304, 0])];
    let mixed = [packet([0x5080_0000, 0])];
    // How many of each message's packets are given in time, ahead of the late ones.
    for (packets, in_time, late) in [
        (&whole[..], 0, 1),
        (&long[..], 0, 1),
        (&long[..], 2, 1),
        (&long[..], 3, 0),
        (&ci[..], 0, 0),
        (&long_ci[..], 0, 0),
        (&mixed[..], 0, 0),
    ] {
        let mut recorder = ClipRecorder::new(Beat::ZERO.., &InputState::new()).unwrap();
        recorder.follow(
            &transport()
                .with_playback(Playback::Playing {
                    since: frame(0),
                    from: Beat::ZERO,
                })
                .unwrap(),
            frame(0)..frame(4000),
        );
        recorder.advance(frame(1000));
        for &packet in &packets[..in_time] {
            recorder.receive(KEYBOARD, frame(1000), packet);
        }
        recorder.advance(frame(2000));
        for &packet in &packets[in_time..] {
            recorder.receive(KEYBOARD, frame(900), packet);
        }
        recorder.advance(frame(3000));
        assert_eq!(
            recorder.losses().late,
            late,
            "{packets:?}, {in_time} in time"
        );
        assert_eq!(recorder.losses().lost, 0);
    }
}

/// The recorder puts a message of several packets together itself, so it too sees where a
/// General MIDI System On ends, and ends the notes and lifts the pedals there.
#[test]
fn a_general_midi_on_in_several_packets_ends_the_notes_and_pedals() {
    let start = Ump::masked([0x3012_7E7F, 0, 0, 0]);
    let end = Ump::masked([0x3032_0901, 0, 0, 0]);
    let mut recorder = recorder(0.0, 2.0, &InputState::new());
    let events = [
        (100, control(64, 127)),
        (200, on(60)),
        (300, start),
        (400, end),
    ];
    record(&mut recorder, &playing(0, 0.0), &events, 500);
    let taken: Vec<Ump> = clip(&recorder)
        .into_iter()
        .map(|(_, packet)| packet)
        .collect();
    assert_eq!(
        taken,
        [
            control(64, 127),
            on(60),
            Ump::masked([0x2080_3C40, 0, 0, 0]),
            control(64, 0),
            start,
            end,
        ]
    );
}

/// A copy made in the middle of a General MIDI System On ends it as the original does.
#[test]
fn a_clone_has_the_system_message_that_is_part_way_through() {
    let volume = Ump::masked([0x20B0_0701, 0, 0, 0]);
    let start = Ump::masked([0x3012_7E7F, 0, 0, 0]);
    let end = Ump::masked([0x3032_0901, 0, 0, 0]);
    let mut before = InputState::new();
    before.receive(KEYBOARD, volume);
    let transport = looping(4.0);
    let mut original = recorder(2.0, 3.0, &before);
    original.receive(KEYBOARD, frame(0), start);
    original.follow(&transport, frame(0)..frame(1));
    original.advance(frame(1));
    let mut copy = original.clone();
    for recorder in [&mut original, &mut copy] {
        record(recorder, &transport, &[(10, end)], 3 * 24_000);
    }
    assert_eq!(clip(&copy), clip(&original));
    assert!(!clip(&original).iter().any(|&(_, packet)| packet == volume));
}

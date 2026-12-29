//! A loop in the notes of a [`MidiClipConfig`]: what sounds on which frame each time round, and
//! what a change of the loop does to the notes that sound. A beat is 24 000 frames at 120 BPM and
//! 48 kHz.

use assert_no_alloc::assert_no_alloc;
use tutti_midi_effects::tutti_timeline::{LoopRegion, Transport};
use tutti_midi_effects::{ClipPlayer, ClipTimeline, MidiClipConfig, MidiClipError};
use tutti_midi1::control_change::ControllerNumber;
use tutti_midi1::{MidiChannel, U7, channel_voice, system};
use tutti_music::MeterMap;
use tutti_ump::{Address, Form, Group, Message, Ump, sysex7};
use tutti_units::{Beat, BeatDuration, Frame};

use crate::clip_player::{clip, play_placed, player, seek};
use crate::common::{control, off, on};
use crate::player::*;

type Placed = (ClipTimeline, MidiClipConfig);

fn region(start: f64, end: f64) -> LoopRegion {
    LoopRegion::new(Beat::new(start), Beat::new(end)).unwrap()
}

/// A clip of `packets` from song beat 0, whose beats `start..end` repeat.
fn repeating(packets: &[(f64, Ump)], start: f64, end: f64) -> Placed {
    let config = MidiClipConfig::new(Beat::ZERO).with_content_loop(region(start, end));
    (clip(packets), config)
}

/// What `placed` plays under `transports` from frame 0 to `end`, the same at three block lengths.
/// Blocks of 64 frames end on the frame of a whole beat.
fn heard(placed: &Placed, transports: &[(u64, Transport)], end: u64) -> Out {
    let [small, odd, long] =
        [64, 513, 4_096].map(|block| play_placed(&mut player(), placed, transports, 0, end, block));
    assert_eq!(small, odd);
    assert_eq!(small, long);
    small
}

/// Plays `edits`, each from its frame on, in blocks of 256 frames of one player that is told
/// nothing of them.
fn edited(notes: &ClipTimeline, edits: &[(u64, MidiClipConfig)], end: u64) -> Out {
    let mut player = player();
    let mut out = Vec::new();
    let ends = edits.iter().skip(1).map(|edit| edit.0).chain([end]);
    for (&(start, config), end) in edits.iter().zip(ends) {
        let placed = (notes.clone(), config);
        let transports = [(0, rolling())];
        out.extend(play_placed(
            &mut player,
            &placed,
            &transports,
            start,
            end,
            256,
        ));
    }
    out
}

#[test]
fn the_loop_repeats_on_its_beats_until_the_clip_ends() {
    let notes = [
        (0.0, on(60)),
        (0.25, off(60)),
        (0.5, on(62)),
        // Past the loop's end: the repeat cuts the note, and this and what is after it never go.
        (1.5, off(62)),
        (1.75, on(70)),
    ];
    let (notes, config) = repeating(&notes, 0.0, 1.0);
    let mut config = config.with_length(BeatDuration::new(2.75));
    config.start = Beat::new(1.0);
    let out = heard(&(notes, config), &[(0, rolling())], 120_000);
    assert_eq!(
        ons(&out),
        [
            (24_000, 60),
            (36_000, 62),
            (48_000, 60),
            (60_000, 62),
            (72_000, 60),
            (84_000, 62),
        ]
    );
    assert_eq!(
        offs(&out),
        [
            (30_000, 60),
            (48_000, 62),
            (54_000, 60),
            (72_000, 62),
            (78_000, 60),
            // The clip ends on frame 90 000.
            (89_999, 62),
        ]
    );
}

#[test]
fn what_is_before_the_loop_plays_once() {
    let notes = [
        (0.0, on(50)),
        (0.25, off(50)),
        (0.5, on(60)),
        (0.75, off(60)),
    ];
    let out = heard(
        &repeating(&notes, 0.5, 1.0),
        &[(0, rolling())],
        4 * 12_000 + 1,
    );
    assert_eq!(
        ons(&out),
        [
            (0, 50),
            (12_000, 60),
            (24_000, 60),
            (36_000, 60),
            (48_000, 60)
        ]
    );
}

#[test]
fn content_that_starts_inside_the_loop_plays_the_rest_of_it_and_then_all() {
    let notes = [
        (0.0, on(60)),
        (0.25, off(60)),
        (0.5, on(62)),
        (0.75, off(62)),
    ];
    let (notes, config) = repeating(&notes, 0.0, 1.0);
    let placed = (notes, config.with_content_start(Beat::new(0.5)));
    let out = heard(&placed, &[(0, rolling())], 48_000);
    assert_eq!(
        ons(&out),
        [(0, 62), (12_000, 60), (24_000, 62), (36_000, 60)]
    );
}

#[test]
fn each_time_round_starts_with_the_settings_of_the_loops_start() {
    let notes = [
        (0.0, control(7, 100)),
        (0.0, on(60)),
        (0.25, control(7, 20)),
        (0.25, control(64, 127)),
        (0.5, off(60)),
    ];
    // The loop starts where the volume is 100 already.
    let out = heard(&repeating(&notes, 0.0, 1.0), &[(0, rolling())], 24_001);
    let again: Vec<Ump> = (out.iter().filter(|sent| sent.0 == 24_000))
        .map(|sent| sent.1)
        .collect();
    assert_eq!(again.first(), Some(&control(64, 0)), "{out:?}");
    assert_eq!(again.last(), Some(&on(60)), "{out:?}");
    assert!(again.contains(&control(7, 100)), "{out:?}");

    // And where it is 20, from an event before the loop.
    let notes = [(0.0, control(7, 20)), (0.5, on(60)), (0.75, control(7, 90))];
    let out = heard(&repeating(&notes, 0.5, 1.0), &[(0, rolling())], 24_001);
    let volumes: Vec<(u64, Ump)> = (out.iter().copied())
        .filter(|sent| [control(7, 20), control(7, 90)].contains(&sent.1))
        .collect();
    assert_eq!(
        volumes,
        [
            (0, control(7, 20)),
            (18_000, control(7, 90)),
            (24_000, control(7, 20))
        ]
    );
}

#[test]
fn a_packet_less_than_a_frame_before_the_end_goes_ahead_of_the_repeat() {
    let hair = 0.5 / 24_000.0;
    let notes = [(0.0, on(60)), (1.0 - hair, control(1, 9))];
    let out = heard(&repeating(&notes, 0.0, 1.0), &[(0, rolling())], 24_001);
    let place = |packet| out.iter().rposition(|&sent| sent == (24_000, packet));
    assert!(place(control(1, 9)).unwrap() < place(on(60)).unwrap());
}

#[test]
fn a_packet_just_before_the_loop_is_not_in_it() {
    let hair = 0.5 / 24_000.0;
    let notes = [(0.5 - hair, on(50)), (0.5, on(60))];
    let placed = repeating(&notes, 0.5, 1.0);
    let out = heard(&placed, &[(0, rolling())], 25_000);
    // Both on the frame of the loop's start, and the second alone when it repeats.
    assert_eq!(ons(&out), [(12_000, 50), (12_000, 60), (24_000, 60)]);
    // A song that jumps to the repeat has the loop alone too, on the frame of the jump.
    let sought = play_placed(&mut player(), &placed, &seek(1_000, 1.5), 0, 1_100, 64);
    assert_eq!(ons(&sought), [(1_000, 60)]);
}

/// Every packet of the loop goes once each time round, on the first frame at or after its beat,
/// where no beat but the first is on a frame.
#[test]
fn no_packet_is_lost_or_doubled_over_many_repeats() {
    let bpm = 133.7;
    let frames_per_beat = 48_000.0 * 60.0 / bpm;
    let length = 1.0 / 60.0;
    let notes = [
        (0.0, on(60)),
        (length * 0.4, off(60)),
        (length * 0.5, on(61)),
        (length * 0.9, off(61)),
    ];
    let transport = playing(stopped(tempo(bpm), MeterMap::default()), 0, 0.0);
    let out = heard(&repeating(&notes, 0.0, length), &[(0, transport)], 200_000);
    let expected: Vec<(u64, Ump)> = (0..)
        .flat_map(|n| notes.map(|(beat, packet)| (f64::from(n) * length + beat, packet)))
        .map(|(beat, packet)| ((beat * frames_per_beat - 1e-6).ceil() as u64, packet))
        .take_while(|sent| sent.0 < 200_000)
        .collect();
    assert!(expected.len() > 2_000);
    assert_eq!(out, expected);
}

#[test]
fn the_shortest_loop_repeats_many_times_in_one_call() {
    let shortest = MidiClipConfig::MIN_CONTENT_LOOP.get();
    let out = heard(
        &repeating(&[(0.0, on(60))], 0.0, shortest),
        &[(0, rolling())],
        10_000,
    );
    // A 64th of a beat is 375 frames.
    let expected: Vec<(u64, u8)> = (0..10_000).step_by(375).map(|at| (at, 60)).collect();
    assert_eq!(ons(&out), expected);
    no_stuck_note(&play_placed(
        &mut player(),
        &repeating(&[(0.0, on(60)), (0.01, off(60))], 0.0, shortest),
        &[(0, rolling())],
        0,
        9_000,
        4_096,
    ));
}

#[test]
fn a_seek_into_a_later_time_round_plays_on_from_there() {
    let notes = [
        (0.0, on(60)),
        (0.25, off(60)),
        (0.5, on(62)),
        (0.75, off(62)),
    ];
    let placed = repeating(&notes, 0.0, 1.0);
    // To beat 7.25, a quarter of a beat into the eighth time round.
    let out = play_placed(&mut player(), &placed, &seek(1_000, 7.25), 0, 32_000, 256);
    assert_eq!(
        ons(&out),
        [(0, 60), (7_000, 62), (19_000, 60), (31_000, 62)]
    );
}

#[test]
fn the_songs_loop_and_the_notes_loop_are_two() {
    let notes = [(0.0, on(60)), (0.25, off(60))];
    // The song repeats 1.5 beats, and the notes one: the second time round is cut in its middle.
    let transport = looped(rolling(), 0.0, 1.5);
    let out = heard(&repeating(&notes, 0.0, 1.0), &[(0, transport)], 90_000);
    assert_eq!(
        ons(&out),
        [
            (0, 60),
            (24_000, 60),
            (36_000, 60),
            (60_000, 60),
            (72_000, 60)
        ]
    );
}

#[test]
fn a_change_that_leaves_the_notes_where_they_are_cuts_none() {
    let packets = [(0.0, on(60)), (0.9, off(60)), (1.5, on(62)), (1.9, off(62))];
    let notes = clip(&packets);
    let once = MidiClipConfig::new(Beat::ZERO);
    let of = |start, end| once.with_content_loop(region(start, end));
    // On the first time round: a loop set, its end moved, its start moved.
    let edits = [
        (0, once),
        (2_560, of(0.0, 4.0)),
        (5_120, of(0.0, 2.0)),
        (7_680, of(1.0, 2.0)),
    ];
    let out = edited(&notes, &edits, 61_000);
    assert_eq!(ons(&out), [(0, 60), (36_000, 62), (60_000, 62)]);
    assert_eq!(offs(&out), [(21_600, 60), (45_600, 62)]);
    // On the third: a loop of half the length has the notes where they are, on its fifth.
    let edits = [(0, of(0.0, 1.0)), (51_200, of(0.0, 0.5))];
    let out = edited(&clip(&[(0.0, on(60)), (0.25, off(60))]), &edits, 60_100);
    assert_eq!(
        ons(&out),
        [(0, 60), (24_000, 60), (48_000, 60), (60_000, 60)]
    );
    assert_eq!(offs(&out), [(6_000, 60), (30_000, 60), (54_000, 60)]);
}

#[test]
fn a_change_that_moves_the_notes_under_the_position_is_a_jump() {
    let packets = [(0.0, on(60)), (0.9, off(60)), (1.5, on(62)), (1.9, off(62))];
    let notes = clip(&packets);
    let once = MidiClipConfig::new(Beat::ZERO);
    // On the second time round the loop goes: the song is on beat 1.25, and so are the notes.
    let edits = [
        (0, once.with_content_loop(region(0.0, 1.0))),
        (30_208, once),
    ];
    let out = edited(&notes, &edits, 40_000);
    assert_eq!(ons(&out), [(0, 60), (24_000, 60), (36_000, 62)]);
    assert_eq!(offs(&out), [(21_600, 60), (30_208, 60)]);
    // The loop's end comes to be before the position, which is on beat 0.4 then.
    let edits = [
        (0, once),
        (9_728, once.with_content_loop(region(0.0, 0.25))),
    ];
    let out = edited(&notes, &edits, 12_001);
    assert_eq!(ons(&out), [(0, 60), (12_000, 60)]);
    assert_eq!(offs(&out), [(9_728, 60)]);
    // A clip moved in the song needs no word of it either.
    let edits = [(0, once), (9_728, MidiClipConfig::new(Beat::new(-1.0)))];
    let out = edited(&notes, &edits, 12_001);
    assert_eq!(ons(&out), [(0, 60), (12_000, 62)]);
    assert_eq!(offs(&out), [(9_728, 60)]);
}

/// What a repeat sends again of the settings has System Exclusive messages, and each goes out
/// whole, with nothing inside it, whatever the output refuses.
#[test]
fn a_repeat_never_cuts_a_system_exclusive_message() {
    // Global Parameter Control of the reverb (General MIDI 2), a message of two packets, is before
    // the loop. A System Reset in it undoes that, so each repeat sends it again.
    let bytes = [0x7F, 0x7F, 0x04, 0x05, 1, 1, 1, 1, 1, 1, 30];
    let payload = sysex7::Payload::try_from(bytes.as_slice()).unwrap();
    let mut packets: Vec<(f64, Ump)> = sysex7::Packets::from_payload(Group::MIN, payload)
        .map(|packet| (0.0, packet))
        .collect();
    assert_eq!(packets.len(), 2);
    let reset = system::Message::RealTime(system::RealTime::Reset);
    packets.extend([
        (0.02, on(60)),
        (0.025, Ump::from(Message::System(Group::MIN, reset))),
        (0.03, control(7, 20)),
    ]);
    let (notes, config) = repeating(&packets, 0.02, 0.02 + 1.0 / 60.0);
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut player = ClipPlayer::new(8);
    let transport = rolling();
    let mut out: Vec<Ump> = Vec::with_capacity(1 << 16);
    for block in 0..4_000 {
        let span = Frame::new(block * 512)..Frame::new((block + 1) * 512);
        assert_no_alloc(|| {
            player.process(&notes, &config, &transport, span, |_, packet| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                // The first block has the message as the clip has it.
                let taken = block == 0 || !state.is_multiple_of(3);
                if taken {
                    out.push(packet);
                }
                taken
            });
        });
    }
    let (mut open, mut whole) = (false, 0);
    for packet in out {
        match packet.decode() {
            Ok(Message::SysEx7(_, part)) => match part.form() {
                Form::Complete => assert!(!open),
                Form::Start => assert!(!std::mem::replace(&mut open, true)),
                Form::Continue => assert!(open),
                Form::End => {
                    assert!(std::mem::replace(&mut open, false));
                    whole += 1;
                }
            },
            _ => assert!(!open, "{packet:?} is inside a message"),
        }
    }
    assert!(whole > 1_000, "{whole}");
}

#[test]
fn a_loop_nothing_comes_to_or_too_short_is_refused_and_plays_nothing() {
    let (notes, config) = repeating(&[(0.0, on(60))], 0.0, 1.0);
    let start = Beat::new(1.0);
    let content_loop = region(0.0, 1.0);
    let late = config.with_content_start(start);
    let error = MidiClipError::LoopBeforeContent {
        content_loop,
        content_start: start,
    };
    assert_eq!(late.check(), Err(error));
    let content_loop = region(0.0, 1.0 / 64.0 - 1e-5);
    let short = config.with_content_loop(content_loop);
    assert_eq!(
        short.check(),
        Err(MidiClipError::LoopTooShort { content_loop })
    );
    assert_eq!(
        config.with_content_loop(region(0.0, 1.0 / 64.0)).check(),
        Ok(())
    );
    for config in [late, short] {
        let placed = (notes.clone(), config);
        assert_eq!(heard(&placed, &[(0, rolling())], 10_000), []);
    }
}

/// So far out that a loop's length is less than the step between two beats, a call still ends and
/// repeats at most once a frame.
#[test]
fn a_song_too_far_out_for_its_beats_to_tell_the_repeats_apart_plays_on() {
    let placed = repeating(&[(0.0, on(60))], 0.0, 1.0 / 64.0);
    for beat in [1e15, 1e17, 1e300] {
        let transport = playing(stopped(tempo(120.0), MeterMap::default()), 0, beat);
        let out = play_placed(&mut player(), &placed, &[(0, transport)], 0, 1_024, 256);
        assert!(ons(&out).len() <= 1_024, "{beat}: {}", ons(&out).len());
    }
}

/// A change on the very frame of a repeat, which leaves the notes where they are, loses nothing of
/// the time round that ends there.
#[test]
fn a_change_on_the_frame_of_a_repeat_loses_no_packet() {
    let hair = 0.5 / 24_000.0;
    let notes = clip(&[(0.0, on(60)), (0.5, off(60)), (1.0 - hair, control(1, 9))]);
    let once = MidiClipConfig::new(Beat::ZERO);
    let bar = once.with_content_loop(region(0.0, 1.0));
    let mut trimmed = bar.with_content_start(Beat::new(-1.0));
    trimmed.start = Beat::new(-1.0);
    let unchanged = edited(&notes, &[(0, bar)], 48_100);
    assert!(unchanged.contains(&(24_000, control(1, 9))));
    for changed in [bar.with_length(BeatDuration::new(8.0)), trimmed] {
        for frame in [24_000, 48_000] {
            let out = edited(&notes, &[(0, bar), (frame, changed)], 48_100);
            assert_eq!(out, unchanged, "{changed:?} on {frame}");
        }
    }
    // The loop itself is set on the frame it repeats on.
    assert_eq!(
        edited(&notes, &[(0, once), (24_000, bar)], 48_100),
        unchanged
    );
}

#[test]
fn a_loop_set_on_the_frame_the_clip_starts_delays_no_note() {
    let notes = clip(&[(0.0, on(60))]);
    let config = MidiClipConfig::new(Beat::new(1.0));
    let looped = config.with_content_loop(region(0.0, 4.0));
    let out = edited(&notes, &[(0, config), (24_000, looped)], 24_100);
    assert_eq!(ons(&out), [(24_000, 60)]);
}

/// Settings of several Groups before a loop that has notes alone are read once, so the shortest
/// loop has every note in blocks that it repeats in many times.
#[test]
fn a_loop_of_notes_has_them_all_whatever_is_before_it() {
    let shortest = MidiClipConfig::MIN_CONTENT_LOOP.get();
    let volume = |group: u8, value: u32| {
        let address = Address {
            group: Group::new(group).unwrap(),
            channel: MidiChannel::MIN,
        };
        let voice = channel_voice::Message::ControlChange {
            controller: ControllerNumber::new(7).unwrap(),
            value: U7::new(value as u8).unwrap(),
        };
        Ump::from(Message::midi1(address, voice))
    };
    let mut packets: Vec<(f64, Ump)> = (0..900)
        .flat_map(|i| (0..4).map(move |group| (f64::from(i) * 1e-4, volume(group, i % 127))))
        .collect();
    packets.extend([(1.0, on(60)), (1.001, off(60))]);
    let (notes, config) = repeating(&packets, 1.0, 1.0 + shortest);
    let placed = (notes, config.with_content_start(Beat::new(1.0)));
    let expected: Vec<(u64, u8)> = (0..96_000).step_by(375).map(|at| (at, 60)).collect();
    assert_eq!(ons(&heard(&placed, &[(0, rolling())], 96_000)), expected);
}

/// The pedal that is down before the loop is lifted at each repeat, and put down again.
#[test]
fn a_repeat_puts_a_pedal_down_again_that_the_loop_starts_with() {
    let notes = [(0.0, control(64, 127)), (0.5, on(60)), (0.75, off(60))];
    let out = heard(&repeating(&notes, 0.5, 1.0), &[(0, rolling())], 60_000);
    let pedals: Vec<(u64, Ump)> = (out.iter().copied())
        .filter(|sent| [control(64, 127), control(64, 0)].contains(&sent.1))
        .collect();
    let mut expected = vec![(0, control(64, 127))];
    for at in [24_000, 36_000, 48_000] {
        expected.extend([(at, control(64, 0)), (at, control(64, 127))]);
    }
    assert_eq!(pedals, expected);
}

#[test]
fn a_loop_whose_length_is_past_every_number_plays_once() {
    let placed = repeating(&[(0.0, on(60)), (0.5, off(60))], -f64::MAX, f64::MAX);
    assert_eq!(placed.1.check(), Ok(()));
    let out = heard(&placed, &[(0, rolling())], 24_000);
    assert_eq!(ons(&out), [(0, 60)]);
}

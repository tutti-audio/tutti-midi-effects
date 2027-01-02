//! A [`ClipPlayer`] that comes back into a clip after it left it, where another may have sent to
//! the output since.

use tutti_midi_effects::{ClipTimeline, MidiClipConfig};
use tutti_midi1::{U7, U14};
use tutti_midi1::{channel_voice, system};
use tutti_ump::midi2::{BendValue, ChannelVoice, ControlValue, RegisteredPerNoteController};
use tutti_ump::reserved::MaybeReserved;
use tutti_ump::{Group, Message, Ump, sysex7};
use tutti_units::BeatDuration;

use crate::clip_player::{at_the_start, clip, play_placed, player, seek};
use crate::common::{control, midi1, midi2, note, off, on};

const BEAT: u64 = 24_000;

/// A clip 4 beats long that sends `statements` at its start and holds a note later.
fn stating(statements: &[Ump], notes: [Ump; 2]) -> (ClipTimeline, MidiClipConfig) {
    let mut packets: Vec<(f64, Ump)> = statements.iter().map(|&packet| (0.0, packet)).collect();
    packets.extend([(2.0, notes[0]), (3.0, notes[1])]);
    let mut config = at_the_start();
    config.length = Some(BeatDuration::new(4.0));
    (clip(&packets), config)
}

/// What the player sends when it comes back to beat 1 after it has played past the clip's end.
fn sent_on_coming_back(placed: &(ClipTimeline, MidiClipConfig)) -> Vec<Ump> {
    let mut player = player();
    let back = 5 * BEAT;
    let transports = seek(back, 1.0);
    let out = play_placed(&mut player, placed, &transports, 0, back + BEAT / 2, 256);
    out.iter()
        .filter(|sent| sent.0 >= back)
        .map(|sent| sent.1)
        .collect()
}

fn change(controller: u8, value: u32) -> Ump {
    midi2(ChannelVoice::control_change(
        tutti_midi1::control_change::ControllerNumber::new(controller).unwrap(),
        ControlValue::new(value),
    ))
}

#[test]
fn values_at_their_start_are_sent_again_on_coming_back_in_midi1() {
    let statements = [
        control(7, 100),
        control(10, 64),
        midi1(channel_voice::Message::PitchBend(U14::new(8192).unwrap())),
        midi1(channel_voice::Message::ProgramChange(U7::new(0).unwrap())),
    ];
    let sent = sent_on_coming_back(&stating(&statements, [on(60), off(60)]));
    let missing: Vec<_> = statements.iter().filter(|it| !sent.contains(it)).collect();
    assert!(missing.is_empty(), "missing {missing:?} of {sent:?}");
}

#[test]
fn values_at_their_start_are_sent_again_on_coming_back_in_midi2() {
    let per_note = midi2(ChannelVoice::RegisteredPerNoteController {
        note: note(60),
        controller: MaybeReserved::Value(RegisteredPerNoteController::Volume),
        value: ControlValue::new(0xC924_9249),
    });
    let statements = [
        change(7, 0xC800_0000),
        change(10, 0x8000_0000),
        midi2(ChannelVoice::PitchBend(BendValue::new(0x8000_0000))),
        midi2(ChannelVoice::ProgramChange {
            program: U7::new(0).unwrap(),
            bank: None,
        }),
        per_note,
    ];
    let notes = [on(60), off(60)];
    let sent = sent_on_coming_back(&stating(&statements, notes));
    let decoded: Vec<_> = sent.iter().map(|packet| packet.decode()).collect();
    let missing: Vec<_> = statements
        .iter()
        .filter(|&it| match it.decode() {
            Ok(Message::Midi2ChannelVoice(_, ChannelVoice::ProgramChange { program, .. })) => {
                !decoded.iter().any(|sent| {
                    matches!(sent, Ok(Message::Midi2ChannelVoice(_, ChannelVoice::ProgramChange { program: p, .. })) if *p == program)
                })
            }
            _ => !sent.contains(it),
        })
        .collect();
    assert!(missing.is_empty(), "missing {missing:?} of {decoded:?}");
}

#[test]
fn a_clip_that_states_nothing_sends_nothing_on_coming_back() {
    let sent = sent_on_coming_back(&stating(&[], [on(60), off(60)]));
    assert_eq!(sent, []);
}

/// A Configuration Message with no Member Channels turns off a zone another set up meanwhile.
#[test]
fn a_zone_the_clip_turns_off_is_turned_off_again_on_coming_back() {
    let zone_off = [control(101, 0), control(100, 6), control(6, 0)];
    let sent = sent_on_coming_back(&stating(&zone_off, [on(60), off(60)]));
    assert!(
        zone_off.iter().all(|packet| sent.contains(packet)),
        "{sent:?}"
    );
}

/// A System Reset is never sent itself: a GM2 System On and a GM System Off stand for it.
#[test]
fn a_system_reset_of_the_clip_is_stood_for_again_on_coming_back() {
    let reset = system::Message::RealTime(system::RealTime::Reset);
    let reset = Ump::from(Message::System(Group::MIN, reset));
    let sent = sent_on_coming_back(&stating(&[reset], [on(60), off(60)]));
    for mode in [0x03, 0x02] {
        let bytes = [0x7E, 0x7F, 0x09, mode];
        let payload = sysex7::Payload::try_from(&bytes[..]).unwrap();
        let mut message = sysex7::Packets::from_payload(Group::MIN, payload);
        let message = message.next().unwrap();
        assert!(sent.contains(&message), "no {message:?} in {sent:?}");
    }
}

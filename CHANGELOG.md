# Changelog

## Unreleased

- `ClipPlayer`: fixed, after it left its clip and came back, a zone the clip turns off was left on where another had turned it on, a zone the clip sets up was set up without putting back the channels it had left, and a System Reset of the clip was not stood for.
- `ClipPlayer`: fixed, after it left its clip and came back, a value the clip states at its start value (a Pitch Bend at the centre, program 0, a reverb send of 40) was not sent, so what another had set there stayed.
- `ClipPlayer`: coming back, a program the clip selects with no bank is now sent with no Bank Select, so the instrument keeps the bank it has, as when the clip is played from its start.
- `InputState` and `ClipRecorder`: fixed, a value that one input set for a note another held could be said ahead before an older one, which then held.
- `InputState` and `ClipRecorder`: fixed, with several inputs on one Channel what was said ahead could give the instrument another bank than it had, as each input had its own.
- `InputState` and `ClipRecorder`: fixed, a clone made in the middle of a General MIDI System message did not have it.
- `InputState` and `ClipRecorder`: fixed, a Per-Note Management reset was not said ahead, so an instrument with values of its own for the note kept them.
- `InputState` and `ClipRecorder`: fixed, poly pressure set before a Reset All Controllers was said again for a key that was down.
- `ClipRecorder::finish` ends the recording where it has got to: keys and pedals are let go there in the clip and in `try_next`.
- `InputState` and `ClipRecorder`: fixed, a General MIDI System On or Off that came in several packets was missed. A message of that kind with bytes past its end is no longer read as one, as the receiver of a clip does not read it.
- `InputState`: fixed, `release_all` forgot what the input had set for single notes (per-note controllers and pitch bend, poly pressure), which the instrument keeps. A Per-Note Management reset now forgets the note's values from every input.
- `InputState`: fixed, a MIDI 2.0 Control Change 96 or 97 was added up as a Data Increment or Decrement, which a receiver does not take it for.
- `ClipRecorder::try_next`: fixed, a key struck just before a wrap and not let go, which the next lap begins with, was given a Note On with no Note Off. The clip and the takes are as before.
- `ClipRecorder::losses` counts as late a message given after `advance` had passed its frame, which is recorded on a later frame than it was played on.
- `ClipPlayer`: fixed, a stop whose Note Offs could not be sent yet, behind a System Exclusive message part way sent, left the notes sounding if the song then played outside the clip.
- `ClipRecorder`: records what is played into a clip, on the beats of the song, over a range and, with `every_lap`, over each lap of a loop. `InputState` keeps what the inputs, told apart by `InputId`, set and hold down before it.
- The docs of `ClipTimeline` give the time it takes to make one as measured now.
- `MidiClipConfig` holds no notes, and the `serde` feature saves it; the notes are saved as a MIDI Clip File.
- `ClipTimeline::to_clip`: the notes as a MIDI Clip File, with the config to save beside it, so that the same notes play when it is loaded.
- `ClipTimeline::end`: the beat of the last packet.
- `Transpose`, a shift of every note by semitones (`Transposition`), as a `NoteEffect`.
- `ChannelMap` with `Routes`, and `MidiFilter` with `Pass` and `Kind`.
- `VelocityLaw` and `Exponent`: the velocity of each Note On by a power, a factor, an offset or a fixed value.
- `NoteEffect` with a `NoteMap`, on the sender of `tutti_ump::sender`, which keeps the output note of every sounding input note; `NoteMap` and `Counts` are that module's.
- `Scheduler` and `SchedulerFull`: a queue of a fixed capacity of events to come, by frame.
- `Arpeggiator` (`ArpSettings`, `Pattern`) and `NoteRepeat` (`RepeatSettings`): the keys that are down played at the steps of a `StepClock`, free or on a transport's grid (`StepTiming`).
- `MidiDelay` (`DelaySettings`, `DelayTiming`): each note again at an interval in time or beats, weaker each time.
- `ClipPlayer` chases with the General MIDI 2 MPE receiver: a jump sends what the output lacks of the state at the new position, MPE zones among it, and a stop returns what the output was sent, over calls where it is large. Volume and the other pairs go as both halves.
- `Arpeggiator`, `NoteRepeat`, `MidiDelay` and `ClipPlayer` give what ends their sounding notes by `for_each_release`, before named `releases`, as the `Relay` and `Record` of `tutti_ump::sender` do.
- `ClipPlayer::with_modes` and `ClipTimeline::with_modes` read a clip as the instrument downstream does (`tutti_general_midi`, re-exported): an SFZ instrument is `Modes::Own`. `ClipTimeline::modes` says what a clip was made for.
- `MidiClipConfig` places a clip in a song, and `ClipPlayer::process` takes it with the notes, a `ClipTimeline`. A player sends only inside its clip, ends it one frame before an end it knows of and comes in one frame after a seek or an edit it did not know of while the song plays, so that another clip ends its notes first; it plays all that is on the frame of its start, so a clip split in two plays each note once; where playback starts from a stop no clip sounds, and it comes in on the frame.

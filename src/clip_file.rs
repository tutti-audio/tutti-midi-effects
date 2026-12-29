//! Writing a clip's notes to a MIDI Clip File.

use alloc::vec::Vec;
use core::error::Error;
use core::fmt;

use tutti_midi_file::clip::{BuildError, ConfigurationHeader, SequenceData};
use tutti_midi_file::{Clip, Tick};
use tutti_timeline::LoopRegion;
use tutti_ump::utility::TicksPerQuarterNote;
use tutti_units::{Beat, BeatDuration, Real};

use crate::{ClipTimeline, MidiClipConfig, MidiClipError};

/// 2^12 * 3 * 5: a division that places halves down to 1/4096, thirds and fifths of a beat exactly.
const TICKS_PER_QUARTER: TicksPerQuarterNote = TicksPerQuarterNote::new(61_440).unwrap();

/// The ticks before a bound that the packets and the other bounds before it can need.
const ROOM: Tick = Tick::new(4);

/// Two ticks below this are two beats in an `f64`, and no file reaches it: its gap would be
/// [`BuildError::TooLarge`].
const FARTHEST_BOUND: Tick = Tick::new(1 << 52);

impl ClipTimeline {
    /// Returns the notes as a MIDI Clip File (M2-116), and the config to save beside it.
    ///
    /// A file places each packet on a tick, here 61,440 to a quarter note. Halves of a beat down to
    /// 1/4096, thirds and fifths are exact, and another beat, a seventh say, is rounded to the
    /// nearest tick. So save the config returned and not `config`: it is `config` with
    ///
    /// - its [`content_start`](MidiClipConfig::content_start) and its end on ticks too. A packet
    ///   before one of them stays before it, and one on or past it stays on or past it, so the clip
    ///   has the same packets when it is loaded. For that a packet can move by a tick and a half,
    ///   which is less than a frame of 48 kHz from 71 BPM on;
    /// - its [`content_start`](MidiClipConfig::content_start) later by whole beats, where packets are
    ///   before beat 0. A file has no place for those, so all packets are moved later by as much.
    ///
    /// A [`content_loop`](MidiClipConfig::content_loop) is moved by those whole beats and nothing
    /// else, so the clip keeps time however often it repeats. The loop too has the same packets when
    /// the clip is loaded, and a clip that ended with it still does.
    ///
    /// Every packet is saved, those outside the clip's bounds too. The [`modes`](Self::modes) are
    /// not in a file: give a loaded clip its own [`with_modes`](Self::with_modes).
    ///
    /// # Errors
    ///
    /// Returns [`ClipFileError::Config`] for a config that [`check`](MidiClipConfig::check) refuses,
    /// and [`ClipFileError::File`] for packets that a file cannot have, as
    /// [`Clip::new`](tutti_midi_file::Clip::new) says: a Utility message, a text whose packets are
    /// interrupted, or a packet too far out.
    ///
    /// # Examples
    ///
    /// A clip with an upbeat, a note before its beat 0:
    ///
    /// ```
    /// use tutti_midi_effects::{ClipTimeline, MidiClipConfig};
    /// use tutti_midi_effects::tutti_midi_file::Clip;
    /// use tutti_midi_effects::tutti_midi_file::clip::Timeline;
    /// use tutti_units::{Beat, BeatDuration};
    /// # use tutti_ump::Ump;
    /// # // A MIDI 1.0 Note On and Note Off of middle C.
    /// # let on = Ump::masked([0x2090_3C64, 0, 0, 0]);
    /// # let off = Ump::masked([0x2080_3C40, 0, 0, 0]);
    ///
    /// let mut timeline = Timeline::default();
    /// timeline.packets = vec![(Beat::new(-0.5), on), (Beat::new(1.0), off)];
    /// let notes = ClipTimeline::try_from(&timeline)?;
    /// let config = MidiClipConfig::new(Beat::new(16.0))
    ///     .with_content_start(Beat::new(-0.5))
    ///     .with_length(BeatDuration::new(4.0));
    ///
    /// // Save the bytes, and the config in the app's own format.
    /// let (clip, saved) = notes.to_clip(&config)?;
    /// let bytes = clip.to_bytes();
    ///
    /// // Load.
    /// let loaded = ClipTimeline::try_from(&Clip::from_bytes(&bytes)?.timeline())?;
    /// assert_eq!(loaded.packets(), [(Beat::new(0.5), on), (Beat::new(2.0), off)]);
    /// assert_eq!(saved, config.with_content_start(Beat::new(0.5)));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn to_clip(
        &self,
        config: &MidiClipConfig,
    ) -> Result<(Clip, MidiClipConfig), ClipFileError> {
        config.check()?;
        let first = self.packets().first().map_or(Beat::ZERO, |&(beat, _)| beat);
        let start = config.content_start;
        let end = End::new(config);
        let content_loop = config.content_loop;

        let mut later = BeatDuration::new(Real::ceil(-first.get()).max(0.0));
        let start_edge = Edge::new(start);
        let loop_edges = content_loop.map(|region| [region.start(), region.end()].map(Edge::new));
        let edges = [Some(start_edge), end.edge, loop_edges.map(|edges| edges[0])];
        if edges.into_iter().flatten().any(|edge| {
            edge.is_after(first) && bound(edge.beat + later).is_some_and(|tick| tick < ROOM)
        }) {
            // There are too few ticks before the edge for what is before it.
            later += BeatDuration::new(1.0);
        }

        let mut bounds = Bounds::default();
        for edge in loop_edges.into_iter().flatten() {
            if bound(edge.beat + later).is_some() {
                bounds.add(edge, first_on_or_past(edge.beat + later));
            }
        }
        let start_tick = bound(start + later).map(|tick| bounds.fit(start_edge, tick, end.edge));
        if let Some(tick) = start_tick {
            bounds.add(start_edge, tick);
        }
        let end_tick = end.edge.and_then(|edge| {
            let tick = bounds.fit(edge, bound(edge.beat + later)?, None);
            bounds.add(edge, tick);
            Some(tick)
        });

        let sequence = self
            .packets()
            .iter()
            .map(|&(beat, packet)| {
                let tick = Tick::from_beat(beat + later, TICKS_PER_QUARTER)?;
                Some((bounds.fit_packet(beat, tick), packet))
            })
            .collect::<Option<SequenceData>>()
            .ok_or(BuildError::TooLarge)?;
        let clip = Clip::new(TICKS_PER_QUARTER, ConfigurationHeader::new(), sequence)?;

        let mut saved = *config;
        saved.content_start =
            start_tick.map_or(start + later, |tick| tick.to_beats(TICKS_PER_QUARTER));
        if let Some(region) = content_loop {
            // Whole beats later, it is as long as before, or a rounding from it.
            saved.content_loop =
                LoopRegion::new(region.start() + later, region.end() + later).or(content_loop);
        }
        if let Some(tick) = end_tick {
            let end = tick.to_beats(TICKS_PER_QUARTER) + end.repeated;
            saved.length = Some(end - saved.content_start);
        } else if let Some(at) = end.on_the_loops
            && start_tick.is_some()
        {
            saved.length = Some(at + later + end.repeated - saved.content_start);
        }
        Ok((clip, saved))
    }
}

/// Where in the notes a clip ends.
#[derive(Default)]
struct End {
    /// The beat of the notes at the clip's end, which a tick is found for. `None` for a clip that
    /// ends with its loop, or has no end that a file reaches.
    edge: Option<Edge>,
    /// The end of the loop, for a clip that ends with it.
    on_the_loops: Option<Beat>,
    /// How much longer the clip is than its notes up to there, by the loop's repeats.
    repeated: BeatDuration,
}

impl End {
    fn new(config: &MidiClipConfig) -> Self {
        let Some(length) = config.length else {
            return Self::default();
        };
        let edge = Edge::new(config.content_start + length);
        let Some(region) = config.content_loop else {
            return Self {
                edge: Some(edge),
                ..Self::default()
            };
        };
        if edge.rounding > region.length().get() / 4.0 {
            // So far out, no sum of beats says where in the loop it is.
            return Self::default();
        }
        let times = (edge.beat - region.end()).get() / region.length().get();
        let whole = Real::round(times).max(0.0);
        let repeated = region.length() * whole;
        if edge.is_on(region.end() + repeated) {
            return Self {
                edge: None,
                on_the_loops: Some(region.end()),
                repeated,
            };
        }
        let repeated = region.length() * Real::ceil(times).max(0.0);
        Self {
            edge: Some(Edge {
                beat: edge.beat - repeated,
                ..edge
            }),
            on_the_loops: None,
            repeated,
        }
    }
}

/// A beat of the notes that parts them: where the clip starts or ends in them, or the loop does.
#[derive(Clone, Copy)]
struct Edge {
    beat: Beat,
    /// How far from it a beat is that is on it but for rounding: sums and some readers of decimal
    /// text leave a beat a few steps of an `f64` off.
    rounding: f64,
}

impl Edge {
    fn new(beat: Beat) -> Self {
        Self {
            beat,
            rounding: 4.0 * f64::EPSILON * beat.get().abs(),
        }
    }

    /// Whether `beat` is before it by more than rounding.
    fn is_after(self, beat: Beat) -> bool {
        beat.get() < self.beat.get() - self.rounding
    }

    fn is_on(self, beat: Beat) -> bool {
        (self.beat - beat).get().abs() <= self.rounding
    }

    /// Whether `other` is after it by more than the rounding of either.
    fn is_before(self, other: Self) -> bool {
        self.beat.get() < other.beat.get() - self.rounding.max(other.rounding)
    }
}

/// The edges, each with the first tick on or past it in the file. A packet stays on its side of
/// each.
#[derive(Default)]
struct Bounds(Vec<(Edge, Tick)>);

impl Bounds {
    fn add(&mut self, edge: Edge, first: Tick) {
        self.0.push((edge, first));
    }

    /// The tick for `edge`, near `tick`, with a tick between it and each edge that is there, and
    /// another where `between` is between the two.
    fn fit(&self, edge: Edge, tick: Tick, between: Option<Edge>) -> Tick {
        self.0.iter().fold(tick, |tick, &(other, first)| {
            let room = |low: Edge, high| {
                1 + u64::from(between.is_some_and(|at| low.is_before(at) && at.is_before(high)))
            };
            if edge.is_before(other) {
                tick.min(Tick::new(first.get().saturating_sub(room(edge, other))))
            } else if other.is_before(edge) {
                tick.max(Tick::new(first.get() + room(other, edge)))
            } else {
                tick
            }
        })
    }

    /// The tick nearest to `tick` that has a packet on `beat` on its side of each edge.
    fn fit_packet(&self, beat: Beat, tick: Tick) -> Tick {
        self.0.iter().fold(tick, |tick, &(edge, first)| {
            if edge.is_after(beat) {
                tick.min(Tick::new(first.get().saturating_sub(1)))
            } else {
                tick.max(first)
            }
        })
    }
}

/// The tick of one of the clip's bounds, or `None` for one that all packets of a file are on the
/// same side of: before beat 0 or farther out than a file reaches.
fn bound(beat: Beat) -> Option<Tick> {
    Tick::from_beat(beat, TICKS_PER_QUARTER).filter(|&tick| tick < FARTHEST_BOUND)
}

/// The first tick that is not before `beat`, one with a [`bound`].
fn first_on_or_past(beat: Beat) -> Tick {
    let near = Tick::from_beat(beat, TICKS_PER_QUARTER).unwrap_or(Tick::new(0));
    if Edge::new(beat).is_after(near.to_beats(TICKS_PER_QUARTER)) {
        Tick::new(near.get() + 1)
    } else {
        near
    }
}

/// Why a clip cannot be written to a MIDI Clip File.
///
/// # Examples
///
/// ```
/// use tutti_midi_effects::{ClipFileError, ClipTimeline, MidiClipConfig, MidiClipError};
/// use tutti_units::Beat;
///
/// let nowhere = MidiClipConfig::new(Beat::new(f64::NAN));
/// let refused = ClipTimeline::default().to_clip(&nowhere).unwrap_err();
/// assert_eq!(refused, ClipFileError::Config(MidiClipError::Start));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum ClipFileError {
    /// The config cannot be played.
    Config(MidiClipError),
    /// A Clip File cannot have the packets.
    File(BuildError),
}

impl fmt::Display for ClipFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Config(_) => "the clip's config cannot be played",
            Self::File(_) => "a MIDI Clip File cannot have the clip's packets",
        })
    }
}

impl Error for ClipFileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Config(error) => Some(error),
            Self::File(error) => Some(error),
        }
    }
}

impl From<MidiClipError> for ClipFileError {
    fn from(error: MidiClipError) -> Self {
        Self::Config(error)
    }
}

impl From<BuildError> for ClipFileError {
    fn from(error: BuildError) -> Self {
        Self::File(error)
    }
}

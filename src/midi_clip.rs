//! [`MidiClipConfig`]: the place a clip has in the song.

use core::error::Error;
use core::fmt;

use tutti_timeline::LoopRegion;
use tutti_units::{Beat, BeatDuration};

/// Where in the song a MIDI clip is: with its notes, a [`ClipTimeline`](crate::ClipTimeline), what
/// a [`ClipPlayer`](crate::ClipPlayer) plays.
///
/// The clip starts on beat [`start`](Self::start) of the song and lasts its
/// [`length`](Self::length). On its first beat it plays its notes from their beat
/// [`content_start`](Self::content_start). So a packet on beat `b` of the notes plays on song beat
/// `start + (b - content_start)`, while that is before the clip's end. A packet at or past the end
/// is not sent. What the notes have before `content_start` is not played, but its settings are
/// chased (see [`ClipPlayer`](crate::ClipPlayer#a-clips-edges)).
///
/// A player goes by frames: a clip has the packets from the frame it starts on to the one before the
/// frame it ends on. So where a clip is split in two, each packet is in one of them.
///
/// # Repeating a part of the notes
///
/// With a [`content_loop`](Self::content_loop) the notes play from
/// [`content_start`](Self::content_start) to the loop's end, and from there the loop again and
/// again until the clip ends. Without a length it repeats without end. What the notes have between
/// `content_start` and the loop's start plays once, and what they have from the loop's end on never
/// plays. The song's own loop is another one, and the two do not touch each other.
///
/// Each time round sounds as if the song had jumped to the loop's start: the notes that sound end,
/// and the settings are those the notes have there. A note longer than what is left of the loop is
/// cut at its end. A packet less than a frame before the loop's end goes out on the frame of the
/// repeat, ahead of it, so every packet of the loop is sent each time. The one exception is a very
/// short loop with much to chase ([`ClipPlayer`](crate::ClipPlayer#a-loop-in-the-notes)).
///
/// One bar that repeats for eight bars, from beat 16:
///
/// ```
/// use tutti_midi_effects::MidiClipConfig;
/// use tutti_midi_effects::tutti_timeline::LoopRegion;
/// use tutti_units::{Beat, BeatDuration};
///
/// let bar = LoopRegion::new(Beat::ZERO, Beat::new(4.0)).unwrap();
/// let clip = MidiClipConfig::new(Beat::new(16.0))
///     .with_content_loop(bar)
///     .with_length(BeatDuration::new(32.0));
/// assert_eq!(clip.check(), Ok(()));
/// ```
///
/// # Changing a clip that plays
///
/// A change that leaves the notes at the position where they are sends nothing: another length, a
/// trim that moves `start` and `content_start` by as much, or a loop's end moved while the position
/// is before it on the first time round. Any other change of the config ends the notes that sound
/// and plays on from the notes the position now has, as a jump of the song does.
///
/// The notes are not part of it, so two clips that trim or split one take are two configs beside
/// one [`ClipTimeline`](crate::ClipTimeline), whose clones share its packets.
///
/// # Examples
///
/// The second bar of a take, placed on beat 16:
///
/// ```
/// use tutti_midi_effects::MidiClipConfig;
/// use tutti_units::{Beat, BeatDuration};
///
/// let clip = MidiClipConfig::new(Beat::new(16.0))
///     .with_content_start(Beat::new(4.0))
///     .with_length(BeatDuration::new(4.0));
/// assert_eq!(clip.check(), Ok(()));
/// ```
///
/// # Saving a clip
///
/// With the `serde` feature the config is saved as its four fields. A [`ClipTimeline`] is not:
/// the saved form of notes is the MIDI Clip File (M2-116).
/// [`ClipTimeline::to_clip`](crate::ClipTimeline::to_clip) makes one, with the config that goes
/// beside it.
///
/// ```
/// # #[cfg(feature = "serde")]
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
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
/// timeline.packets = vec![(Beat::new(0.5), on), (Beat::new(1.5), off)];
/// let notes = ClipTimeline::try_from(&timeline)?;
/// let config = MidiClipConfig::new(Beat::new(16.0)).with_length(BeatDuration::new(4.0));
///
/// // Save: the notes as a Clip File, the config in the app's own format (JSON here).
/// let (clip, saved) = notes.to_clip(&config)?;
/// let bytes = clip.to_bytes();
/// let json = serde_json::to_string(&saved)?;
///
/// // Load.
/// let loaded = ClipTimeline::try_from(&Clip::from_bytes(&bytes)?.timeline())?;
/// assert_eq!(loaded, notes);
/// assert_eq!(serde_json::from_str::<MidiClipConfig>(&json)?, config);
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "serde"))]
/// # fn main() {}
/// ```
///
/// [`ClipTimeline`]: crate::ClipTimeline
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct MidiClipConfig {
    /// The song beat on which the clip starts.
    pub start: Beat,
    /// The beat of the notes that plays on [`start`](Self::start).
    pub content_start: Beat,
    /// How long the clip lasts, or `None` for a clip with no end.
    pub length: Option<BeatDuration>,
    /// The beats of the notes that repeat until the clip ends, or `None` for notes that play once.
    /// It has to end after [`content_start`](Self::content_start), and may start before it.
    pub content_loop: Option<LoopRegion>,
}

impl MidiClipConfig {
    /// The length of the shortest [`content_loop`](Self::content_loop), a 64th of a beat. It bounds
    /// how often one call of a player comes to the loop's end.
    pub const MIN_CONTENT_LOOP: BeatDuration = BeatDuration::new(1.0 / 64.0);

    /// Creates a clip that plays its notes from their beat 0, from song beat `start`, with no
    /// end.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::MidiClipConfig;
    /// use tutti_units::Beat;
    ///
    /// let clip = MidiClipConfig::new(Beat::new(4.0));
    /// assert_eq!((clip.content_start, clip.length), (Beat::ZERO, None));
    /// ```
    #[must_use]
    pub fn new(start: Beat) -> Self {
        Self {
            start,
            content_start: Beat::ZERO,
            length: None,
            content_loop: None,
        }
    }

    /// Sets [`content_start`](Self::content_start).
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::MidiClipConfig;
    /// use tutti_units::Beat;
    ///
    /// let clip = MidiClipConfig::new(Beat::ZERO)
    ///     .with_content_start(Beat::new(1.0));
    /// assert_eq!(clip.content_start, Beat::new(1.0));
    /// ```
    #[must_use]
    pub fn with_content_start(mut self, content_start: Beat) -> Self {
        self.content_start = content_start;
        self
    }

    /// Sets [`length`](Self::length).
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::MidiClipConfig;
    /// use tutti_units::{Beat, BeatDuration};
    ///
    /// let clip = MidiClipConfig::new(Beat::ZERO)
    ///     .with_length(BeatDuration::new(8.0));
    /// assert_eq!(clip.length, Some(BeatDuration::new(8.0)));
    /// ```
    #[must_use]
    pub fn with_length(mut self, length: BeatDuration) -> Self {
        self.length = Some(length);
        self
    }

    /// Sets [`content_loop`](Self::content_loop), the beats of the notes that repeat.
    ///
    /// They repeat until the clip's [`length`](Self::length) is over, and without a length they
    /// repeat without end. See [`MidiClipConfig`](Self#repeating-a-part-of-the-notes).
    ///
    /// # Examples
    ///
    /// An upbeat, and then the bar after it again and again:
    ///
    /// ```
    /// use tutti_midi_effects::MidiClipConfig;
    /// use tutti_midi_effects::tutti_timeline::LoopRegion;
    /// use tutti_units::Beat;
    ///
    /// let bar = LoopRegion::new(Beat::new(1.0), Beat::new(5.0)).unwrap();
    /// let clip = MidiClipConfig::new(Beat::ZERO).with_content_loop(bar);
    /// assert_eq!(clip.content_loop, Some(bar));
    /// ```
    #[must_use]
    pub fn with_content_loop(mut self, content_loop: LoopRegion) -> Self {
        self.content_loop = Some(content_loop);
        self
    }

    /// Takes from `to` each field in which it differs from `from`, and leaves the others as they
    /// are.
    ///
    /// It is for a program that describes its clips and changes them through their controls too:
    /// applying what the description changed keeps what was set beside it. The `set_changes` of the
    /// controls of a `MidiClip` node (`tutti-nodes-midi`) does that in one step, with the notes.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::MidiClipConfig;
    /// use tutti_units::{Beat, BeatDuration};
    ///
    /// let described = MidiClipConfig::new(Beat::ZERO);
    /// let longer = described.with_length(BeatDuration::new(8.0));
    ///
    /// // The clip was moved through its controls.
    /// let mut config = described;
    /// config.start = Beat::new(4.0);
    /// config.apply_changes(&described, &longer);
    /// assert_eq!(config.start, Beat::new(4.0));
    /// assert_eq!(config.length, longer.length);
    /// ```
    pub fn apply_changes(&mut self, from: &Self, to: &Self) {
        // Every field by name, so that a new one does not compile until it is applied here.
        let Self {
            start,
            content_start,
            length,
            content_loop,
        } = to;
        if *start != from.start {
            self.start = *start;
        }
        if *content_start != from.content_start {
            self.content_start = *content_start;
        }
        if *length != from.length {
            self.length = *length;
        }
        if *content_loop != from.content_loop {
            self.content_loop = *content_loop;
        }
    }

    /// Returns whether a clip can be played as this one says.
    ///
    /// A [`ClipPlayer`](crate::ClipPlayer) given one that cannot plays nothing of it.
    ///
    /// # Errors
    ///
    /// Returns [`MidiClipError::Start`] or [`MidiClipError::ContentStart`] for a beat that is not
    /// finite, and [`MidiClipError::Length`] for a length that is not above zero and finite. For a
    /// loop that ends at or before [`content_start`](Self::content_start) it returns
    /// [`MidiClipError::LoopBeforeContent`], and for one shorter than
    /// [`MIN_CONTENT_LOOP`](Self::MIN_CONTENT_LOOP) [`MidiClipError::LoopTooShort`].
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_midi_effects::{MidiClipConfig, MidiClipError};
    /// use tutti_units::{Beat, BeatDuration};
    ///
    /// let clip = MidiClipConfig::new(Beat::ZERO);
    /// let length = BeatDuration::new(0.0);
    /// assert_eq!(
    ///     clip.with_length(length).check(),
    ///     Err(MidiClipError::Length { length })
    /// );
    /// ```
    pub fn check(&self) -> Result<(), MidiClipError> {
        if !self.start.get().is_finite() {
            return Err(MidiClipError::Start);
        }
        if !self.content_start.get().is_finite() {
            return Err(MidiClipError::ContentStart);
        }
        if let Some(length) = self.length
            && !(length.get() > 0.0 && length.get().is_finite())
        {
            return Err(MidiClipError::Length { length });
        }
        if let Some(content_loop) = self.content_loop {
            if content_loop.end() <= self.content_start {
                return Err(MidiClipError::LoopBeforeContent {
                    content_loop,
                    content_start: self.content_start,
                });
            }
            // A loop moved along the notes can be a rounding shorter than it was.
            let rounding = BeatDuration::new(1e-6);
            if content_loop.length() < Self::MIN_CONTENT_LOOP - rounding {
                return Err(MidiClipError::LoopTooShort { content_loop });
            }
        }
        Ok(())
    }
}

/// Why a [`MidiClipConfig`] cannot be played.
///
/// # Examples
///
/// ```
/// use tutti_midi_effects::{MidiClipConfig, MidiClipError};
/// use tutti_units::Beat;
///
/// let clip = MidiClipConfig::new(Beat::new(f64::INFINITY));
/// assert_eq!(clip.check(), Err(MidiClipError::Start));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum MidiClipError {
    /// The start is not a finite beat.
    Start,
    /// The content's start is not a finite beat.
    ContentStart,
    /// The length is not above zero and finite.
    Length {
        /// The length given.
        length: BeatDuration,
    },
    /// The loop ends at or before the beat the content starts at, so nothing would come to it.
    LoopBeforeContent {
        /// The loop given.
        content_loop: LoopRegion,
        /// The beat the content starts at.
        content_start: Beat,
    },
    /// The loop is shorter than [`MidiClipConfig::MIN_CONTENT_LOOP`].
    LoopTooShort {
        /// The loop given.
        content_loop: LoopRegion,
    },
}

impl fmt::Display for MidiClipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start => f.write_str("the start of a clip is a finite beat"),
            Self::ContentStart => f.write_str("the content of a clip starts at a finite beat"),
            Self::Length { length } => write!(f, "a clip cannot be {length:?} long"),
            Self::LoopBeforeContent {
                content_loop,
                content_start,
            } => write!(
                f,
                "the loop of a clip's notes ends on beat {}, not after their start on beat {}",
                content_loop.end().get(),
                content_start.get()
            ),
            Self::LoopTooShort { content_loop } => write!(
                f,
                "the loop of a clip's notes is {} beats long, and the shortest is {}",
                content_loop.length().get(),
                MidiClipConfig::MIN_CONTENT_LOOP.get()
            ),
        }
    }
}

impl Error for MidiClipError {}

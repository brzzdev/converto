use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::Dimensions;

/// What a video file holds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Video {
    /// The index of each attached file that isn't cover art, such as a font for subtitles.
    pub attachments: Vec<usize>,
    pub audio_tracks: Vec<AudioTrack>,
    pub chapters: usize,
    pub cover_art: Vec<CoverArt>,
    pub edits: Edits,
    /// Whether an edit starts partway through the chapters, which leaves one with no length.
    pub has_cut_chapters: bool,
    /// How many tracks hold other data that no player shows, such as a phone's motion.
    pub hidden_tracks: usize,
    pub subtitle_tracks: Vec<SubtitleTrack>,
    /// Details of the whole file, such as where it was filmed.
    pub tags: BTreeMap<String, String>,
    /// How many tracks of every kind were found.
    pub track_count: usize,
    /// How many tracks `ffprobe` found but couldn't name the kind of.
    pub unidentified_tracks: usize,
    pub video_tracks: Vec<VideoTrack>,
}

/// How an editing app changed what the tracks play without encoding them again.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Edits {
    #[default]
    Ordinary,
    /// Some would be lost.
    Special,
    Unreadable,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AudioTrack {
    pub channels: Option<u32>,
    pub codec: Option<String>,
    pub index: usize,
    /// Which speaker each channel is for, such as `5.1`.
    pub layout: Option<String>,
    pub name: Option<String>,
    pub sample_rate: Option<String>,
}

impl AudioTrack {
    /// Whether players use the same speakers for a copy that only has the number of channels.
    #[must_use]
    pub fn has_usual_layout(&self) -> bool {
        const USUAL: [&str; 5] = ["5.1", "5.1(side)", "7.1", "mono", "stereo"];
        self.layout
            .as_deref()
            .is_none_or(|layout| USUAL.contains(&layout))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CoverArt {
    pub codec: Option<String>,
    pub file_name: Option<String>,
    pub index: usize,
    pub media_type: Option<String>,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SubtitleTrack {
    pub codec: Option<String>,
    pub index: usize,
    pub name: Option<String>,
}

/// Anything `ffprobe` doesn't know is left empty.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VideoTrack {
    pub codec: Option<String>,
    /// The size as stored, before any rotation.
    pub dimensions: Option<Dimensions>,
    /// The order of an interlaced picture's two fields, or `progressive`.
    pub field_order: Option<String>,
    /// Whether each picture has others beside it, for transparency or a second eye.
    pub has_layers: bool,
    pub index: usize,
    pub name: Option<String>,
    /// The width of a pixel against its height, unless they're the same.
    pub pixel_shape: Option<String>,
    /// How a player turns or flips the picture.
    pub rotation: Option<Rotation>,
    pub storage: Storage,
}

/// How the pixels of a track or frame are stored.
#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Storage {
    /// How brightness is stored, which differs in HDR.
    pub colour_transfer: Option<String>,
    pub pixel_format: Option<String>,
    /// The types of any further data, such as `DOVI configuration record`.
    pub side_data: BTreeSet<String>,
}

/// The four numbers of a display matrix that turn or flip a picture.
pub type Rotation = [i64; 4];

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct FrameKind {
    pub dimensions: Dimensions,
    pub is_interlaced: bool,
    pub storage: Storage,
}

/// The frames that are shown.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Frames {
    /// Each different kind.
    pub kinds: BTreeSet<FrameKind>,
    /// Nothing if some have no time, as in an AVI.
    pub times: Option<FrameTimes>,
}

/// What reading every packet of a video found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Timeline {
    pub frame_times: FrameTimes,
    /// What an edit hides of each track, by its index.
    pub hidden: BTreeMap<usize, Hidden>,
    /// Those of each track that has any packets, by its index.
    pub spans: BTreeMap<usize, Span>,
    /// This includes any tracks that only came to light partway through.
    pub track_count: usize,
}

impl Timeline {
    /// When the first of the picture and sound starts, in microseconds.
    #[must_use]
    pub fn start(&self, video: &Video) -> i64 {
        video
            .audio_tracks
            .iter()
            .filter_map(|track| self.spans.get(&track.index))
            .fold(self.frame_times.first, |first, span| first.min(span.start))
    }
}

/// The times in a track, in microseconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Span {
    pub end: i64,
    /// When its last packet starts.
    pub last: i64,
    pub start: i64,
}

/// What's in a track but isn't played.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Hidden {
    /// Whether any packets are left out after the first one that's played.
    pub has_later_packets: bool,
    /// Whether the start is left out of sound that a track also waits to play.
    pub is_delayed: bool,
    /// How many whole packets are left out before the first one that's played.
    pub packets_before_start: usize,
    /// How much sound is left out at the start, which can end inside a packet. The unit is the track's
    /// own, which is one sample in anything but an unusual MP4.
    pub samples_before_start: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameTimes {
    /// When the first frame is shown, in microseconds.
    pub first: i64,
    /// From when the first frame is shown to when the last is.
    pub first_to_last: Duration,
    /// How long the last frame is shown for.
    pub last_length: Duration,
    pub longest_gap: Duration,
}

impl FrameTimes {
    /// Takes when each frame is shown and how long for, in microseconds and any order.
    #[must_use]
    pub fn new(mut frames: Vec<(i64, i64)>) -> Self {
        frames.sort_unstable();
        let between = |first: i64, last: i64| Duration::from_micros(last.abs_diff(first));
        let (Some(&(first, _)), Some(&(last, last_length))) = (frames.first(), frames.last())
        else {
            return Self::default();
        };
        Self {
            first,
            first_to_last: between(first, last),
            last_length: between(0, last_length),
            longest_gap: frames
                .windows(2)
                .map(|pair| between(pair[0].0, pair[1].0))
                .max()
                .unwrap_or_default(),
        }
    }
}

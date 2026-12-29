use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::Dimensions;

/// What a video file holds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Video {
    pub audio_tracks: Vec<AudioTrack>,
    pub chapters: usize,
    pub edits: Edits,
    /// Those that are neither audio nor video, and any cover art.
    pub other_tracks: usize,
    /// Details of the whole file, such as where it was filmed.
    pub tags: BTreeMap<String, String>,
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
    pub duration: Option<Duration>,
    pub name: Option<String>,
    pub sample_rate: Option<String>,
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
    pub times: FrameTimes,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameTimes {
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

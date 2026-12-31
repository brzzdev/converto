use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::Dimensions;

/// What a video file holds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Video {
    /// The index of each attached file that isn't cover art, such as a font for subtitles.
    pub attachments: Vec<usize>,
    pub audio_tracks: Vec<AudioTrack>,
    /// The name of each, which is empty if it has none.
    pub chapters: Vec<String>,
    pub cover_art: Vec<CoverArt>,
    pub description: Description,
    /// Whether an edit starts partway through the chapters, which leaves one with no length.
    pub has_cut_chapters: bool,
    /// How many tracks hold other data that no player shows, such as a phone's motion.
    pub hidden_tracks: usize,
    pub subtitle_tracks: Vec<SubtitleTrack>,
    /// Details of the whole file, such as where it was filmed.
    pub tags: BTreeMap<String, String>,
    /// An MKV's own title if one was found, which can differ from the one in its tags. It's empty if
    /// those only have others, and may not be valid UTF-8.
    pub title: Option<Vec<u8>>,
    /// How many tracks of every kind were found.
    pub track_count: usize,
    /// How many tracks `ffprobe` found but couldn't name the kind of.
    pub unidentified_tracks: usize,
    pub video_tracks: Vec<VideoTrack>,
}

impl Video {
    /// The language of each track, in the order that a result has them.
    pub fn languages(&self) -> impl Iterator<Item = &Language> {
        let pictures = self.video_tracks.iter().map(|track| &track.language);
        let sounds = self.audio_tracks.iter().map(|track| &track.language);
        let subtitles = self.subtitle_tracks.iter().map(|track| &track.language);
        pictures.chain(sounds).chain(subtitles)
    }
}

/// Whether a container describes its tracks in a way that a result can keep.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Description {
    Compressed,
    /// Part of it is missing or has the wrong size.
    Damaged,
    /// Parts of the picture have pixels of different shapes.
    DifferentPixelShapes,
    /// An editing app changed what the tracks play without encoding them again, in a way that would
    /// be lost.
    Edited,
    Encrypted,
    /// It's played together with another file, which each finds by an ID.
    Linked,
    #[default]
    Ordinary,
    /// Whole videos follow each other in one file, and `ffmpeg` can miss all but the first.
    SeveralVideos,
    /// It has chapters that `ffmpeg` can't copy as they are.
    UnusualChapters,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Language {
    /// Such as `por`, if it's known.
    pub code: Option<String>,
    /// Such as `pt-BR`, if the container gives that too, or any other label that isn't a code.
    pub in_full: Option<String>,
}

impl Language {
    /// Reads a label that should be a code, but can be another.
    #[must_use]
    pub fn read(label: &[u8]) -> Self {
        let code = read_label(label);
        let in_full = code.clone().filter(|label| !is_code(label));
        Self { code, in_full }
    }

    /// Reads a label in full, unless it only repeats the code.
    pub fn add_in_full(&mut self, label: &[u8]) {
        let label = read_label(label);
        if label.is_some() && label != self.code {
            self.in_full = label;
        }
    }

    /// The code, unless it says nothing or an MP4 couldn't hold it.
    #[must_use]
    pub fn known_code(&self) -> Option<&String> {
        let code = self.code.as_ref();
        code.filter(|code| is_code(code) && *code != "und")
    }
}

/// Reads any label, even one that doesn't follow the rules, such as `pt_BR`.
fn read_label(label: &[u8]) -> Option<String> {
    let end = label.iter().position(|byte| *byte == 0);
    let label = String::from_utf8_lossy(&label[..end.unwrap_or(label.len())]);
    let label = label.trim_end();
    (!label.is_empty()).then(|| label.to_owned())
}

fn is_code(label: &str) -> bool {
    label.len() == 3 && label.bytes().all(|byte| byte.is_ascii_lowercase())
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AudioTrack {
    pub channels: Option<u32>,
    pub codec: Option<String>,
    pub index: usize,
    pub language: Language,
    /// Which speaker each channel is for, such as `5.1`.
    pub layout: Option<String>,
    pub name: Option<String>,
    /// An MP4's own number for it.
    pub number: Option<u32>,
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
    pub language: Language,
    pub name: Option<String>,
    /// An MP4's own number for it.
    pub number: Option<u32>,
}

/// The screen that an HDR video was made on, by the name `ffprobe` gives it.
pub const MASTERING_DISPLAY: &str = "Mastering display metadata";
const LIGHT_LEVELS: &str = "Content light level metadata";
/// The light levels of a whole HDR video and the screen it was made on.
pub const STILL_HDR_DATA: [&str; 2] = [LIGHT_LEVELS, MASTERING_DISPLAY];

/// Anything `ffprobe` doesn't know is left empty.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VideoTrack {
    pub codec: Option<String>,
    /// The size as stored, before any rotation.
    pub dimensions: Option<Dimensions>,
    pub dolby_vision: Option<DolbyVision>,
    /// The order of an interlaced picture's two fields, or `progressive`.
    pub field_order: Option<String>,
    pub index: usize,
    /// Whether the container says so. Some leave it to the picture.
    pub is_transparent: bool,
    pub language: Language,
    /// How long all of it lasts, in microseconds, if the container says. It's counted from when the
    /// first packet is decoded if that's before zero, or else from zero.
    pub length: Option<i64>,
    pub name: Option<String>,
    /// An MP4's own number for it.
    pub number: Option<u32>,
    /// The width of a pixel against its height, unless they're the same.
    pub pixel_shape: Option<String>,
    /// How a player turns or flips the picture.
    pub rotation: Option<Rotation>,
    pub storage: Storage,
}

/// How the pixels of a track or frame are stored, with anything unknown left empty.
#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Storage {
    pub colours: Colours,
    /// The numbers in any [`STILL_HDR_DATA`], such as `34000/50000` for `red_x`.
    pub hdr_details: BTreeMap<String, String>,
    pub pixel_format: Option<String>,
    /// The types of any further data, such as `DOVI configuration record`.
    pub side_data: BTreeSet<String>,
}

impl Storage {
    /// The types of [`STILL_HDR_DATA`] that a copy has to have. `ffprobe` doesn't give an MKV's light
    /// levels if either is 0, which means it isn't known.
    pub fn required_hdr_data(&self) -> impl Iterator<Item = &String> {
        let is_unknown = |name| self.hdr_details.get(name).is_some_and(|level| level == "0");
        let has_light_levels = !is_unknown("max_average") && !is_unknown("max_content");
        self.side_data.iter().filter(move |&data| {
            data == MASTERING_DISPLAY || data == LIGHT_LEVELS && has_light_levels
        })
    }
}

/// How a picture's numbers become colours, with anything unknown left empty.
#[derive(Clone, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Colours {
    pub matrix: Option<String>,
    pub primaries: Option<String>,
    pub range: Option<String>,
    /// How brightness is stored, which differs in HDR.
    pub transfer: Option<String>,
}

impl Colours {
    /// Whether anything known in both descriptions is different.
    #[must_use]
    pub fn disagree_with(&self, other: &Self) -> bool {
        self.clone().or(other.clone()) != other.clone().or(self.clone())
    }

    /// How many of the three labels other than the range are known.
    #[must_use]
    pub fn known_labels(&self) -> usize {
        let labels = [&self.matrix, &self.primaries, &self.transfer];
        labels.into_iter().flatten().count()
    }

    /// Fills in anything unknown from another description.
    #[must_use]
    pub fn or(self, other: Self) -> Self {
        Self {
            matrix: self.matrix.or(other.matrix),
            primaries: self.primaries.or(other.primaries),
            range: self.range.or(other.range),
            transfer: self.transfer.or(other.transfer),
        }
    }
}

/// What each of the two places that can label a video's colours says.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ColourLabels {
    pub container: Colours,
    pub picture: Colours,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DolbyVision {
    /// Which ordinary format it also plays as, such as 1 for HDR10 and 4 for HLG.
    pub compatibility: u32,
    /// Whether each picture has a second one that refines it.
    pub has_second_layer: bool,
    pub profile: u32,
}

/// The four numbers of a display matrix that turn or flip a picture.
pub type Rotation = [i64; 4];

/// The rotation of a picture that isn't turned or flipped.
pub const UPRIGHT: Rotation = [1 << 16, 0, 0, 1 << 16];

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct FrameKind {
    pub dimensions: Dimensions,
    pub is_interlaced: bool,
    /// As for a [`VideoTrack`].
    pub pixel_shape: Option<String>,
    /// As for a [`VideoTrack`], but not every frame repeats it.
    pub rotation: Option<Rotation>,
    pub storage: Storage,
}

/// The frames that are shown.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Frames {
    pub count: u64,
    /// Each different kind.
    pub kinds: BTreeSet<FrameKind>,
    /// Nothing if some have no time, as in an AVI.
    pub times: Option<FrameTimes>,
}

/// What reading every packet of a video found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Timeline {
    /// When the first packet of the picture is decoded, in microseconds.
    pub decoding_start: Option<i64>,
    pub frame_times: FrameTimes,
    /// What an edit hides of each track, by its index.
    pub hidden: BTreeMap<usize, Hidden>,
    /// From when the last frame is decoded to when it's shown, in microseconds, unless others are
    /// decoded after it.
    pub last_frame_delay: Option<i64>,
    /// Those of each track that plays anything other than an empty subtitle, by its index.
    pub spans: BTreeMap<usize, Span>,
    /// The subtitles with any text in each track of an MP4's own kind, by its index.
    pub texts: BTreeMap<usize, Vec<Text>>,
    /// This includes any tracks that only came to light partway through.
    pub track_count: usize,
    /// How many packets in each track aren't empty or hidden but have no known length, by its index.
    pub without_length: BTreeMap<usize, usize>,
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

/// When an MP4's edits play a track, in microseconds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EditTimes {
    pub start: i64,
    /// At the end and before each wait, unless a part goes on for as long as it can.
    pub stops: Vec<i64>,
}

/// A subtitle, with its times in microseconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Text {
    pub end: i64,
    pub size: usize,
    pub start: i64,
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
    pub count: u64,
    /// When the first frame is shown, in microseconds.
    pub first: i64,
    /// From when the first frame is shown to when the last is.
    pub first_to_last: Duration,
    /// How long the last frame is shown for, or zero if that isn't known.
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
            count: u64::try_from(frames.len()).unwrap_or(u64::MAX),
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

    /// Shows the last frame until a time in microseconds.
    #[must_use]
    pub fn lasting_until(self, end: i64) -> Self {
        let from_first =
            Duration::from_micros(end.saturating_sub(self.first).try_into().unwrap_or(0));
        Self {
            last_length: from_first.saturating_sub(self.first_to_last),
            ..self
        }
    }
}

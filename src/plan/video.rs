use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::SkipReason;
use crate::check::{PIXEL_FORMAT, SUBTITLE_TOLERANCE, sound_tolerance};
use crate::cli::VideoFormat;
use crate::scan::{
    AudioTrack, ColourLabels, Colours, Container, Description, Dimensions, DolbyVision, EditTimes,
    FrameKind, Hidden, MASTERING_DISPLAY, STILL_HDR_DATA, Storage, SubtitleTrack, Timeline,
    UPRIGHT, Video, VideoTrack,
};
use crate::tools::ffmpeg::{SDR_TRANSFERS, can_label_apart};

/// 4:2:0 in 8 bits, with either range of brightness, or in 10.
const PIXEL_FORMATS: [&str; 3] = ["yuv420p", "yuv420p10le", "yuvj420p"];
const HDR_TRANSFERS: [&str; 2] = ["arib-std-b67", "smpte2084"];
/// Which part of the picture matters, for a screen of another shape.
const ACTIVE_FORMAT: &str = "Active format description";
const CLOSED_CAPTIONS: &str = "ATSC A53 Part 4 Closed Captions";
/// Dolby Vision that also plays as HDR10 or as HLG.
const DOLBY_VISION_PROFILE: u32 = 8;
const DOLBY_VISION_COMPATIBILITIES: [u32; 2] = [WITH_HDR10, WITH_HLG];
const WITH_HDR10: u32 = 1;
const WITH_HLG: u32 = 4;
const DOLBY_VISION_FRAME_DATA: [&str; 2] = ["Dolby Vision Metadata", "Dolby Vision RPU Data"];
/// How the names of HDR10+ and others with details that change from frame to frame start.
const DYNAMIC_HDR: &str = "HDR Dynamic Metadata";
/// Data that a result has too, or that no player needs to show the whole picture.
const ORDINARY_SIDE_DATA: [&str; 8] = [
    "3x3 displaymatrix",
    "AVPanScan",
    "Ambient viewing environment",
    "CPB properties",
    "DOVI configuration record",
    "GOP timecode",
    "H.26[45] User Data Unregistered SEI message",
    "SMPTE 12-1 timecode",
];

/// The audio that Apple's players play from an MP4. `ffmpeg` copies more into one without an error.
const MP4_AUDIO: [&str; 10] = [
    "aac",
    "ac3",
    "alac",
    "eac3",
    "flac",
    "opus",
    "pcm_s16be",
    "pcm_s16le",
    "pcm_s24be",
    "pcm_s24le",
];
const MP4_COVER_ART: [&str; 3] = ["bmp", "mjpeg", "png"];
/// Leaves out DVD subtitles, which lose their colours and some of their pictures in an MP4.
const MP4_SUBTITLES: [&str; 2] = ["mov_text", TTML];
/// Subtitles that say inside their text when they're shown.
const TTML: &str = "ttml";

const MKV_AUDIO: [&str; 35] = [
    "aac",
    "ac3",
    "adpcm_ima_wav",
    "adpcm_ms",
    "alac",
    "amr_nb",
    "amr_wb",
    "dts",
    "eac3",
    "flac",
    "mlp",
    "mp1",
    "mp2",
    "mp3",
    "opus",
    "pcm_alaw",
    "pcm_f32le",
    "pcm_f64le",
    "pcm_mulaw",
    "pcm_s16be",
    "pcm_s16le",
    "pcm_s24be",
    "pcm_s24le",
    "pcm_s32be",
    "pcm_s32le",
    "pcm_u8",
    "truehd",
    "tta",
    "vorbis",
    "wavpack",
    "wmalossless",
    "wmapro",
    "wmav1",
    "wmav2",
    "wmavoice",
];
const MKV_COVER_ART: [&str; 4] = ["gif", "mjpeg", "png", "tiff"];
const MKV_SUBTITLES: [&str; 8] = [
    "arib_caption",
    "ass",
    "dvb_subtitle",
    "dvd_subtitle",
    "hdmv_pgs_subtitle",
    "hdmv_text_subtitle",
    "subrip",
    "webvtt",
];

/// How many samples of silence encoders add to the start of each kind of audio, which an edit then
/// hides. Any other number means that someone trimmed the sound.
const ENCODER_PADDING: [(&str, &[u64]); 6] = [
    ("aac", &[1024, 2048, 2112]),
    ("ac3", &[256]),
    ("eac3", &[256]),
    ("mp2", &[481]),
    // An MP4 can call MP2 this too.
    ("mp3", &[481, 1105]),
    ("opus", &[312]),
];

/// The containers that a result can be in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResultContainer {
    Mkv,
    Mp4,
}

impl ResultContainer {
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mkv => "mkv",
            Self::Mp4 => "mp4",
        }
    }
}

impl From<ResultContainer> for Container {
    fn from(container: ResultContainer) -> Self {
        match container {
            ResultContainer::Mkv => Self::Matroska,
            ResultContainer::Mp4 => Self::Mp4,
        }
    }
}

/// Finds a container for a result that keeps everything in a video.
pub fn accept(
    video: &Video,
    container: Container,
    format: VideoFormat,
) -> Result<ResultContainer, SkipReason> {
    match video.description {
        Description::Compressed => return Err(SkipReason::CompressedDescription),
        Description::Damaged => return Err(SkipReason::Damaged),
        Description::DifferentPixelShapes => return Err(SkipReason::PictureShapeChanges),
        Description::Edited => return Err(SkipReason::Edited),
        Description::Encrypted => return Err(SkipReason::Encrypted),
        Description::Linked => return Err(SkipReason::Linked),
        Description::Ordinary => {}
        Description::SeveralVideos => return Err(SkipReason::SeveralVideos),
        Description::UnusualChapters => return Err(SkipReason::UnusualChapters),
    }
    let track = match &video.video_tracks[..] {
        [] => return Err(SkipReason::NoVideoTrack),
        [track] => track,
        _ => return Err(SkipReason::SeveralVideoTracks),
    };
    accept_picture(track, format)?;
    if video.unidentified_tracks > 0 {
        return Err(SkipReason::UnidentifiedTrack);
    }
    if video.has_cut_chapters {
        return Err(SkipReason::HiddenByEdit);
    }
    // `ffprobe` leaves out the region, and the whole language if it's Chinese.
    let mut found = BTreeSet::new();
    let mut codes = video.audio_tracks.iter().map(|track| &track.language.code);
    if container == Container::Asf && !codes.all(|code| found.insert(code)) {
        return Err(SkipReason::SimilarLanguages);
    }
    let result = choose_container(video, container)?;
    let loses_speakers = |track: &AudioTrack| {
        // Other audio says which speakers it's for itself, and an MP4 only says it for several.
        let is_uncompressed = track
            .codec
            .as_deref()
            .is_some_and(|codec| codec.starts_with("pcm_"));
        let is_said_by_container = result == ResultContainer::Mp4 && track.channels > Some(1);
        is_uncompressed && !is_said_by_container && !track.has_usual_layout()
    };
    if video.audio_tracks.iter().any(loses_speakers) {
        return Err(SkipReason::UnusualSpeakers);
    }
    Ok(result)
}

/// Whether every track was found before a video was read to its end, and would play the same if
/// it's copied.
pub fn accept_timeline(
    video: &Video,
    timeline: &Timeline,
    original: Container,
    result: ResultContainer,
) -> Result<(), SkipReason> {
    if timeline.track_count > video.track_count {
        return Err(SkipReason::UnidentifiedTrack);
    }
    let hidden = |index: usize| timeline.hidden.get(&index).copied().unwrap_or_default();
    let is_sound_kept = |track: &AudioTrack| {
        let hidden = hidden(track.index);
        // Only an MP4 can leave out the start again. Nothing can leave out a later part. In another
        // original, what's left out belongs to the codec, which any result leaves out too.
        let keeps_start =
            original != Container::Mp4 || (result == ResultContainer::Mp4 && !hidden.is_delayed);
        let padding = ENCODER_PADDING
            .iter()
            .find(|(codec, _)| track.codec.as_deref() == Some(codec))
            .map_or(&[][..], |(_, samples)| samples);
        let is_only_padding = match hidden.samples_before_start {
            0 => hidden.packets_before_start == 0,
            samples => padding.contains(&samples),
        };
        !hidden.has_later_packets && (keeps_start || is_only_padding)
    };
    // `ffmpeg` leaves out the whole of a subtitle that an edit starts partway through.
    let are_subtitles_kept = |track: &SubtitleTrack| hidden(track.index) == Hidden::default();
    if !video.audio_tracks.iter().all(is_sound_kept)
        || !video.subtitle_tracks.iter().all(are_subtitles_kept)
    {
        return Err(SkipReason::HiddenByEdit);
    }
    let has_own_times = |track: &SubtitleTrack| track.codec.as_deref() == Some(TTML);
    if video.subtitle_tracks.iter().any(has_own_times)
        && Duration::from_micros(moved_by(video, timeline).unsigned_abs()) > SUBTITLE_TOLERANCE
    {
        return Err(SkipReason::SubtitleTimes);
    }
    // Some versions of `ffmpeg` can't read this from every MP4, such as one in fragments, and a copy
    // would then show the subtitles for no time at all. An MKV can leave it out on purpose.
    let has_no_length = |track: &SubtitleTrack| timeline.without_length.contains_key(&track.index);
    if result == ResultContainer::Mp4 && video.subtitle_tracks.iter().any(has_no_length) {
        return Err(SkipReason::SubtitleLength);
    }
    Ok(())
}

/// Whether everything plays only when its edits say. `ffmpeg` can't follow some of them, and shows the
/// whole of a subtitle that one stops partway through.
pub fn accept_edits(
    video: &Video,
    timeline: &Timeline,
    edit_times: &BTreeMap<u32, Vec<EditTimes>>,
) -> Result<(), SkipReason> {
    let edits = |number: Option<u32>| {
        let edits = number.and_then(|number| edit_times.get(&number));
        edits.into_iter().flatten()
    };
    let gap = |from: i64, to: i64| {
        Duration::from_micros(u64::try_from(to.saturating_sub(from)).unwrap_or(0))
    };
    let frames = &timeline.frame_times;
    let last_frame = i64::try_from(frames.first_to_last.as_micros()).unwrap_or(i64::MAX);
    let last_frame = frames.first.saturating_add(last_frame);
    let pictures = video.video_tracks.iter();
    let pictures = pictures.map(|track| (track.number, frames.first, last_frame, Duration::ZERO));
    let sounds = video.audio_tracks.iter().map(|track| {
        let padding = sound_tolerance(track).unwrap_or_default();
        (track.number, track.index, padding)
    });
    let subtitles = video.subtitle_tracks.iter();
    let subtitles = subtitles.map(|track| (track.number, track.index, Duration::ZERO));
    let copied = sounds
        .chain(subtitles)
        .filter_map(|(number, index, padding)| {
            let span = timeline.spans.get(&index)?;
            Some((number, span.start, span.last, padding))
        });
    let is_outside = |(number, first, last, padding): (_, _, _, Duration)| {
        edits(number).any(|EditTimes { start, stops }| {
            let is_late = |&stop| last >= stop && gap(stop, last) >= padding;
            gap(first, *start) > padding.max(SUBTITLE_TOLERANCE)
                || stops.last().is_some_and(is_late)
        })
    };
    if pictures.chain(copied).any(is_outside) {
        return Err(SkipReason::Edited);
    }
    let is_cut = |track: &SubtitleTrack| {
        let texts = timeline.texts.get(&track.index).into_iter().flatten();
        let whole = timeline.spans.get(&track.index);
        let mut shown = texts
            .map(|text| (text.start, text.end))
            .chain(whole.map(|span| (span.last, span.end)));
        shown.any(|(start, end)| {
            let is_cut_by = |&stop| start < stop && gap(stop, end) > SUBTITLE_TOLERANCE;
            edits(track.number).any(|edits| edits.stops.iter().any(is_cut_by))
        })
    };
    if video.subtitle_tracks.iter().any(is_cut) {
        return Err(SkipReason::HiddenByEdit);
    }
    Ok(())
}

/// How much earlier everything is in a result, in microseconds. `ffmpeg` moves whatever starts first
/// to zero, but only counts subtitles that start less than a second before the picture and sound.
fn moved_by(video: &Video, timeline: &Timeline) -> i64 {
    const LONGEST_LEAD: i64 = 1_000_000;

    let start = timeline.start(video);
    video
        .subtitle_tracks
        .iter()
        .filter_map(|track| timeline.spans.get(&track.index))
        .map(|span| span.start)
        .min()
        .filter(|subtitles| (1..LONGEST_LEAD).contains(&start.saturating_sub(*subtitles)))
        .unwrap_or(start)
}

/// Whether a result can keep every kind of frame that a track has, given how its container
/// describes them.
pub fn accept_frames(
    track: &VideoTrack,
    kinds: &BTreeSet<FrameKind>,
    container: &Storage,
    format: VideoFormat,
) -> Result<(), SkipReason> {
    if kinds.is_empty() {
        return Err(SkipReason::UndecodableVideo);
    }
    for kind in kinds {
        accept_storage(&kind.storage, track.dolby_vision)?;
        if kind.is_interlaced {
            return Err(SkipReason::Interlaced);
        }
        if Some(kind.dimensions) != track.dimensions {
            return Err(SkipReason::PictureSizeChanges);
        }
    }
    let pixel_shapes: BTreeSet<_> = kinds.iter().map(|kind| &kind.pixel_shape).collect();
    let track_rotation = track.rotation.unwrap_or(UPRIGHT);
    let mut rotations = kinds.iter().filter_map(|kind| kind.rotation);
    if pixel_shapes.len() > 1 || rotations.any(|rotation| rotation != track_rotation) {
        return Err(SkipReason::PictureShapeChanges);
    }
    let plays_as_hdr10 = track
        .dolby_vision
        .is_some_and(|dolby_vision| dolby_vision.compatibility == WITH_HDR10);
    let has_screen = kinds
        .iter()
        .any(|kind| kind.storage.side_data.contains(MASTERING_DISPLAY));
    if plays_as_hdr10 && !has_screen && format == VideoFormat::H265 {
        return Err(SkipReason::DolbyVisionForH265);
    }
    accept_changes(track, kinds, container)
}

/// Whether a video's colours and HDR details can be described once for the whole of it.
fn accept_changes(
    track: &VideoTrack,
    kinds: &BTreeSet<FrameKind>,
    container: &Storage,
) -> Result<(), SkipReason> {
    let colours: BTreeSet<_> = kinds.iter().map(|kind| &kind.storage.colours).collect();
    let have_other_colours = colours.iter().any(|&colours| {
        (is_hdr(colours) || is_hdr(&container.colours)) && colours.disagree_with(&container.colours)
    });
    // Not every frame repeats the details in H.264.
    let mut details = BTreeMap::new();
    let have_other_details = kinds
        .iter()
        .flat_map(|kind| &kind.storage.hdr_details)
        .chain(&container.hdr_details)
        .any(|(name, value)| !are_close(name, details.entry(name).or_insert(value), value));
    let has_hdr_details = |storage: &Storage| {
        let mut types = STILL_HDR_DATA.into_iter();
        types.any(|data| storage.side_data.contains(data))
    };
    let only_lack_labels = || {
        are_bt709_or_unlabelled(&colours, &container.colours)
            && track.dolby_vision.is_none()
            && !has_hdr_details(container)
            && kinds.iter().all(|kind| {
                looks_like_bt709_without_a_label(kind.dimensions) && !has_hdr_details(&kind.storage)
            })
    };
    if colours.len() > 1 && !only_lack_labels() || have_other_colours || have_other_details {
        return Err(SkipReason::ColoursDiffer);
    }
    Ok(())
}

fn is_hdr(colours: &Colours) -> bool {
    let transfer = colours.transfer.as_deref();
    transfer.is_some_and(|transfer| HDR_TRANSFERS.contains(&transfer))
}

/// How a result labels its colours, so that it looks the same in Apple's software, which goes by the
/// container for all but the range, and in `ffmpeg`, which goes by the picture.
pub fn colour_labels(
    codec: Option<&str>,
    kinds: &BTreeSet<FrameKind>,
    container: &Colours,
    original_container: Container,
    result_container: ResultContainer,
) -> Result<ColourLabels, SkipReason> {
    let mut ranges = kinds.iter().map(|kind| &kind.storage.colours.range);
    // `ffmpeg` goes by a range that only the container gives, but Apple's software doesn't.
    if container.range.as_deref() == Some("pc") && ranges.any(Option::is_none) {
        return Err(SkipReason::ColoursDiffer);
    }
    let picture = kinds
        .iter()
        .map(|kind| kind.storage.colours.clone())
        .fold(Colours::default(), Colours::or);
    if is_hdr(&picture) || is_hdr(container) {
        // The two agree, so each fills the other's gaps.
        let both = picture.or(container.clone());
        return Ok(ColourLabels {
            container: both.clone(),
            picture: both,
        });
    }
    let has_10_bits = kinds
        .iter()
        .any(|kind| kind.storage.pixel_format.as_deref() == Some(PIXEL_FORMAT));
    // macOS treats the other originals as it does the result.
    let is_guessed_differently = match codec {
        Some("h264" | "mjpeg") => true,
        Some("av1" | "hevc") => !has_10_bits,
        _ => false,
    };
    let mut in_container = if container.known_labels() == 0
        && codec == Some("mjpeg")
        && result_container == ResultContainer::Mp4
        && let Some(kind) = kinds.first()
    {
        let primaries = primaries_assumed_for_motion_jpeg(original_container, kind.dimensions);
        Colours {
            matrix: Some("smpte170m".to_owned()),
            primaries: Some(primaries.to_owned()),
            range: picture.range.clone(),
            transfer: Some("smpte170m".to_owned()),
        }
    } else if container.known_labels() == 0 {
        // Players guess what a label leaves out, so any gaps stay.
        picture.clone()
    } else {
        Colours {
            range: picture.range.clone(),
            ..container.clone()
        }
    };
    if in_container.matrix.is_none()
        && is_guessed_differently
        && result_container == ResultContainer::Mp4
    {
        in_container.matrix = assumed_matrix(&in_container);
    }
    let labels = ColourLabels {
        container: in_container,
        picture,
    };
    if labels.container != labels.picture && !can_label_apart(&labels) {
        return Err(SkipReason::ColoursDiffer);
    }
    Ok(labels)
}

/// The matrix that macOS assumes for a video that only names its other colours, unless it's in 10-bit
/// H.265 or AV1, where it can assume another.
fn assumed_matrix(colours: &Colours) -> Option<String> {
    let primaries = colours.primaries.as_deref()?;
    let is_bt709 = primaries == "bt709"
        && matches!(
            colours.transfer.as_deref(),
            None | Some("bt2020-10" | "bt2020-12" | "bt709" | "smpte170m")
        );
    Some(if is_bt709 { "bt709" } else { "smpte170m" }.to_owned())
}

/// The primaries that macOS assumes for a Motion JPEG video that names no colours. The rest is always
/// BT.601's.
fn primaries_assumed_for_motion_jpeg(container: Container, size: Dimensions) -> &'static str {
    const PAL: Dimensions = Dimensions {
        height: 576,
        width: 704,
    };

    if container != Container::Avi {
        return "smpte170m";
    }
    if size == PAL {
        return "bt470bg";
    }
    if size.height > PAL.height || size.width > PAL.width {
        return "bt709";
    }
    "smpte170m"
}

/// Whether players show a picture of this size as BT.709 if it doesn't say what its colours are.
fn looks_like_bt709_without_a_label(Dimensions { height, width }: Dimensions) -> bool {
    const SMALLEST_AS_BT709: u32 = 720;
    const SMALLEST_AS_BT2020: u32 = 3840;
    const FEWEST_PIXELS_AS_BT2020: u64 = 3840 * 1634;

    height.min(width) >= SMALLEST_AS_BT709
        && height.max(width) < SMALLEST_AS_BT2020
        && u64::from(height) * u64::from(width) < FEWEST_PIXELS_AS_BT2020
}

/// Whether each description is of BT.709 in full or doesn't say, and nothing contradicts that.
fn are_bt709_or_unlabelled(colours: &BTreeSet<&Colours>, container: &Colours) -> bool {
    let [unlabelled, bt709] = [None, Some("bt709")].map(|label| Colours {
        matrix: label.map(str::to_owned),
        primaries: label.map(str::to_owned),
        range: Some("tv".to_owned()),
        transfer: label.map(str::to_owned),
    });
    let is_either = |&colours: &&Colours| {
        // A range that isn't given is this one too.
        let colours = colours.clone().or(unlabelled.clone());
        colours == bt709 || colours == unlabelled
    };
    !container.disagree_with(&bt709) && colours.iter().all(is_either)
}

/// Whether two numbers such as `34000/50000` differ by no more than AV1 rounds them. All but the
/// brightest are finer in H.265, so that never hides a change.
fn are_close(name: &str, one: &str, other: &str) -> bool {
    let tolerance = match name {
        "max_luminance" => 1.0 / 256.0,
        "min_luminance" => 1.0 / 16384.0,
        _ => 1.0 / 65536.0,
    };
    let number = |text: &str| {
        let (top, bottom) = text.split_once('/').unwrap_or((text, "1"));
        Some(top.parse::<f64>().ok()? / bottom.parse::<f64>().ok()?)
    };
    number(one)
        .zip(number(other))
        .is_some_and(|(one, other)| (one - other).abs() <= tolerance)
}

fn accept_picture(track: &VideoTrack, format: VideoFormat) -> Result<(), SkipReason> {
    let (Some(_), Some(dimensions)) = (&track.codec, track.dimensions) else {
        return Err(SkipReason::UndecodableVideo);
    };
    if track.dolby_vision.is_some_and(|dolby_vision| {
        dolby_vision.profile != DOLBY_VISION_PROFILE
            || dolby_vision.has_second_layer
            || !DOLBY_VISION_COMPATIBILITIES.contains(&dolby_vision.compatibility)
    }) {
        return Err(SkipReason::DolbyVision);
    }
    if track.is_transparent {
        return Err(SkipReason::SpecialPicture);
    }
    accept_storage(&track.storage, track.dolby_vision)?;
    if track
        .field_order
        .as_deref()
        .is_some_and(|order| order != "progressive")
    {
        return Err(SkipReason::Interlaced);
    }
    let is_odd = dimensions.height % 2 == 1 || dimensions.width % 2 == 1;
    if is_odd && format == VideoFormat::H265 {
        return Err(SkipReason::OddSizeForH265);
    }
    Ok(())
}

fn accept_storage(storage: &Storage, dolby_vision: Option<DolbyVision>) -> Result<(), SkipReason> {
    let Some(pixel_format) = &storage.pixel_format else {
        return Err(SkipReason::UndecodableVideo);
    };
    let has = |kind: &str| storage.side_data.contains(kind);
    if storage
        .side_data
        .iter()
        .any(|data| data.starts_with(DYNAMIC_HDR))
    {
        return Err(SkipReason::DynamicHdr);
    }
    // Without its description in the container, `ffmpeg` drops the data.
    if DOLBY_VISION_FRAME_DATA.into_iter().any(has) && dolby_vision.is_none() {
        return Err(SkipReason::DolbyVision);
    }
    if has(CLOSED_CAPTIONS) {
        return Err(SkipReason::ClosedCaptions);
    }
    if has(ACTIVE_FORMAT) {
        return Err(SkipReason::ActiveFormat);
    }
    let has_special_transfer = storage.colours.transfer.as_deref().is_some_and(|transfer| {
        !HDR_TRANSFERS.contains(&transfer)
            && !SDR_TRANSFERS.iter().any(|(name, _)| *name == transfer)
    });
    let is_kept = |data: &str| {
        DOLBY_VISION_FRAME_DATA.contains(&data)
            || ORDINARY_SIDE_DATA.contains(&data)
            || STILL_HDR_DATA.contains(&data)
    };
    let is_transparent = pixel_format.starts_with("yuva");
    if is_transparent || has_special_transfer || !storage.side_data.iter().all(|data| is_kept(data))
    {
        return Err(SkipReason::SpecialPicture);
    }
    if !PIXEL_FORMATS.contains(&pixel_format.as_str()) {
        return Err(SkipReason::PixelFormat);
    }
    Ok(())
}

fn choose_container(video: &Video, original: Container) -> Result<ResultContainer, SkipReason> {
    let audio = || video.audio_tracks.iter().map(|track| &track.codec);
    let cover_art = || video.cover_art.iter().map(|cover| &cover.codec);
    let subtitles = || video.subtitle_tracks.iter().map(|track| &track.codec);

    if original != Container::Matroska
        && are_among(audio(), &MP4_AUDIO)
        && are_among(cover_art(), &MP4_COVER_ART)
        && are_among(subtitles(), &MP4_SUBTITLES)
        && video.attachments.is_empty()
    {
        return Ok(ResultContainer::Mp4);
    }
    if !are_among(audio(), &MKV_AUDIO) {
        return Err(SkipReason::AudioFormat);
    }
    if !are_among(subtitles(), &MKV_SUBTITLES) {
        return Err(SkipReason::SubtitleFormat);
    }
    if !are_among(cover_art(), &MKV_COVER_ART) {
        return Err(SkipReason::CoverArtFormat);
    }
    Ok(ResultContainer::Mkv)
}

fn are_among<'a>(mut codecs: impl Iterator<Item = &'a Option<String>>, accepted: &[&str]) -> bool {
    codecs.all(|codec| {
        codec
            .as_deref()
            .is_some_and(|codec| accepted.contains(&codec))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(numbers: [(&str, &str); 4]) -> Storage {
        Storage {
            hdr_details: numbers
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into(),
            pixel_format: Some("yuv420p10le".to_owned()),
            ..Storage::default()
        }
    }

    #[test]
    fn sound_that_an_edit_hides_never_comes_back() {
        let accepts = |codec: &str, result, hidden| {
            let video = Video {
                audio_tracks: vec![AudioTrack {
                    codec: Some(codec.to_owned()),
                    ..AudioTrack::default()
                }],
                ..Video::default()
            };
            let timeline = Timeline {
                hidden: [(0, hidden)].into(),
                ..Timeline::default()
            };
            accept_timeline(&video, &timeline, Container::Mp4, result).is_ok()
        };
        let start = |packets_before_start, samples_before_start| Hidden {
            packets_before_start,
            samples_before_start,
            ..Hidden::default()
        };
        let later = Hidden {
            has_later_packets: true,
            ..Hidden::default()
        };

        assert!(accepts("aac", ResultContainer::Mkv, start(2, 2112)));
        assert!(!accepts("aac", ResultContainer::Mkv, start(11, 11_344)));
        assert!(!accepts("mp3", ResultContainer::Mkv, start(1, 2075)));
        assert!(!accepts("aac", ResultContainer::Mkv, start(1, 0)));
        assert!(!accepts("pcm_s16le", ResultContainer::Mkv, start(1, 1024)));
        assert!(!accepts("pcm_s16le", ResultContainer::Mkv, start(0, 800)));
        assert!(accepts("pcm_s16le", ResultContainer::Mp4, start(0, 800)));
        assert!(!accepts("aac", ResultContainer::Mp4, later));
    }

    #[test]
    fn frames_without_a_label_only_count_as_bt709_where_players_agree() {
        let storage = |label: &str, range: &str| {
            let known = |value: &str| (!value.is_empty()).then(|| value.to_owned());
            Storage {
                colours: Colours {
                    matrix: known(label),
                    primaries: known(label),
                    range: known(range),
                    transfer: known(label),
                },
                pixel_format: known("yuv420p"),
                ..Storage::default()
            }
        };
        let accepts = |[width, height]: [u32; 2], frames: &[&Storage], container: &Storage| {
            let dimensions = Dimensions { height, width };
            let track = VideoTrack {
                dimensions: Some(dimensions),
                ..VideoTrack::default()
            };
            let kind = |storage: &&Storage| FrameKind {
                dimensions,
                is_interlaced: false,
                pixel_shape: None,
                rotation: None,
                storage: (*storage).clone(),
            };
            let kinds = frames.iter().map(kind).collect();
            accept_frames(&track, &kinds, container, VideoFormat::H265).is_ok()
        };
        let unlabelled = &storage("", "");
        let bt709 = &storage("bt709", "tv");
        let bt601 = &storage("smpte170m", "tv");
        let hd = [1920, 1080];

        for size in [hd, [1080, 1920], [720, 720], [3839, 1600]] {
            assert!(accepts(size, &[unlabelled, bt709], unlabelled), "{size:?}");
        }
        for size in [
            [640, 480],
            [1280, 718],
            [718, 1280],
            [3840, 1600],
            [1600, 3840],
            [2560, 2560],
        ] {
            assert!(!accepts(size, &[unlabelled, bt709], unlabelled), "{size:?}");
        }
        let mut hdr = storage("bt2020", "tv");
        hdr.colours.transfer = Some("smpte2084".to_owned());
        let mut partly_labelled = bt709.clone();
        partly_labelled.colours.primaries = None;
        let mut with_hdr_details = bt709.clone();
        // `ffprobe` leaves out numbers that make no sense.
        with_hdr_details.side_data = [MASTERING_DISPLAY.to_owned()].into();
        for frames in [
            &[unlabelled, bt601][..],
            &[bt601, bt709],
            &[unlabelled, &hdr],
            &[unlabelled, &with_hdr_details],
            &[unlabelled, &storage("bt709", "pc")],
            &[&storage("", "pc"), bt709],
            &[&partly_labelled, bt709],
        ] {
            assert!(!accepts(hd, frames, unlabelled), "{frames:?}");
        }
        assert!(!accepts(hd, &[unlabelled, bt709], bt601));
    }

    #[test]
    fn a_label_with_gaps_looks_the_same_in_the_result() {
        let colours = |[primaries, transfer, matrix]: [&str; 3]| {
            let known = |value: &str| (!value.is_empty()).then(|| value.to_owned());
            Colours {
                matrix: known(matrix),
                primaries: known(primaries),
                range: None,
                transfer: known(transfer),
            }
        };
        let in_result = |container, picture, (codec, pixel_format): (&str, &str)| {
            let kind = FrameKind {
                dimensions: Dimensions {
                    height: 480,
                    width: 640,
                },
                is_interlaced: false,
                pixel_shape: None,
                rotation: None,
                storage: Storage {
                    colours: colours(picture),
                    pixel_format: Some(pixel_format.to_owned()),
                    ..Storage::default()
                },
            };
            let labels = colour_labels(
                Some(codec),
                &[kind].into(),
                &colours(container),
                Container::Mp4,
                ResultContainer::Mp4,
            );
            labels.map(|labels| (labels.container, labels.picture))
        };
        let bt601 = ["smpte170m"; 3];
        let bt709 = ["bt709"; 3];
        let hdr = ["bt2020", "smpte2084", "bt2020nc"];
        let pal = ["bt470bg", "bt709", ""];
        let only_matrix = ["", "", "bt470bg"];
        let in_8_bits = ("hevc", "yuv420p");
        let in_10_bits = ("hevc", "yuv420p10le");
        let mpeg4 = ("mpeg4", "yuv420p");

        for (container, picture, storage, expected) in [
            (["bt709", "bt709", ""], bt601, in_8_bits, bt709),
            (pal, bt709, in_8_bits, ["bt470bg", "bt709", "smpte170m"]),
            (pal, bt709, in_10_bits, pal),
            (pal, bt709, mpeg4, pal),
            (only_matrix, bt601, in_8_bits, only_matrix),
            (bt709, ["smpte170m", "smpte170m", ""], in_8_bits, bt709),
            (bt709, [""; 3], in_8_bits, bt709),
            ([""; 3], bt601, in_8_bits, bt601),
            ([""; 3], pal, in_8_bits, ["bt470bg", "bt709", "smpte170m"]),
            (["", "smpte2084", "bt2020nc"], hdr, in_10_bits, hdr),
        ] {
            let expected = (colours(expected), colours(picture));
            let labels = in_result(container, picture, storage);
            assert_eq!(labels, Ok(expected), "{container:?} {storage:?}");
        }
        // `ffmpeg` can't give this to an encoder.
        let unusual = ["bt709", "bt709", "ycgco"];
        let labels = in_result(unusual, bt709, in_8_bits);
        assert_eq!(labels, Err(SkipReason::ColoursDiffer));
    }

    #[test]
    fn hdr_details_that_av1_rounded_are_the_same() {
        let dimensions = Dimensions {
            height: 1080,
            width: 1920,
        };
        let track = VideoTrack {
            dimensions: Some(dimensions),
            ..VideoTrack::default()
        };
        // As `ffprobe` gives them for one AV1 video.
        let kinds = [FrameKind {
            dimensions,
            is_interlaced: false,
            pixel_shape: None,
            rotation: None,
            storage: details([
                ("red_x", "44564/65536"),
                ("min_luminance", "82/16384"),
                ("max_luminance", "256000/256"),
                ("max_content", "1000"),
            ]),
        }]
        .into();
        let mut container = details([
            ("red_x", "34000/50000"),
            ("min_luminance", "50/10000"),
            ("max_luminance", "10000000/10000"),
            ("max_content", "1000"),
        ]);
        let format = VideoFormat::H265;
        assert!(accept_frames(&track, &kinds, &container, format).is_ok());

        let least_change = ("min_luminance".to_owned(), "51/10000".to_owned());
        container.hdr_details.extend([least_change]);
        assert!(accept_frames(&track, &kinds, &container, format).is_err());
    }
}

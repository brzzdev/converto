use std::collections::BTreeSet;

use super::SkipReason;
use crate::cli::VideoFormat;
use crate::scan::{
    AudioTrack, Container, Edits, FrameKind, Hidden, Storage, SubtitleTrack, Timeline, Video,
    VideoTrack,
};

/// 8-bit 4:2:0, with either range of brightness.
const PIXEL_FORMATS: [&str; 2] = ["yuv420p", "yuvj420p"];
const HDR_TRANSFERS: [&str; 2] = ["arib-std-b67", "smpte2084"];
const SDR_TRANSFERS: [&str; 9] = [
    "bt2020-10",
    "bt2020-12",
    "bt470bg",
    "bt470m",
    "bt709",
    "iec61966-2-1",
    "iec61966-2-4",
    "smpte170m",
    "smpte240m",
];
const CLOSED_CAPTIONS: &str = "ATSC A53 Part 4 Closed Captions";
const DOLBY_VISION: &str = "DOVI configuration record";
const HDR_SIDE_DATA: [&str; 2] = ["Content light level metadata", "Mastering display metadata"];
/// Data that a result has too, or that no player needs to show the whole picture.
const ORDINARY_SIDE_DATA: [&str; 6] = [
    "3x3 displaymatrix",
    "AVPanScan",
    "CPB properties",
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
const MP4_SUBTITLES: [&str; 2] = ["mov_text", "ttml"];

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
    match video.edits {
        Edits::Ordinary => Ok(result),
        Edits::Special => Err(SkipReason::Edited),
        Edits::Unreadable => Err(SkipReason::CompressedDescription),
    }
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
    Ok(())
}

/// Whether a result can keep every kind of frame that a track has.
pub fn accept_frames(track: &VideoTrack, kinds: &BTreeSet<FrameKind>) -> Result<(), SkipReason> {
    if kinds.is_empty() {
        return Err(SkipReason::UndecodableVideo);
    }
    for kind in kinds {
        accept_storage(&kind.storage)?;
        if kind.is_interlaced {
            return Err(SkipReason::Interlaced);
        }
        if Some(kind.dimensions) != track.dimensions {
            return Err(SkipReason::PictureSizeChanges);
        }
    }
    Ok(())
}

fn accept_picture(track: &VideoTrack, format: VideoFormat) -> Result<(), SkipReason> {
    let (Some(_), Some(dimensions)) = (&track.codec, track.dimensions) else {
        return Err(SkipReason::UndecodableVideo);
    };
    accept_storage(&track.storage)?;
    if track.has_layers {
        return Err(SkipReason::SpecialPicture);
    }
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

fn accept_storage(storage: &Storage) -> Result<(), SkipReason> {
    let Some(pixel_format) = &storage.pixel_format else {
        return Err(SkipReason::UndecodableVideo);
    };
    let has = |kind: &str| storage.side_data.contains(kind);
    let transfer = storage.colour_transfer.as_deref();

    if has(DOLBY_VISION) {
        return Err(SkipReason::DolbyVision);
    }
    if transfer.is_some_and(|transfer| HDR_TRANSFERS.contains(&transfer))
        || HDR_SIDE_DATA.into_iter().any(has)
    {
        return Err(SkipReason::HighDynamicRange);
    }
    if has(CLOSED_CAPTIONS) {
        return Err(SkipReason::ClosedCaptions);
    }
    if transfer.is_some_and(|transfer| !SDR_TRANSFERS.contains(&transfer))
        || storage
            .side_data
            .iter()
            .any(|data| !ORDINARY_SIDE_DATA.contains(&data.as_str()))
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
}

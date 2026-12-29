use std::collections::BTreeSet;

use super::SkipReason;
use crate::cli::VideoFormat;
use crate::scan::{Edits, FrameKind, Storage, Video, VideoTrack};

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
/// Data that a result has too, or that only describes how the original was made.
const ORDINARY_SIDE_DATA: [&str; 5] = [
    "3x3 displaymatrix",
    "CPB properties",
    "GOP timecode",
    "H.26[45] User Data Unregistered SEI message",
    "SMPTE 12-1 timecode",
];

/// Whether a result can keep everything that a video's tracks are described as having.
pub fn accept(video: &Video, format: VideoFormat) -> Result<(), SkipReason> {
    let track = match &video.video_tracks[..] {
        [] => return Err(SkipReason::NoVideoTrack),
        [track] => track,
        _ => return Err(SkipReason::SeveralVideoTracks),
    };
    accept_picture(track, format)?;
    accept_other_tracks(video)?;
    match video.edits {
        Edits::Ordinary => Ok(()),
        Edits::Special => Err(SkipReason::Edited),
        Edits::Unreadable => Err(SkipReason::CompressedDescription),
    }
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
        return Err(SkipReason::OtherTracks);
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

fn accept_other_tracks(video: &Video) -> Result<(), SkipReason> {
    let is_all_aac = video
        .audio_tracks
        .iter()
        .all(|track| track.codec.as_deref() == Some("aac"));
    if !is_all_aac {
        return Err(SkipReason::AudioFormat);
    }
    if video.other_tracks > 0 || video.chapters > 0 {
        return Err(SkipReason::OtherTracks);
    }
    Ok(())
}

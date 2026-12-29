use std::fs;

use super::tags::add_details;
use super::{Failure, Outcome, keep_original};
use crate::check::{Candidate, Efficiency, FailedCheck, VideoFacts};
use crate::exec::Exec;
use crate::plan::{self, VideoConversion};
use crate::replace::{self, WorkFolder};
use crate::scan::{self, Container, Stamp, Unread};
use crate::tools::{ffmpeg, ffprobe};

/// Codecs that already compress well, so encoding again has to save more to be worth its loss.
const EFFICIENT_CODECS: [&str; 3] = ["av1", "hevc", "vp9"];

pub fn convert_video(
    exec: &impl Exec,
    conversion: VideoConversion,
    work_folder: &WorkFolder,
) -> Outcome {
    encode_and_check(exec, conversion, work_folder).unwrap_or_else(Outcome::Failed)
}

fn encode_and_check(
    exec: &impl Exec,
    conversion: VideoConversion,
    work_folder: &WorkFolder,
) -> Result<Outcome, Failure> {
    let VideoConversion {
        container,
        format,
        original,
        result: destination,
        video,
    } = conversion;
    // It may have changed since the scan.
    if let Some(unread) = Unread::check(&original.path)? {
        return Ok(Outcome::Skipped(unread.into()));
    }
    if scan::video_is_cut_short(&original.path, container)? {
        return Err(FailedCheck::OriginalCutShort.into());
    }
    let track = video
        .video_tracks
        .first()
        .expect("only a video with one video track is planned");
    let codec = track.codec.as_deref();
    let frames = ffprobe::read_frames(exec, container, &original.path)?;
    if let Err(reason) = plan::video::accept_frames(track, &frames.kinds) {
        return Ok(Outcome::Skipped(reason));
    }

    let unfinished = work_folder.create_unfinished()?;
    let result = unfinished.path();
    ffmpeg::encode(exec, format, container, &original.path, &video, result)?;
    add_details(&original.path, container, result, &video.tags)?;
    let result_size = fs::metadata(result)?.len();
    let efficiency = if codec.is_some_and(|codec| EFFICIENT_CODECS.contains(&codec)) {
        Efficiency::Efficient
    } else {
        Efficiency::Ordinary
    };
    let Some(candidate) = Candidate::new(result, result_size, original.stamp.size, efficiency)
    else {
        return Ok(Outcome::Dropped {
            original_size: original.stamp.size,
        });
    };

    let read_back = ffprobe::read(exec, Container::Mp4, result)
        .and_then(|video| {
            let frame_times = ffprobe::read_frame_times(exec, Container::Mp4, result)?;
            Ok((video, frame_times))
        })
        .map_err(|failure| failure.to_string());
    let attributes_copied =
        replace::copy_attributes(&original.path, result).map_err(|error| error.to_string());
    let checked = candidate.check_video(VideoFacts {
        attributes_copied,
        codec: format.codec(),
        original: (video, frames.times),
        original_is_unchanged: Stamp::read(&original.path)? == original.stamp,
        result: read_back,
    })?;

    keep_original(&checked, &original, destination, result_size)
}

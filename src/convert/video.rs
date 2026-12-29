use std::fs;
use std::path::Path;
use std::time::Duration;

use super::tags::add_details;
use super::{Failure, Outcome, keep_original};
use crate::check::{Candidate, Efficiency, FailedCheck, SampleSizes, VideoFacts};
use crate::cli::VideoFormat;
use crate::exec::Exec;
use crate::plan::{self, VideoConversion};
use crate::replace::{self, WorkFolder};
use crate::scan::{self, Container, Stamp, Unread};
use crate::tools::ffmpeg::{self, Encoding};
use crate::tools::{ToolFailure, ffprobe};

/// Codecs that already compress well, so encoding again has to save more to be worth its loss.
const EFFICIENT_CODECS: [&str; 3] = ["av1", "hevc", "vp9"];
const SAMPLE_LENGTH: Duration = Duration::from_secs(2);
/// How far into a video each sample starts.
const SAMPLE_PERCENTAGES: [u32; 3] = [20, 50, 80];
/// Samples save little time on anything shorter.
const SHORTEST_SAMPLED: Duration = Duration::from_secs(20);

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

    let original_size = original.stamp.size;
    let efficiency = if codec.is_some_and(|codec| EFFICIENT_CODECS.contains(&codec)) {
        Efficiency::Efficient
    } else {
        Efficiency::Ordinary
    };
    let samples = encode_samples(
        exec,
        format,
        container,
        &original.path,
        frames.times.first_to_last,
    )?;
    if samples.is_some_and(|sizes| sizes.rule_out(efficiency)) {
        return Ok(Outcome::Dropped { original_size });
    }

    let unfinished = work_folder.create_unfinished()?;
    let result = unfinished.path();
    let encoding = ffmpeg::encode(
        exec,
        format,
        container,
        &original.path,
        &video,
        result,
        efficiency.largest_result(original_size),
    )?;
    if let Encoding::TooLarge = encoding {
        return Ok(Outcome::Dropped { original_size });
    }
    add_details(&original.path, container, result, &video.tags)?;
    let result_size = fs::metadata(result)?.len();
    let Some(candidate) = Candidate::new(result, result_size, original_size, efficiency) else {
        return Ok(Outcome::Dropped { original_size });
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

/// Gives nothing for a short video, or one that can't be sampled. Encoding that in full finds out
/// what's wrong with it, if anything.
fn encode_samples(
    exec: &impl Exec,
    format: VideoFormat,
    container: Container,
    original: &Path,
    duration: Duration,
) -> Result<Option<SampleSizes>, ToolFailure> {
    if duration < SHORTEST_SAMPLED {
        return Ok(None);
    }
    let mut total = SampleSizes {
        encoded: 0,
        original: 0,
    };
    for percentage in SAMPLE_PERCENTAGES {
        let start = duration * percentage / 100;
        let sample = ffmpeg::encode_sample(exec, format, container, original, start, SAMPLE_LENGTH);
        let sizes = match sample {
            Err(ToolFailure::Failed { .. }) | Ok(None) => return Ok(None),
            Err(failure) => return Err(failure),
            Ok(Some(sizes)) => sizes,
        };
        total.encoded += sizes.encoded;
        total.original += sizes.original;
    }
    Ok(Some(total))
}

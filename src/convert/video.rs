use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use super::tags::{add_details, has_uncopied_cover_art};
use super::{
    Failure, Outcome, SideEffects, Stage, finish_writing, open_original, put_in_place,
    skipped_unless_interrupted,
};
use crate::check::{Candidate, Efficiency, FailedCheck, SampleSizes, VideoFacts};
use crate::cli::VideoFormat;
use crate::exec::Exec;
use crate::memory::Encoder;
use crate::plan::video::ResultContainer;
use crate::plan::{self, SkipReason, VideoConversion};
use crate::replace::{self, Opened, Removal, Trash, Unfinished, WorkFolder};
use crate::scan::matroska::split_languages;
use crate::scan::{
    self, ColourLabels, Container, EditTimes, FrameTimes, ScannedFile, Timeline, Video, hevc,
};
use crate::tools::ffmpeg::{self, Encoding, Picture, Request};
use crate::tools::{ToolFailure, ffprobe};

/// Codecs that already compress well, so encoding again has to save more to be worth its loss.
const EFFICIENT_CODECS: [&str; 3] = ["av1", "hevc", "vp9"];
/// Some of an MP4's times can be in whole milliseconds or 600ths of a second.
const MP4_PRECISION: Duration = Duration::from_millis(2);
const SAMPLE_LENGTH: Duration = Duration::from_secs(2);
/// How far into a video each sample starts.
const SAMPLE_PERCENTAGES: [u32; 3] = [20, 50, 80];
/// Samples save little time on anything shorter.
const SHORTEST_SAMPLED: Duration = Duration::from_secs(20);

pub fn convert_video(
    exec: &impl Exec,
    conversion: VideoConversion,
    encoder: Encoder,
    work_folder: &WorkFolder,
    removal: Option<&Removal<'_, impl Trash>>,
    reason_since: impl Fn(&ScannedFile) -> Option<SkipReason>,
    move_on: &impl Fn(Stage),
) -> Outcome {
    encode_and_check(
        exec,
        conversion,
        encoder,
        work_folder,
        removal,
        reason_since,
        move_on,
    )
    .unwrap_or_else(Outcome::Failed)
}

fn encode_and_check(
    exec: &impl Exec,
    conversion: VideoConversion,
    encoder: Encoder,
    work_folder: &WorkFolder,
    removal: Option<&Removal<'_, impl Trash>>,
    reason_since: impl Fn(&ScannedFile) -> Option<SkipReason>,
    move_on: &impl Fn(Stage),
) -> Result<Outcome, Failure> {
    let Contents {
        colours,
        hdr_data,
        opened,
        timeline,
    } = match read_original(exec, &conversion)? {
        Err(reason) => return Ok(Outcome::Skipped(reason)),
        Ok(contents) => contents,
    };
    let VideoConversion {
        container,
        format,
        original,
        result: destination,
        result_container,
        video,
    } = conversion;

    let original_size = original.stamp.size;
    let track = video.video_tracks.first();
    let picture = Picture {
        colours: &colours,
        is_dolby_vision: track.is_some_and(|track| track.dolby_vision.is_some()),
    };
    let efficiency = efficiency_of(track.and_then(|track| track.codec.as_deref()));
    let original_checksum = removal.map(|_| opened.checksum()).transpose()?;
    let samples = encode_samples(
        exec,
        encoder,
        picture,
        container,
        &original.path,
        when_shown(&video, &timeline),
        move_on,
    )?;
    if samples.is_some_and(|sizes| sizes.rule_out(efficiency)) {
        return Ok(Outcome::dropped(original_size, None));
    }

    let cover_art = if result_container == ResultContainer::Mkv {
        extract_cover_art(exec, container, &original.path, &video, work_folder)?
    } else {
        Vec::new()
    };
    let unfinished = work_folder.create_unfinished()?;
    let result = unfinished.path();
    let encoding = ffmpeg::encode(
        exec,
        &Request {
            container,
            cover_art: &cover_art.iter().map(Unfinished::path).collect::<Vec<_>>(),
            encoder,
            frame_times: timeline.frame_times,
            largest_size: efficiency.largest_result(original_size),
            original: &original.path,
            picture,
            result,
            result_container,
            video: &video,
        },
        |frames| move_on(encoding(timeline.frame_times, frames)),
    )?;
    if let Encoding::TooLarge = encoding {
        return Ok(Outcome::dropped(original_size, None));
    }
    move_on(Stage::Checking);
    complete(result, result_container, &original.path, container, &video)?;
    let result_size = fs::metadata(result)?.len();
    let Some(candidate) = Candidate::new(result, result_size, original_size, efficiency) else {
        return Ok(Outcome::dropped(original_size, Some(result_size)));
    };

    let result_checksum = replace::checksum(result)?;
    let read_back = read_back(exec, result_container.into(), result);
    let read_back_video = read_back.as_ref().ok().map(|(result, ..)| result);
    let side_effects = side_effects(container, result_container, &video, read_back_video);
    let keeps_dolby_vision = !picture.is_dolby_vision
        || ffmpeg::has_dolby_vision_throughout(exec, result_container.into(), result)?;
    let checked = candidate.check_video(VideoFacts {
        attributes_copied: finish_writing(&original.path, result)?,
        codec: format.codec(),
        colours,
        hdr_data,
        keeps_dolby_vision,
        original: (video, timeline),
        original_is_unchanged: opened.is_unchanged()?,
        result: read_back.map_err(|failure| failure.to_string()),
        result_checksum,
    })?;

    if let Some(reason) = removal.and_then(|_| reason_since(&original)) {
        return Ok(skipped_unless_interrupted(exec, reason));
    }
    put_in_place(
        exec,
        removal.zip(original_checksum),
        &checked,
        unfinished,
        opened,
        destination,
        side_effects,
    )
}

/// Gives a result what `ffmpeg` can't write.
fn complete(
    result: &Path,
    result_container: ResultContainer,
    original: &Path,
    container: Container,
    video: &Video,
) -> io::Result<()> {
    match result_container {
        ResultContainer::Mkv => {
            split_languages(&mut File::options().read(true).write(true).open(result)?)
        }
        ResultContainer::Mp4 => add_details(original, container, result, video),
    }
}

fn side_effects(
    container: Container,
    result_container: ResultContainer,
    original: &Video,
    result: Option<&Video>,
) -> SideEffects {
    SideEffects {
        became_mkv: result_container == ResultContainer::Mkv && container != Container::Matroska,
        // An MP4 gets a new track for its timecode, so not every one is lost.
        lost_hidden_data: result
            .is_some_and(|result| result.hidden_tracks < original.hidden_tracks),
        ..SideEffects::default()
    }
}

fn read_back(
    exec: &impl Exec,
    container: Container,
    result: &Path,
) -> Result<(Video, Timeline, ColourLabels), Failure> {
    let mut video = ffprobe::read(exec, container, result)?;
    scan::describe_video(&mut video, result, container)?;
    let mut timeline = ffprobe::read_timeline(exec, container, result, &video)?;
    let edit_times = scan::read_edit_times(result, container)?;
    timeline.frame_times = lasting_as_played(container, &video, &timeline, &edit_times);
    let colours = ffprobe::read_colour_labels(exec, container, result)?;
    Ok((video, timeline, colours))
}

/// Finds how long players show the last frame of an MP4. `ffprobe` never goes by the edits, and can
/// mix up the lengths of frames that aren't decoded in the order they're shown.
fn lasting_as_played(
    container: Container,
    video: &Video,
    timeline: &Timeline,
    edit_times: &BTreeMap<u32, EditTimes>,
) -> FrameTimes {
    let frame_times = timeline.frame_times;
    let track = video.video_tracks.first();
    let Some(track) = track.filter(|_| container == Container::Mp4) else {
        return frame_times;
    };
    let is_its_own =
        |times: FrameTimes| times.last_length.abs_diff(frame_times.last_length) <= MP4_PRECISION;
    let edits = track.number.and_then(|number| edit_times.get(&number));
    if let Some(end) = edits.and_then(|edits| edits.stops.last()) {
        let by_edits = frame_times.lasting_until(*end);
        return if is_its_own(by_edits) {
            frame_times
        } else {
            by_edits
        };
    }
    let (Some(length), Some(decoding_start)) = (track.length, timeline.decoding_start) else {
        return frame_times;
    };
    // Frames are shown after they're decoded, by no more at the end than at the start.
    let earliest_end = decoding_start.min(0) + length;
    if let Some(delay) = timeline.last_frame_delay {
        // An index of fragments already counts the delay.
        let with_index = frame_times.lasting_until(earliest_end);
        let by_track = frame_times.lasting_until(earliest_end + delay);
        // Older versions of `ffprobe` can misread the last length of an MP4 in fragments.
        let is_misread = !is_its_own(with_index)
            && by_track.last_length > frame_times.last_length + MP4_PRECISION;
        return if is_misread { by_track } else { frame_times };
    }
    let latest_end = earliest_end + frame_times.first - decoding_start;
    let [shortest, longest] =
        [earliest_end, latest_end].map(|end| frame_times.lasting_until(end).last_length);
    if longest.is_zero() {
        return frame_times;
    }
    FrameTimes {
        last_length: frame_times.last_length.max(shortest).min(longest),
        ..frame_times
    }
}

fn encoding(all: FrameTimes, encoded_frames: u64) -> Stage {
    Stage::Encoding {
        encoded_frames,
        frames: all.count,
        length: all.first_to_last + all.last_length,
    }
}

/// When the picture is shown, from when a video starts.
fn when_shown(video: &Video, timeline: &Timeline) -> Range<Duration> {
    let frame_times = timeline.frame_times;
    let start = Duration::from_micros(frame_times.first.abs_diff(timeline.start(video)));
    start..start + frame_times.first_to_last
}

fn efficiency_of(codec: Option<&str>) -> Efficiency {
    if codec.is_some_and(|codec| EFFICIENT_CODECS.contains(&codec)) {
        Efficiency::Efficient
    } else {
        Efficiency::Ordinary
    }
}

struct Contents {
    colours: ColourLabels,
    /// The types of HDR data that the result has to have.
    hdr_data: BTreeSet<String>,
    opened: Opened,
    timeline: Timeline,
}

/// Reads all of a video, or finds why it can't be converted.
fn read_original(
    exec: &impl Exec,
    conversion: &VideoConversion,
) -> Result<Result<Contents, SkipReason>, Failure> {
    let VideoConversion {
        container,
        format,
        original,
        result_container,
        video,
        ..
    } = conversion;
    let opened = match open_original(original)? {
        Err(unread) => return Ok(Err(unread.into())),
        Ok(opened) => opened,
    };
    if scan::video_is_cut_short(&original.path, *container)? {
        return Err(FailedCheck::OriginalCutShort.into());
    }
    if *result_container == ResultContainer::Mkv
        && has_uncopied_cover_art(&original.path, *container)?
    {
        return Ok(Err(SkipReason::CoverArtFormat));
    }
    let mut timeline = ffprobe::read_timeline(exec, *container, &original.path, video)?;
    if let Err(reason) =
        plan::video::accept_timeline(video, &timeline, *container, *result_container)
    {
        return Ok(Err(reason));
    }
    let edit_times = scan::read_edit_times(&original.path, *container)?;
    if let Err(reason) = plan::video::accept_edits(video, &timeline, &edit_times) {
        return Ok(Err(reason));
    }
    let track = video
        .video_tracks
        .first()
        .expect("only a video with one video track is planned");
    if track.codec.as_deref() == Some(VideoFormat::H265.codec()) {
        let layer_counts = ffmpeg::read_layer_counts(exec, *container, &original.path)?;
        if hevc::has_several_layers(&layer_counts) {
            return Ok(Err(SkipReason::SpecialPicture));
        }
    }
    let frames = ffprobe::read_frames(exec, *container, &original.path)?;
    let described = ffprobe::read_container_storage(exec, *container, &original.path)?;
    if let Err(reason) = plan::video::accept_frames(track, &frames.kinds, &described, *format) {
        return Ok(Err(reason));
    }
    let codec = track.codec.as_deref();
    let colours = plan::video::colour_labels(
        codec,
        &frames.kinds,
        &described.colours,
        *container,
        *result_container,
    );
    let colours = match colours {
        Err(reason) => return Ok(Err(reason)),
        Ok(colours) => colours,
    };
    for track in &video.audio_tracks {
        if track.codec.as_deref() == Some("aac")
            && timeline.spans.contains_key(&track.index)
            && ffmpeg::aac_changes(exec, *container, &original.path, track)?
        {
            return Ok(Err(SkipReason::AudioFormatChanges));
        }
    }
    let hdr_data = frames
        .kinds
        .iter()
        .flat_map(|kind| kind.storage.required_hdr_data())
        .cloned()
        .collect();
    timeline.frame_times = FrameTimes {
        count: frames.count,
        ..frames.times.unwrap_or(timeline.frame_times)
    };
    timeline.frame_times = lasting_as_played(*container, video, &timeline, &edit_times);
    Ok(Ok(Contents {
        colours,
        hdr_data,
        opened,
        timeline,
    }))
}

fn extract_cover_art(
    exec: &impl Exec,
    container: Container,
    original: &Path,
    video: &Video,
    work_folder: &WorkFolder,
) -> Result<Vec<Unfinished>, Failure> {
    video
        .cover_art
        .iter()
        .map(|cover| {
            let file = work_folder.create_unfinished()?;
            ffmpeg::extract_cover_art(exec, container, original, cover, file.path())?;
            Ok(file)
        })
        .collect()
}

/// Gives nothing for a short video, or one that can't be sampled. Encoding that in full finds out
/// what's wrong with it, if anything.
fn encode_samples(
    exec: &impl Exec,
    encoder: Encoder,
    picture: Picture,
    container: Container,
    original: &Path,
    shown: Range<Duration>,
    move_on: &impl Fn(Stage),
) -> Result<Option<SampleSizes>, ToolFailure> {
    let length = shown.end.saturating_sub(shown.start);
    if length < SHORTEST_SAMPLED {
        return Ok(None);
    }
    move_on(Stage::Sampling);
    let mut total = SampleSizes::default();
    for percentage in SAMPLE_PERCENTAGES {
        let start = shown.start + length * percentage / 100;
        let sample = ffmpeg::encode_sample(
            exec,
            encoder,
            picture,
            container,
            original,
            start,
            SAMPLE_LENGTH,
        );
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

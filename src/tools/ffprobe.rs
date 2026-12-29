use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use super::ffmpeg::CREATION_TIME;
use super::{Tool, ToolFailure, run, run_without_errors};
use crate::exec::Exec;
use crate::scan::{
    AudioTrack, Container, Dimensions, FrameKind, FrameTimes, Frames, Rotation, Storage, Video,
    VideoTrack,
};

const DISPLAY_MATRIX: &str = "Display Matrix";
/// How a square pixel is written, or one whose shape isn't known.
const ORDINARY_PIXEL_SHAPES: [&str; 2] = ["0:1", "1:1"];
const WANTED: &str = "chapter=id\
    :format_tags\
    :stream=channels,codec_name,codec_type,color_transfer,duration,field_order,\
height,pix_fmt,sample_aspect_ratio,sample_rate,view_ids_available,width\
    :stream_disposition=attached_pic\
    :stream_side_data=displaymatrix,side_data_type\
    :stream_tags=creation_time,name,title";
const FRAMES: &str = "frame=best_effort_timestamp_time,color_transfer,duration_time,height,interlaced_frame,pix_fmt,width\
    :frame_side_data=side_data_type";
const FRAME_TIMES: &str = "packet=duration_time,flags,pts_time";
const UNKNOWN: &str = "unknown";

impl Container {
    /// The name that `ffmpeg` and `ffprobe` read it by.
    pub(super) const fn format(self) -> &'static str {
        match self {
            Self::Mp4 => "mov",
        }
    }
}

/// Reads what a video holds, without decoding it. Ignores errors that don't stop `ffprobe`, because
/// it gives one for a sound video that uses a track for its chapters.
pub fn read(exec: &impl Exec, container: Container, video: &Path) -> Result<Video, ToolFailure> {
    let mut command = command(container);
    command
        .args(["-export_xmp", "1"])
        .args(["-show_entries", WANTED, "-of", "json"])
        .arg(video);

    let mut report = Vec::new();
    run(exec, Tool::Ffprobe, command, &mut |bytes| {
        report.extend_from_slice(bytes);
    })?;
    serde_json::from_slice(&report)
        .map(Report::into_video)
        .map_err(|error| ToolFailure::Unreadable {
            reason: error.to_string(),
            tool: Tool::Ffprobe,
        })
}

/// Reads the frames of the first video track that are shown, by decoding all of it.
pub fn read_frames(
    exec: &impl Exec,
    container: Container,
    video: &Path,
) -> Result<Frames, ToolFailure> {
    let mut command = command(container);
    // Otherwise it decodes on one thread.
    command.args(["-threads", "0"]);
    let mut kinds = BTreeSet::new();
    let mut times = Vec::new();
    read_first_track(exec, command, FRAMES, video, |line| {
        kinds.extend(frame_kind(line));
        times.extend(time_and_length(line, "best_effort_timestamp_time"));
    })?;
    Ok(Frames {
        kinds,
        times: FrameTimes::new(times),
    })
}

/// Finds when the first video track's frames are shown, without decoding them. That's enough for a
/// result, but some of an original's may be left out when it's decoded.
pub fn read_frame_times(
    exec: &impl Exec,
    container: Container,
    video: &Path,
) -> Result<FrameTimes, ToolFailure> {
    let mut times = Vec::new();
    read_first_track(exec, command(container), FRAME_TIMES, video, |line| {
        times.extend(packet_time(line));
    })?;
    Ok(FrameTimes::new(times))
}

fn read_first_track(
    exec: &impl Exec,
    mut command: Command,
    wanted: &str,
    video: &Path,
    mut read_line: impl FnMut(&str),
) -> Result<(), ToolFailure> {
    command
        // Unlike a lowercase one, this passes over cover art.
        .args(["-select_streams", "V:0", "-of", "compact"])
        .args(["-show_entries", wanted])
        .arg(video);
    let mut line = Vec::new();
    run_without_errors(exec, Tool::Ffprobe, command, &mut |bytes| {
        for &byte in bytes {
            if byte != b'\n' {
                line.push(byte);
                continue;
            }
            read_line(&String::from_utf8_lossy(&line));
            line.clear();
        }
    })
}

/// When a packet's frame is shown and how long for, unless an edit hides it.
fn packet_time(line: &str) -> Option<(i64, i64)> {
    const HIDDEN: char = 'D';
    if field(line, "flags")?.contains(HIDDEN) {
        return None;
    }
    time_and_length(line, "pts_time")
}

fn time_and_length(line: &str, time: &str) -> Option<(i64, i64)> {
    // Seconds always have six decimal places.
    let microseconds = |name| field(line, name)?.replace('.', "").parse().ok();
    Some((
        microseconds(time)?,
        microseconds("duration_time").unwrap_or_default(),
    ))
}

fn frame_kind(line: &str) -> Option<FrameKind> {
    let line = line.strip_prefix("frame|")?;
    let known = |name| {
        field(line, name)
            .filter(|value| *value != UNKNOWN)
            .map(str::to_owned)
    };
    Some(FrameKind {
        dimensions: Dimensions {
            height: field(line, "height")?.parse().ok()?,
            width: field(line, "width")?.parse().ok()?,
        },
        is_interlaced: field(line, "interlaced_frame") != Some("0"),
        storage: Storage {
            colour_transfer: known("color_transfer"),
            pixel_format: known("pix_fmt"),
            side_data: line
                .split('|')
                .filter_map(|field| Some(field.split_once("side_data_type=")?.1.to_owned()))
                .collect(),
        },
    })
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split('|')
        .find_map(|field| field.strip_prefix(name)?.strip_prefix('='))
}

fn command(container: Container) -> Command {
    let mut command = Command::new(Tool::Ffprobe.command());
    command.args(["-v", "error", "-f", container.format()]);
    command
}

#[derive(Deserialize)]
struct Report {
    #[serde(default)]
    chapters: Vec<serde::de::IgnoredAny>,
    #[serde(default)]
    format: Format,
    #[serde(default)]
    streams: Vec<Stream>,
}

#[derive(Default, Deserialize)]
struct Format {
    #[serde(default)]
    tags: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Stream {
    channels: Option<u32>,
    codec_name: Option<String>,
    codec_type: Option<String>,
    color_transfer: Option<String>,
    #[serde(default)]
    disposition: Disposition,
    duration: Option<String>,
    field_order: Option<String>,
    height: Option<u32>,
    pix_fmt: Option<String>,
    sample_aspect_ratio: Option<String>,
    sample_rate: Option<String>,
    #[serde(default)]
    side_data_list: Vec<SideData>,
    #[serde(default)]
    tags: StreamTags,
    #[serde(default)]
    view_ids_available: String,
    width: Option<u32>,
}

#[derive(Default, Deserialize)]
struct Disposition {
    #[serde(default)]
    attached_pic: u32,
}

#[derive(Default, Deserialize)]
struct StreamTags {
    creation_time: Option<String>,
    name: Option<String>,
    title: Option<String>,
}

#[derive(Deserialize)]
struct SideData {
    displaymatrix: Option<String>,
    #[serde(default)]
    side_data_type: String,
}

impl Report {
    fn into_video(self) -> Video {
        let mut video = Video {
            chapters: self.chapters.len(),
            tags: self.format.tags,
            ..Video::default()
        };
        for stream in self.streams {
            // Some cameras give the date only to the tracks.
            if let Some(created) = &stream.tags.creation_time {
                let created = created.clone();
                video
                    .tags
                    .entry(CREATION_TIME.to_owned())
                    .or_insert(created);
            }
            match stream.codec_type.as_deref() {
                Some("audio") => video.audio_tracks.push(stream.into_audio_track()),
                Some("video") if stream.disposition.attached_pic == 0 => {
                    video.video_tracks.push(stream.into_video_track());
                }
                _ => video.other_tracks += 1,
            }
        }
        video
    }
}

impl Stream {
    fn into_audio_track(self) -> AudioTrack {
        AudioTrack {
            channels: self.channels,
            codec: self.codec_name,
            duration: duration(self.duration.as_deref()),
            name: self.tags.name.or(self.tags.title),
            sample_rate: self.sample_rate,
        }
    }

    fn into_video_track(self) -> VideoTrack {
        let (matrices, others): (Vec<_>, Vec<_>) = self
            .side_data_list
            .into_iter()
            .partition(|data| data.side_data_type == DISPLAY_MATRIX);
        VideoTrack {
            codec: self.codec_name,
            dimensions: self
                .height
                .zip(self.width)
                .map(|(height, width)| Dimensions { height, width }),
            field_order: self.field_order,
            has_layers: self.view_ids_available.contains(','),
            name: self.tags.name.or(self.tags.title),
            pixel_shape: self
                .sample_aspect_ratio
                .filter(|shape| !ORDINARY_PIXEL_SHAPES.contains(&shape.as_str())),
            rotation: matrices
                .iter()
                .find_map(|data| rotation(data.displaymatrix.as_deref()?)),
            storage: Storage {
                colour_transfer: self.color_transfer,
                pixel_format: self.pix_fmt,
                side_data: others.into_iter().map(|data| data.side_data_type).collect(),
            },
        }
    }
}

fn duration(seconds: Option<&str>) -> Option<Duration> {
    Duration::try_from_secs_f64(seconds?.parse().ok()?).ok()
}

/// Reads a matrix printed as three numbered rows of three.
fn rotation(matrix: &str) -> Option<Rotation> {
    let numbers: Vec<i64> = matrix
        .split_whitespace()
        .filter(|word| !word.ends_with(':'))
        .map_while(|word| word.parse().ok())
        .collect();
    match numbers[..] {
        [a, b, _, c, d, ..] => Some([a, b, c, d]),
        _ => None,
    }
}

use std::ops::ControlFlow;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::{Lines, Tool, ToolError, ToolFailure, refuse_errors, run, run_until};
use crate::check::SampleSizes;
use crate::cli::VideoFormat;
use crate::exec::Exec;
use crate::scan::{Container, Video};

pub const TOOLS: [Tool; 2] = [Tool::Ffmpeg, Tool::Ffprobe];

pub(super) const CREATION_TIME: &str = "creation_time";

impl VideoFormat {
    /// The name `ffprobe` gives the codec.
    #[must_use]
    pub const fn codec(self) -> &'static str {
        match self {
            Self::Av1 => "av1",
            Self::H265 => "hevc",
        }
    }

    const fn encoder(self) -> &'static str {
        match self {
            Self::Av1 => "libsvtav1",
            Self::H265 => "libx265",
        }
    }

    const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Av1 => &["-preset", "6", "-crf", "25"],
            // Apple's software opens H.265 only with this tag. x265 has a log level of its own.
            Self::H265 => &[
                "-preset",
                "slow",
                "-crf",
                "20",
                "-tag:v",
                "hvc1",
                "-x265-params",
                "log-level=error",
            ],
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Av1 => "AV1",
            Self::H265 => "H.265",
        }
    }
}

/// Checks that the installed `ffmpeg` can write a format.
pub fn check_encoder(exec: &impl Exec, format: VideoFormat) -> Result<(), ToolError> {
    let mut command = Command::new(Tool::Ffmpeg.command());
    command.args(["-hide_banner", "-encoders"]);

    let mut list = Vec::new();
    run(exec, Tool::Ffmpeg, command, &mut |bytes| {
        list.extend_from_slice(bytes);
    })
    .map_err(|failure| ToolError::Unusable {
        reason: failure.to_string(),
        tool: Tool::Ffmpeg,
    })?;
    let is_listed = String::from_utf8_lossy(&list)
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(format.encoder()));
    if !is_listed {
        return Err(ToolError::NoEncoder {
            encoder: format.encoder(),
            format: format.name(),
        });
    }
    Ok(())
}

#[derive(Debug)]
pub enum Encoding {
    Finished,
    /// Stopped early, leaving an incomplete result.
    TooLarge,
}

/// Encodes the picture and copies the audio, stopping if the result passes its largest size.
pub fn encode(
    exec: &impl Exec,
    format: VideoFormat,
    container: Container,
    original: &Path,
    video: &Video,
    result: &Path,
    largest_size: u64,
) -> Result<Encoding, ToolFailure> {
    let mut command = command();
    command
        .args(["-y", "-progress", "pipe:1"])
        // Otherwise damage is let through without an error if it's only a wrong checksum in H.265,
        // or a frame that the decoder calls corrupt.
        .args(["-err_detect", "crccheck", "-xerror"]);
    read_from(&mut command, container, original);
    command.args(["-map", "0:V:0", "-map", "0:a?", "-c:a", "copy"]);
    encode_picture(&mut command, format);
    command.args(["-map_metadata", "0"]);
    if let Some(created) = video.tags.get(CREATION_TIME) {
        // A file can have the date twice, which `ffmpeg` joins into one that it can't read.
        let created = created.split(';').next().unwrap_or_default();
        command.args(["-metadata", &format!("{CREATION_TIME}={created}")]);
    }
    // The names of tracks are only written if they're given as titles.
    for (number, track) in video.audio_tracks.iter().enumerate() {
        if let Some(name) = &track.name {
            command.args([&format!("-metadata:s:a:{number}"), &format!("title={name}")]);
        }
    }
    let picture_name = video
        .video_tracks
        .first()
        .and_then(|track| track.name.as_ref());
    if let Some(name) = picture_name {
        command.args(["-metadata:s:v:0", &format!("title={name}")]);
    }
    command.args(["-f", "mp4"]).arg(result);

    let mut lines = Lines::default();
    let mut is_too_large = false;
    let ending = run_until(exec, Tool::Ffmpeg, command, &mut |bytes| {
        lines.read(bytes, |line| {
            is_too_large |= size_so_far(line).is_some_and(|size| size > largest_size);
        });
        if is_too_large {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    match ending {
        Err(ToolFailure::Stopped { .. }) if is_too_large => Ok(Encoding::TooLarge),
        other => refuse_errors(Tool::Ffmpeg, other?).map(|()| Encoding::Finished),
    }
}

/// Encodes part of the picture without keeping it, and measures that part before and after. Gives
/// nothing if there's nothing to compare, such as where no frame starts.
pub fn encode_sample(
    exec: &impl Exec,
    format: VideoFormat,
    container: Container,
    original: &Path,
    start: Duration,
    length: Duration,
) -> Result<Option<SampleSizes>, ToolFailure> {
    let mut command = command();
    command.args(["-ss", &start.as_secs_f64().to_string()]);
    read_from(&mut command, container, original);
    // Once to encode, and once to list the original's own packets.
    command.args(["-map", "0:V:0", "-map", "0:V:0"]);
    encode_picture(&mut command, format);
    command
        .args(["-c:v:1", "copy"])
        // Keeps the encoder's description of itself out of the picture, as in an MP4.
        .args(["-flags", "+global_header"])
        .args(["-t", &length.as_secs_f64().to_string()])
        .args(["-f", "framecrc", "pipe:1"]);

    let mut report = Vec::new();
    // Ignores errors that don't stop `ffmpeg`: a sound video can give some when read from partway.
    run(exec, Tool::Ffmpeg, command, &mut |bytes| {
        report.extend_from_slice(bytes);
    })?;
    Ok(sample_sizes(&String::from_utf8_lossy(&report)))
}

fn command() -> Command {
    let mut command = Command::new(Tool::Ffmpeg.command());
    command
        // Otherwise SVT-AV1 prints ordinary information as errors.
        .env("SVT_LOG", "1")
        .args(["-nostdin", "-v", "error"]);
    command
}

fn read_from(command: &mut Command, container: Container, original: &Path) {
    command
        .args(["-noautorotate", "-f", container.format(), "-i"])
        .arg(original);
}

fn encode_picture(command: &mut Command, format: VideoFormat) {
    command
        .args(["-c:v", format.encoder()])
        .args(format.flags())
        .args(["-pix_fmt", "yuv420p10le"])
        // Keeps the time of every frame, for a variable frame rate.
        .args(["-fps_mode", "passthrough", "-enc_time_base", "demux"]);
}

/// Reads a line of `ffmpeg`'s progress, which gives the size as `total_size=1234`.
fn size_so_far(line: &[u8]) -> Option<u64> {
    let size = line.strip_prefix(b"total_size=")?;
    str::from_utf8(size).ok()?.trim().parse().ok()
}

/// Adds up a list of packets, with the encoded ones as stream 0 and the original's as stream 1.
/// Gives nothing if either has none in the sample.
fn sample_sizes(report: &str) -> Option<SampleSizes> {
    let (encoded, original): (Vec<_>, Vec<_>) = report
        .lines()
        .filter_map(Packet::read)
        .partition(|packet| packet.stream == 0);
    let times = encoded.iter().map(|packet| packet.time);
    let (first, last) = (times.clone().min()?, times.max()?);

    // The original's packets start at an earlier key frame.
    let shown: Vec<_> = original
        .iter()
        .filter(|packet| (first..=last).contains(&packet.time))
        .collect();
    if shown.is_empty() {
        return None;
    }
    let mut original_size = shown.iter().map(|packet| packet.size).sum();
    // The encoded sample always opens with a key frame, most of the size of a still picture.
    if !shown
        .iter()
        .any(|packet| packet.is_key && packet.time == first)
    {
        let mut earlier = original.iter().filter(|packet| packet.time < first);
        original_size += earlier.rfind(|packet| packet.is_key)?.size;
    }
    Some(SampleSizes {
        encoded: encoded.iter().map(|packet| packet.size).sum(),
        original: original_size,
    })
}

struct Packet {
    is_key: bool,
    size: u64,
    stream: usize,
    /// When it's shown, or decoded if the container doesn't say, as for some in an AVI.
    time: i64,
}

impl Packet {
    /// Reads a line such as `1, 1024, 2048, 1024, 190, 0x99b65aac, F=0x0`. A key frame with no other
    /// flag leaves its flags out.
    fn read(line: &str) -> Option<Self> {
        const KEY: u32 = 1;
        const UNKNOWN_TIME: i64 = i64::MIN;

        let mut fields = line.split(',').map(str::trim);
        let stream = fields.next()?.parse().ok()?;
        let decoded = fields.next()?.parse().ok()?;
        let shown = fields.next()?.parse().ok()?;
        let size = fields.nth(1)?.parse().ok()?;
        let flags = fields
            .find_map(|field| u32::from_str_radix(field.strip_prefix("F=0x")?, 16).ok())
            .unwrap_or(KEY);
        Some(Self {
            is_key: flags & KEY != 0,
            size,
            stream,
            time: if shown == UNKNOWN_TIME {
                decoded
            } else {
                shown
            },
        })
    }
}

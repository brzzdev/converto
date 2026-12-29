use std::path::Path;
use std::process::Command;

use super::{Tool, ToolError, ToolFailure, run, run_without_errors};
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

/// Encodes the picture and copies the audio.
pub fn encode(
    exec: &impl Exec,
    format: VideoFormat,
    container: Container,
    original: &Path,
    video: &Video,
    result: &Path,
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Ffmpeg.command());
    command
        // Otherwise SVT-AV1 prints ordinary information as errors.
        .env("SVT_LOG", "1")
        .args(["-nostdin", "-v", "error", "-y"])
        // Otherwise damage is let through without an error if it's only a wrong checksum in H.265,
        // or a frame that the decoder calls corrupt.
        .args(["-err_detect", "crccheck", "-xerror"])
        .args(["-noautorotate", "-f", container.format(), "-i"])
        .arg(original)
        .args(["-map", "0:V:0", "-map", "0:a?", "-c:a", "copy"])
        .args(["-c:v", format.encoder()])
        .args(format.flags())
        .args(["-pix_fmt", "yuv420p10le"])
        // Keeps the time of every frame, for a variable frame rate.
        .args(["-fps_mode", "passthrough", "-enc_time_base", "demux"])
        .args(["-map_metadata", "0"]);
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
    run_without_errors(exec, Tool::Ffmpeg, command, &mut |_| {})
}

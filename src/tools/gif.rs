use std::path::Path;
use std::process::Command;

use super::sample::{Sample, Sampler};
use super::{Tool, ToolFailure, run};
use crate::cli::ImageFormat;
use crate::exec::Exec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    /// Joins a frame onto the one before it only if they're exactly the same.
    Lossless,
    /// Lossy or lossless, whichever suits each frame. Also joins frames that are nearly the same.
    Mixed,
}

impl Encoding {
    /// The encodings to choose the smallest result from, starting with the one whose frames any
    /// other has to match.
    #[must_use]
    pub const fn candidates(format: ImageFormat) -> &'static [Self] {
        match format {
            ImageFormat::Jxl | ImageFormat::Webp => &[Self::Lossless, Self::Mixed],
            ImageFormat::JxlLossless => &[Self::Lossless],
        }
    }

    const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Lossless => &[],
            Self::Mixed => &["-mixed", "-q", "90", "-m", "4"],
        }
    }
}

/// Encodes a GIF as a WebP, with its metadata and any animation.
pub fn encode_as_webp(
    exec: &impl Exec,
    encoding: Encoding,
    original: &Path,
    result: &Path,
) -> Result<(), ToolFailure> {
    let command = encoding_as_webp(encoding, original, result);
    run(exec, Tool::Gif2webp, command, &mut |_| {})
}

pub fn encode_sample(
    sampler: &Sampler<'_, impl Exec>,
    encoding: Encoding,
    sample: Sample<'_>,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    let (name, input) = sample.name_and_input();
    let command = encoding_as_webp(encoding, name, Path::new("-"));
    sampler.run(Tool::Gif2webp, command, input, on_output)
}

fn encoding_as_webp(encoding: Encoding, original: &Path, result: &Path) -> Command {
    let mut command = Command::new(Tool::Gif2webp.command());
    command
        .arg(original)
        .arg("-o")
        .arg(result)
        .args(encoding.flags())
        .args(["-metadata", "all", "-mt", "-quiet"]);
    command
}

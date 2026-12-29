use std::path::Path;
use std::process::Command;

use super::{Tool, ToolFailure, run};
use crate::cli::ImageFormat;
use crate::exec::Exec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    Lossless,
    /// Lossy or lossless, whichever suits each frame.
    Mixed,
}

impl Encoding {
    /// The encodings to choose the smallest result from.
    #[must_use]
    pub const fn candidates(format: ImageFormat) -> &'static [Self] {
        match format {
            ImageFormat::Jxl | ImageFormat::Webp => &[Self::Mixed, Self::Lossless],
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
    let mut command = Command::new(Tool::Gif2webp.command());
    command
        .arg(original)
        .arg("-o")
        .arg(result)
        .args(encoding.flags())
        .args(["-metadata", "all", "-mt", "-quiet"]);
    run(exec, Tool::Gif2webp, command, &mut |_| {})
}

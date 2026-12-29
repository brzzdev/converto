use std::path::Path;
use std::process::Command;

use super::{Tool, ToolFailure, run};
use crate::exec::Exec;
use crate::scan::{Dimensions, Image};

pub const TOOLS: [Tool; 2] = [Tool::Cjxl, Tool::Djxl];

const THREADS: &str = "--num_threads=2";

/// Longer than any PAM header `djxl` writes.
const LONGEST_PAM_HEADER: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    ExactRepack,
    Lossless,
    Lossy,
    LossyFromJpeg,
}

impl Encoding {
    /// The encodings to choose the smallest result from.
    #[must_use]
    pub const fn candidates(image: &Image) -> [Self; 2] {
        match image {
            Image::Jpeg { .. } => [Self::LossyFromJpeg, Self::ExactRepack],
            Image::Png { .. } => [Self::Lossy, Self::Lossless],
        }
    }

    const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::ExactRepack => &["-j", "1", "-d", "0", "-e", "7"],
            Self::Lossless => &["-d", "0", "-e", "7"],
            Self::Lossy => &["-q", "90", "-e", "4"],
            Self::LossyFromJpeg => &["-j", "0", "-q", "90", "-e", "4"],
        }
    }

    /// Whether `cjxl` refuses this encoding for some undamaged files.
    #[must_use]
    pub const fn may_be_refused(self) -> bool {
        matches!(self, Self::LossyFromJpeg)
    }
}

pub fn encode(
    exec: &impl Exec,
    encoding: Encoding,
    original: &Path,
    result: &Path,
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Cjxl.command());
    command
        .args([original, result])
        .args(encoding.flags())
        .args([THREADS, "--quiet"]);
    run(exec, Tool::Cjxl, command, &mut |_| {})
}

/// Decodes a whole file, and gives its size as displayed if every pixel came out.
pub fn decode(exec: &impl Exec, result: &Path) -> Result<Option<Dimensions>, ToolFailure> {
    let mut command = Command::new(Tool::Djxl.command());
    command
        .arg(result)
        .args(["-", "--output_format", "pam", THREADS, "--quiet"]);

    let mut start = Vec::new();
    let mut length = 0;
    run(exec, Tool::Djxl, command, &mut |bytes| {
        let wanted = LONGEST_PAM_HEADER.saturating_sub(start.len());
        start.extend_from_slice(&bytes[..wanted.min(bytes.len())]);
        length += bytes.len() as u64;
    })?;

    Ok(PamHeader::parse(&start)
        .filter(|header| header.file_length() == length)
        .map(|header| header.dimensions))
}

struct PamHeader {
    bytes_per_pixel: u64,
    dimensions: Dimensions,
    length: usize,
}

impl PamHeader {
    fn parse(start: &[u8]) -> Option<Self> {
        const END: &[u8] = b"ENDHDR\n";
        let length = start.windows(END.len()).position(|bytes| bytes == END)? + END.len();
        let text = str::from_utf8(&start[..length]).ok()?;
        let value = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.trim().parse::<u32>().ok())
        };

        let bytes_per_sample = if value("MAXVAL")? > 255 { 2 } else { 1 };
        Some(Self {
            bytes_per_pixel: u64::from(value("DEPTH")?) * bytes_per_sample,
            dimensions: Dimensions {
                height: value("HEIGHT")?,
                width: value("WIDTH")?,
            },
            length,
        })
    }

    fn file_length(&self) -> u64 {
        let Dimensions { height, width } = self.dimensions;
        let pixels = u64::from(height) * u64::from(width);
        self.length as u64 + pixels * self.bytes_per_pixel
    }
}

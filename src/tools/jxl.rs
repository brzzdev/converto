use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use super::pam::Measure;
use super::sample::{Sample, Sampler};
use super::{Tool, ToolFailure, run};
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::scan::{Dimensions, Image, ImageColours, MetadataKind};

pub const TOOLS: [Tool; 2] = [Tool::Cjxl, Tool::Djxl];

/// The most bits a channel that the PNGs `djxl` writes can store.
pub const MOST_BITS_PER_CHANNEL: u32 = 16;

const THREADS: &str = "--num_threads=2";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    ExactRepack,
    Lossless,
    Lossy,
    LossyFromJpeg,
}

impl Encoding {
    #[must_use]
    pub const fn candidates(image: &Image, format: ImageFormat) -> &'static [Self] {
        match (image, format) {
            (Image::Jpeg { .. }, ImageFormat::JxlLossless) => &[Self::ExactRepack],
            (Image::Jpeg { .. }, _) => &[Self::LossyFromJpeg, Self::ExactRepack],
            (_, ImageFormat::JxlLossless) => &[Self::Lossless],
            _ => &[Self::Lossy, Self::Lossless],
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

/// How a file holds metadata that `cjxl` was given.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetadataStorage {
    Compressed,
    /// Takes up more space, but converto can read it back. `djxl` 0.11 can't, for a lossy file.
    Plain,
}

/// Names colours as `cjxl` does. Gives nothing for those that it can't store.
#[must_use]
pub fn colour_space(primaries: u16, curve: u16) -> Option<String> {
    let primaries = match primaries {
        1 => "SRG",
        5 => "0.64;0.33;0.29;0.6;0.15;0.06",
        6 | 7 => "0.63;0.34;0.31;0.595;0.155;0.07",
        9 => "202",
        12 => "DCI",
        _ => return None,
    };
    let curve = match curve {
        1 | 6 | 14 | 15 => "709",
        8 => "Lin",
        13 => "SRG",
        16 => "PeQ",
        18 => "HLG",
        _ => return None,
    };
    Some(format!("RGB_D65_{primaries}_Rel_{curve}"))
}

/// Encodes a GIF, JPEG, or PNG file, adding the colours and metadata that `cjxl` wouldn't find in it.
pub fn encode<'a>(
    exec: &impl Exec,
    encoding: Encoding,
    source: &Path,
    colours: Option<ImageColours>,
    metadata: impl IntoIterator<Item = (MetadataKind, &'a Path)>,
    storage: MetadataStorage,
    result: &Path,
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Cjxl.command());
    command
        .args([source, result])
        .args(encoding.flags())
        .args([THREADS, "--quiet"]);
    if let Some(ImageColours::Numbered { curve, primaries }) = colours
        && let Some(colour_space) = colour_space(primaries, curve)
    {
        command.args(["-x", &format!("color_space={colour_space}")]);
    }
    // An exact repack keeps everything already, and couldn't be undone if anything were added.
    if encoding != Encoding::ExactRepack {
        if storage == MetadataStorage::Plain {
            command.arg("--compress_boxes=0");
        }
        for (kind, contents) in metadata {
            let mut hint = OsString::from(match kind {
                MetadataKind::ColourProfile => "icc_pathname=",
                MetadataKind::Exif => "exif=",
                MetadataKind::Xmp => "xmp=",
            });
            hint.push(contents);
            command.arg("-x").arg(hint);
        }
    }
    run(exec, Tool::Cjxl, command, &mut |_| {})
}

/// Decodes a whole file, and gives its size as displayed if every pixel came out.
pub fn decode(exec: &impl Exec, result: &Path) -> Result<Option<Dimensions>, ToolFailure> {
    let mut measure = Measure::default();
    run(exec, Tool::Djxl, decoding_to_pam(result), &mut |bytes| {
        measure.add(bytes);
    })?;
    Ok(measure.dimensions())
}

/// Restores the JPEG that a file was repacked from, or fails if it can't be restored exactly.
pub fn restore_jpeg(exec: &impl Exec, source: &Path, jpeg: &Path) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Djxl.command());
    command
        .args([source, jpeg])
        .args(["--output_format", "jpeg", THREADS, "--quiet"])
        // Instead of failing, `djxl` would encode a new JPEG from the pixels. Only that reads the
        // colour space, so one that doesn't exist makes it fail.
        .args(["--color_space", "none"]);
    run(exec, Tool::Djxl, command, &mut |_| {})
}

/// Decodes to an upright PNG, with its metadata.
pub fn decode_to_png(exec: &impl Exec, source: &Path, png: &Path) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Djxl.command());
    command
        .args([source, png])
        .args(["--output_format", "png", THREADS, "--quiet"]);
    run(exec, Tool::Djxl, command, &mut |_| {})
}

/// Encodes a GIF, JPEG, or PNG without losing any pixels, for `djxl` to decode. Nothing else reads all
/// of those.
pub fn encode_quickly(
    sampler: &Sampler<'_, impl Exec>,
    pixels: Sample<'_>,
) -> Result<Vec<u8>, ToolFailure> {
    let mut encoded = Vec::new();
    let flags = &["-j", "0", "-d", "0", "-e", "1"];
    run_cjxl(sampler, flags, pixels, &mut |bytes| {
        encoded.extend_from_slice(bytes);
    })?;
    Ok(encoded)
}

pub fn encode_sample(
    sampler: &Sampler<'_, impl Exec>,
    encoding: Encoding,
    sample: Sample<'_>,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    run_cjxl(sampler, encoding.flags(), sample, on_output)
}

fn run_cjxl(
    sampler: &Sampler<'_, impl Exec>,
    flags: &[&str],
    sample: Sample<'_>,
    on_output: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    let (name, input) = sample.name_and_input();
    let mut command = Command::new(Tool::Cjxl.command());
    command
        .args([name, Path::new("-")])
        .args(flags)
        .args([THREADS, "--quiet"]);
    sampler.run(Tool::Cjxl, command, input, on_output)
}

pub fn decode_sample(
    sampler: &Sampler<'_, impl Exec>,
    sample: Sample<'_>,
    on_pam: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    let (name, input) = sample.name_and_input();
    sampler.run(Tool::Djxl, decoding_to_pam(name), input, on_pam)
}

fn decoding_to_pam(source: &Path) -> Command {
    let mut command = Command::new(Tool::Djxl.command());
    command
        .arg(source)
        .args(["-", "--output_format", "pam", THREADS, "--quiet"]);
    command
}

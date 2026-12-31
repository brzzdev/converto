use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use super::pam::Measure;
use super::sample::{Sample, Sampler};
use super::{Tool, ToolFailure, Version, read_output, run};
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::scan::{Compression, Coordinates, Dimensions, Image, MetadataKind, MisreadCurve};

pub const TOOLS: [Tool; 2] = [Tool::Cjxl, Tool::Djxl];

/// The most bits a channel that the PNGs `djxl` writes can store.
pub const MOST_BITS_PER_CHANNEL: u32 = 16;

const THREADS: &str = "--num_threads=2";

/// Finds shapes that a picture repeats, such as letters, and stores each only once.
const PATCHES: &str = "--patches=1";
/// Older ones need several times as much memory to find patches in a page of text.
const FIRST_TO_FIND_PATCHES_CHEAPLY: Version = Version {
    major: 0,
    minor: 12,
};
/// The most pixels to look for patches in, which takes about 60 to 150 bytes for each. A screenshot of
/// a 6K display has slightly fewer.
const MOST_PIXELS_FOR_PATCHES: u64 = 21_000_000;
/// Pictures that take more than this as lossless are nearly all photos, which have no patches.
const MOST_BITS_PER_PIXEL_FOR_PATCHES: u64 = 6;
/// The same for pictures without a lossy result. Dense text takes up to about 3, and what takes more
/// saves little for the time.
const MOST_BITS_PER_PIXEL_WITHOUT_LOSSY: u64 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    ExactRepack,
    /// Lossless and quick, for a file that is only a step on the way to a result.
    Intermediate,
    Lossless,
    LosslessWithPatches,
    Lossy,
    LossyFromJpeg,
    LossyWithPatches,
}

impl Encoding {
    #[must_use]
    pub const fn candidates(image: &Image, format: ImageFormat) -> &'static [Self] {
        match (image, format) {
            (Image::Jpeg { .. }, ImageFormat::JxlLossless) => &[Self::ExactRepack],
            (Image::Jpeg { .. }, _) => &[Self::ExactRepack, Self::LossyFromJpeg],
            (_, ImageFormat::JxlLossless) => &[Self::Lossless],
            _ => &[Self::Lossy, Self::Lossless],
        }
    }

    /// The encoding that may turn out smaller still, going by the sizes of the first ones. A result stays
    /// lossless if it is already.
    #[must_use]
    pub fn worth_adding(image: &Image, sizes: &[(Self, u64)]) -> Option<Self> {
        let size_of = |wanted| {
            let found = sizes.iter().find(|(encoding, _)| *encoding == wanted);
            found.map(|&(_, size)| size)
        };
        let lossless = size_of(Self::Lossless)?;
        let lossy = size_of(Self::Lossy);
        let most_bits_per_pixel = match lossy {
            Some(_) => MOST_BITS_PER_PIXEL_FOR_PATCHES,
            None => MOST_BITS_PER_PIXEL_WITHOUT_LOSSY,
        };
        let pixels = image.dimensions().pixels();
        // Lossy encoding has made the same letter slightly different each time.
        let is_from_lossy = matches!(
            image,
            Image::Heic { .. }
                | Image::JpegXl {
                    compression: Compression::RepackedJpeg,
                    ..
                }
        );
        if is_from_lossy
            || pixels > MOST_PIXELS_FOR_PATCHES
            || lossless.saturating_mul(8) > pixels * most_bits_per_pixel
        {
            return None;
        }
        let is_lossy = lossy.is_some_and(|lossy| lossy <= lossless);
        Some(if is_lossy {
            Self::LossyWithPatches
        } else {
            Self::LosslessWithPatches
        })
    }

    const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::ExactRepack => &["-j", "1", "-d", "0", "-e", "7"],
            Self::Intermediate => &["-j", "0", "-d", "0", "-e", "1"],
            Self::Lossless => &["-d", "0", "-e", "7"],
            Self::LosslessWithPatches => &["-d", "0", "-e", "7", PATCHES],
            Self::Lossy => &["-q", "90", "-e", "4"],
            Self::LossyFromJpeg => &["-j", "0", "-q", "90", "-e", "4"],
            Self::LossyWithPatches => &["-q", "90", "-e", "4", PATCHES],
        }
    }

    #[must_use]
    pub const fn is_lossy(self) -> bool {
        matches!(
            self,
            Self::Lossy | Self::LossyFromJpeg | Self::LossyWithPatches
        )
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
    /// Takes up more space, but can be read without `djxl`.
    Plain,
}

/// Names colours as `cjxl` does. Gives nothing for those that it can't store.
#[must_use]
pub fn colour_space(primaries: u16, curve: u16) -> Option<String> {
    /// What macOS makes of BT.709's curve in a HEIC with the primary colours of analogue television: a
    /// gamma of 1.961.
    const BT_709_IN_HEIC: &str = "g0.50994";
    let is_analogue = matches!(primaries, 5 | 6);
    let primaries = match primaries {
        1 => "SRG",
        5 => "0.64;0.33;0.29;0.6;0.15;0.06",
        6 => "0.63;0.34;0.31;0.595;0.155;0.07",
        9 => "202",
        12 => "DCI",
        _ => return None,
    };
    let curve = match curve {
        1 | 6 | 14 | 15 if is_analogue => BT_709_IN_HEIC,
        1 | 6 | 14 | 15 => "709",
        8 => "Lin",
        13 => "SRG",
        16 => "PeQ",
        18 => "HLG",
        _ => return None,
    };
    Some(format!("RGB_D65_{primaries}_Rel_{curve}"))
}

/// Names colours as `cjxl` does, but with sRGB's curve instead of one that's misread.
#[must_use]
pub fn colour_space_with_srgb_curve(coordinates: &Coordinates) -> String {
    colour_space_of(coordinates, "SRG")
}

#[must_use]
pub fn colour_space_with_misread_curve(coordinates: &Coordinates, curve: MisreadCurve) -> String {
    match curve {
        MisreadCurve::Bt709 => colour_space_of(coordinates, "709"),
        MisreadCurve::Gamma(gamma) => colour_space_of(coordinates, &format!("g{}", decimal(gamma))),
    }
}

fn colour_space_of(coordinates: &Coordinates, curve: &str) -> String {
    let points = |points: &[u32]| {
        let points = points.iter().copied().map(decimal);
        points.collect::<Vec<_>>().join(";")
    };
    let white = points(&coordinates.white);
    let primaries = points(&coordinates.primaries);
    format!("RGB_{white}_{primaries}_Rel_{curve}")
}

fn decimal(hundred_thousandths: u32) -> String {
    let (whole, part) = (hundred_thousandths / 100_000, hundred_thousandths % 100_000);
    format!("{whole}.{part:05}")
}

#[must_use]
pub fn finds_patches_cheaply(exec: &impl Exec) -> bool {
    let version = read_output(exec, Tool::Cjxl, Tool::Cjxl.version_flag());
    version
        .ok()
        .and_then(|version| Version::find(&version))
        .is_some_and(|version| version >= FIRST_TO_FIND_PATCHES_CHEAPLY)
}

/// Encodes a GIF, JPEG, PAM, or PNG file, adding the colours and metadata that `cjxl` wouldn't find in
/// it.
pub fn encode<'a>(
    exec: &impl Exec,
    encoding: Encoding,
    source: &Path,
    colour_space: Option<&str>,
    metadata: impl IntoIterator<Item = (MetadataKind, &'a Path)>,
    storage: MetadataStorage,
    result: &Path,
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Cjxl.command());
    command
        .args([source, result])
        .args(encoding.flags())
        .args([THREADS, "--quiet"]);
    if let Some(colour_space) = colour_space {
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
    decode_to_pam(exec, result, &mut |bytes| measure.add(bytes))?;
    Ok(measure.dimensions())
}

/// Decodes to a PAM with its pixels as they were stored, but the right way up.
pub fn decode_to_pam(
    exec: &impl Exec,
    source: &Path,
    on_pam: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    run(exec, Tool::Djxl, decoding_to_pam(source), on_pam)
}

/// Decodes a lossy file to a PAM, with its colours converted to those named. `djxl` before 0.12 only
/// does that for a lossy one.
pub fn decode_to_pam_with_colours(
    exec: &impl Exec,
    source: &Path,
    colour_space: &str,
    pam: &Path,
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Djxl.command());
    command
        .args([source, pam])
        .args(["--output_format", "pam", THREADS, "--quiet"])
        .args(["--color_space", colour_space]);
    run(exec, Tool::Djxl, command, &mut |_| {})
}

/// As [`decode_to_pam`], and writes a profile of the colours that the file holds.
pub fn decode_to_pam_and_profile(
    exec: &impl Exec,
    source: &Path,
    profile: &Path,
    on_pam: &mut dyn FnMut(&[u8]),
) -> Result<(), ToolFailure> {
    let mut argument = OsString::from("--orig_icc_out=");
    argument.push(profile);
    let mut command = decoding_to_pam(source);
    command.arg(argument);
    run(exec, Tool::Djxl, command, on_pam)
}

/// Restores the JPEG that a file was repacked from, or fails if it can't be restored exactly.
pub fn restore_jpeg(exec: &impl Exec, source: &Path, jpeg: &Path) -> Result<(), ToolFailure> {
    run(exec, Tool::Djxl, restoring_jpeg(source, jpeg), &mut |_| {})
}

/// Whether the JPEG that's restored from an exact repack is the same as the one it was made from.
pub fn restores(exec: &impl Exec, repack: &Path, jpeg: &[u8]) -> Result<bool, ToolFailure> {
    let mut rest = Some(jpeg);
    let restoring = restoring_jpeg(repack, Path::new("-"));
    match run(exec, Tool::Djxl, restoring, &mut |bytes| {
        rest = rest.and_then(|rest| rest.strip_prefix(bytes));
    }) {
        Err(ToolFailure::Failed { .. }) => return Ok(false),
        ending => ending?,
    }
    Ok(rest == Some(&[]))
}

fn restoring_jpeg(source: &Path, jpeg: &Path) -> Command {
    let mut command = Command::new(Tool::Djxl.command());
    command
        .args([source, jpeg])
        .args(["--output_format", "jpeg", THREADS, "--quiet"])
        // Instead of failing, `djxl` would encode a new JPEG from the pixels. Only that reads the
        // colour space, so one that doesn't exist makes it fail.
        .args(["--color_space", "none"]);
    command
}

/// Decodes to an upright PNG, with its metadata, and with at least as many bits a channel as the file names
/// unless it's told how many.
pub fn decode_to_png(
    exec: &impl Exec,
    source: &Path,
    bits_per_channel: Option<u32>,
    png: &Path,
) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::Djxl.command());
    command
        .args([source, png])
        .args(["--output_format", "png", THREADS, "--quiet"]);
    if let Some(bits) = bits_per_channel {
        command.arg(format!("--bits_per_sample={bits}"));
    }
    run(exec, Tool::Djxl, command, &mut |_| {})
}

/// Encodes a GIF, JPEG, or PNG without losing any pixels, for `djxl` to decode. Nothing else reads all
/// of those.
pub fn encode_quickly(
    sampler: &Sampler<'_, impl Exec>,
    pixels: Sample<'_>,
) -> Result<Vec<u8>, ToolFailure> {
    let mut encoded = Vec::new();
    encode_sample(sampler, Encoding::Intermediate, pixels, &mut |bytes| {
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
    let (name, input) = sample.name_and_input();
    let mut command = Command::new(Tool::Cjxl.command());
    command
        .args([name, Path::new("-")])
        .args(encoding.flags())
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

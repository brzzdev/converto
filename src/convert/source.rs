use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use super::{Decoded, Failure};
use crate::check::{FailedCheck, Likeness};
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::plan::{BmpReason, Conversion, SkipReason, TiffReason};
use crate::replace::{Unfinished, WorkFolder};
use crate::scan::{
    self, Compression, Contents, Coordinates, Extra, Image, ImageColours, JpegColours, JxlColours,
    JxlCurve, JxlReading, MetadataKind, MetadataWithIptc, MisreadCurve, Orientation, PngMetadata,
    Range,
};
use crate::tools::ffmpeg::{self, Still};
use crate::tools::pam::{self, Comparison, Converter, ExactComparison, Measure, Picture};
use crate::tools::{Tool, ToolFailure, heif, jxl, webp};

/// One pixel with 24 bits.
const TINY_BMP: &[u8] = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\
    \x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x18\0\0\0\0\0\x04\0\0\0\
    \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
    \x20\x40\x80\0";
/// One grey pixel with 8 bits.
const TINY_TIFF: &[u8] = b"II*\0\x08\0\0\0\x09\0\
    \x00\x01\x03\0\x01\0\0\0\x01\0\0\0\
    \x01\x01\x03\0\x01\0\0\0\x01\0\0\0\
    \x02\x01\x03\0\x01\0\0\0\x08\0\0\0\
    \x03\x01\x03\0\x01\0\0\0\x01\0\0\0\
    \x06\x01\x03\0\x01\0\0\0\x01\0\0\0\
    \x11\x01\x04\0\x01\0\0\0\x7a\0\0\0\
    \x15\x01\x03\0\x01\0\0\0\x01\0\0\0\
    \x16\x01\x03\0\x01\0\0\0\x01\0\0\0\
    \x17\x01\x04\0\x01\0\0\0\x01\0\0\0\
    \0\0\0\0\x80";

/// What an encoder reads: the original, or a copy in a form that the encoder understands.
pub struct Source {
    /// XMP with fields added that a JPEG has only as IPTC.
    added_xmp: Option<AddedXmp>,
    /// The name of its colours, if the copy may not describe them.
    colour_space: Option<String>,
    /// Nothing if its pixels weren't converted to sRGB's curve.
    converted: Option<Converted>,
    copy: Option<Unfinished>,
    description: Description,
    /// Metadata that the encoder wouldn't find by itself, each in a file of its own.
    metadata: Vec<(MetadataKind, Unfinished)>,
    /// How a result made from this has to be turned.
    orientation: Orientation,
    original: PathBuf,
    /// Whether macOS would draw it wrongly in a JPEG XL. Only a JPEG can still need this, because its exact
    /// repack can't be stored as RGB.
    still_needs_rgb: bool,
}

struct Converted {
    coordinates: Coordinates,
    /// The result that macOS would misread, if that's what showed that they had to be converted.
    misread: Option<Unfinished>,
}

impl Converted {
    /// Only a PNG that says so without a profile is known to be misread before there's any result.
    const fn before(jxl_reading: JxlReading) -> Option<Self> {
        match jxl_reading {
            JxlReading::Misread { coordinates, .. } => Some(Self {
                coordinates,
                misread: None,
            }),
            _ => None,
        }
    }
}

/// What describes the colours that a lossy JPEG XL is made from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Description {
    /// One for grey, turned into one for RGB.
    GreyProfile,
    Other,
    /// Or nothing, if they're sRGB.
    Profile,
}

impl Description {
    fn of(image: Image, original: &Path) -> io::Result<Self> {
        let has_profile = match image {
            Image::Gif { .. } | Image::Jpeg { .. } | Image::Tiff { .. } | Image::WebP { .. } => {
                true
            }
            Image::Heic { colours, .. } => colours == ImageColours::Profile,
            Image::JpegXl {
                needs_rgb: true, ..
            } => return Ok(Self::GreyProfile),
            // macOS misreads any gamma in the original as well.
            Image::JpegXl { .. } => scan::jxl_colours(original)? == Some(JxlColours::Profile),
            Image::Png { jxl_reading, .. } => match jxl_reading {
                JxlReading::NeedsRgb(ImageColours::Profile)
                    if scan::png_chunks(original)?.contains(b"iCCP") =>
                {
                    return Ok(Self::GreyProfile);
                }
                reading => reading == JxlReading::DependsOnProfile,
            },
            // One with a profile is skipped.
            Image::Bmp { .. } => false,
        };
        Ok(if has_profile {
            Self::Profile
        } else {
            Self::Other
        })
    }
}

#[derive(Clone)]
pub struct AddedXmp {
    pub contents: Vec<u8>,
    /// Whether it replaces some that the original has.
    pub replaces_original: bool,
}

pub struct Compared {
    pub colours: Likeness,
    pub dimensions: Decoded,
    pub pixels: Likeness,
}

impl Source {
    pub fn prepare(
        exec: &impl Exec,
        conversion: &Conversion,
        with_iptc: Option<MetadataWithIptc>,
        work_folder: &WorkFolder,
    ) -> Result<Self, Failure> {
        let original = &conversion.original.path;
        let (found_with_iptc, mut added_xmp) = with_iptc.map_or((Vec::new(), None), |found| {
            let replaces_original = found.xmp.is_some();
            // An exact repack has to keep the JPEG's own.
            let is_exact_repack = conversion.format == ImageFormat::JxlLossless
                && matches!(conversion.image, Image::Jpeg { .. });
            let can_be_added = !replaces_original || !is_exact_repack;
            let xmp_with_iptc = found.xmp_with_iptc.ok().flatten();
            let added_xmp = xmp_with_iptc
                .filter(|_| can_be_added)
                .map(|contents| AddedXmp {
                    contents,
                    replaces_original,
                });
            (list(found.exif, found.xmp), added_xmp)
        });
        let mut colour_space = None;
        let mut converted = None;
        // Neither a WebP nor a JPEG XL takes its colours from EXIF data.
        let jpeg_with_profile = match conversion.image {
            Image::Jpeg {
                colours: JpegColours::AdobeRgb,
                ..
            } => Some(write(&scan::jpeg_with_adobe_rgb(original)?, work_folder)?),
            _ => None,
        };
        let (copy, mut metadata) = match (conversion.format, conversion.image) {
            // `gif2webp` finds the metadata by itself.
            _ if conversion.is_gif_to_webp() => (None, Vec::new()),
            (_, Image::Bmp { has_opacity, .. }) => {
                prepare_bmp(exec, original, has_opacity, work_folder)?
            }
            (_, Image::Gif { .. }) => {
                let metadata = scan::gif_metadata(original)?;
                (None, without_grey_profile(metadata))
            }
            (_, Image::Heic { colours, .. }) => {
                if let ImageColours::Numbered { curve, primaries } = colours {
                    colour_space = jxl::colour_space(primaries, curve);
                }
                prepare_heic(exec, conversion, work_folder)?
            }
            (_, Image::JpegXl { .. }) => prepare_jpeg_xl(exec, conversion, work_folder)?,
            (ImageFormat::Webp, Image::Jpeg { orientation, .. }) => {
                let jpeg = jpeg_with_profile
                    .as_ref()
                    .map_or(&**original, Unfinished::path);
                let (copy, mut metadata) = turn_upright(exec, jpeg, orientation, work_folder)?;
                add(&mut metadata, found_with_iptc);
                (copy.or(jpeg_with_profile), metadata)
            }
            (ImageFormat::Webp, Image::Png { .. }) => {
                prepare_png_for_webp(exec, conversion, work_folder)?
            }
            (ImageFormat::Webp, Image::WebP { orientation, .. }) => {
                turn_upright(exec, original, orientation, work_folder)?
            }
            (ImageFormat::Jxl, Image::Jpeg { .. }) => (jpeg_with_profile, found_with_iptc),
            (ImageFormat::Jxl | ImageFormat::JxlLossless, Image::WebP { .. }) => {
                let png = work_folder.create_unfinished()?;
                webp::decode_to_png(exec, original, png.path())?;
                let metadata = scan::webp_metadata(original)?;
                (Some(png), without_grey_profile(metadata))
            }
            (ImageFormat::Jxl | ImageFormat::JxlLossless, Image::Png { jxl_reading, .. }) => {
                converted = Converted::before(jxl_reading);
                colour_space = colour_space_of_png(jxl_reading);
                prepare_png(exec, conversion, jxl_reading, work_folder)?
            }
            (_, Image::Tiff { orientation, .. }) => {
                let (copy, mut metadata) =
                    prepare_tiff(exec, conversion, orientation, work_folder)?;
                add(&mut metadata, found_with_iptc);
                (copy, metadata)
            }
            // An exact repack keeps a JPEG's metadata by itself.
            (ImageFormat::JxlLossless, Image::Jpeg { .. }) => (jpeg_with_profile, Vec::new()),
        };

        // No result needs the rotation. An app that follows it in a JPEG XL would turn a picture that
        // `djxl` or macOS has already turned.
        for (kind, contents) in &mut metadata {
            if *kind == MetadataKind::Xmp {
                contents.truncate(scan::xmp_without_padding(contents).len());
                scan::reset_xmp_orientation(contents)?;
            }
        }
        // `webpmux` refuses an empty file.
        metadata.retain(|(_, contents)| !contents.is_empty());
        if let Some(AddedXmp { contents, .. }) = &mut added_xmp {
            scan::reset_xmp_orientation(contents)?;
            add(&mut metadata, [(MetadataKind::Xmp, contents.clone())]);
        }

        Ok(Self {
            added_xmp,
            colour_space,
            converted,
            copy,
            description: Description::of(conversion.image, original)?,
            metadata: write_each(metadata, work_folder)?,
            orientation: orientation_in_result(conversion.format, conversion.image),
            original: original.clone(),
            still_needs_rgb: conversion.needs_rgb()
                && matches!(conversion.image, Image::Jpeg { .. }),
        })
    }

    pub fn path(&self) -> &Path {
        self.copy.as_ref().map_or(&self.original, Unfinished::path)
    }

    pub fn original(&self) -> &Path {
        &self.original
    }

    pub const fn still_needs_rgb(&self) -> bool {
        self.still_needs_rgb
    }

    pub const fn added_xmp(&self) -> Option<&AddedXmp> {
        self.added_xmp.as_ref()
    }

    pub fn into_added_xmp(self) -> Option<Vec<u8>> {
        self.added_xmp.map(|xmp| xmp.contents)
    }

    pub fn colour_space(&self) -> Option<&str> {
        self.colour_space.as_deref()
    }

    pub fn metadata(&self) -> impl Iterator<Item = (MetadataKind, &Path)> {
        self.metadata
            .iter()
            .map(|(kind, file)| (*kind, file.path()))
    }

    /// Tells how macOS reads a lossy JPEG XL made from this, or gives nothing if it's described in a
    /// way that converto doesn't know.
    pub fn reading_of(&self, result: &Path) -> io::Result<Option<JxlReading>> {
        if self.description == Description::Other {
            return Ok(Some(JxlReading::ReadProperly));
        }
        let colours = scan::jxl_colours(result)?;
        Ok(colours.map(|colours| match colours {
            // Only its darkest tones change.
            _ if self.description == Description::Profile && colours.are_adobe_rgb() => {
                JxlReading::ReadProperly
            }
            JxlColours::Described { coordinates, curve } => JxlReading::of(curve, coordinates),
            JxlColours::Profile => JxlReading::DependsOnProfile,
        }))
    }

    /// Makes a file without losing anything, for `djxl` to decode.
    pub fn encode_for_djxl(
        &self,
        exec: &impl Exec,
        work_folder: &WorkFolder,
    ) -> Result<Unfinished, Failure> {
        encode_for_djxl(
            exec,
            self.path(),
            self.colour_space(),
            self.metadata(),
            self.orientation,
            work_folder,
        )
    }

    /// Copies grey pixels as red, green, and blue.
    pub fn copy_as_rgb(&self, exec: &impl Exec, work_folder: &WorkFolder) -> Result<Self, Failure> {
        let decodable = self.encode_for_djxl(exec, work_folder)?;
        let copying = match scan::jxl_colours(decodable.path())? {
            Some(JxlColours::Described {
                curve: JxlCurve::Srgb,
                ..
            }) => Copying::Unchanged,
            _ => Copying::WithProfile,
        };
        let (copy, metadata) = copy_as_rgb(exec, decodable.path(), copying, work_folder)?;
        Ok(Self {
            added_xmp: self.added_xmp.clone(),
            colour_space: None,
            converted: None,
            copy,
            description: Description::GreyProfile,
            metadata: write_each(metadata, work_folder)?,
            orientation: Orientation::UPRIGHT,
            original: self.original.clone(),
            still_needs_rgb: false,
        })
    }

    /// Copies the pixels to sRGB's curve.
    pub fn convert_to_srgb_curve(
        &self,
        exec: &impl Exec,
        curve: MisreadCurve,
        coordinates: Coordinates,
        decodable: &Path,
        misread: Unfinished,
        work_folder: &WorkFolder,
    ) -> Result<Self, Failure> {
        let copying = Copying::FromCurve(curve);
        let (copy, metadata) = copy_as_rgb(exec, decodable, copying, work_folder)?;
        Ok(Self {
            added_xmp: self.added_xmp.clone(),
            colour_space: Some(jxl::colour_space_with_srgb_curve(&coordinates)),
            converted: Some(Converted {
                coordinates,
                misread: Some(misread),
            }),
            copy,
            description: Description::Other,
            metadata: write_each(metadata, work_folder)?,
            orientation: Orientation::UPRIGHT,
            original: self.original.clone(),
            still_needs_rgb: false,
        })
    }

    /// Whether something went wrong when the original's pixels were converted to sRGB's curve.
    pub fn has_wrong_copy(&self, exec: &impl Exec, image: Image) -> Result<bool, Failure> {
        if self.converted.is_none() {
            return Ok(false);
        }
        let Some(mut expected) = expected_pixels(exec, image, &self.original)? else {
            return Ok(false);
        };
        let mut copy = BufReader::new(File::open(self.path())?);
        loop {
            let bytes = copy.fill_buf()?;
            if bytes.is_empty() {
                return Ok(!expected.is_same());
            }
            expected.add(bytes);
            let length = bytes.len();
            copy.consume(length);
        }
    }

    pub fn compare_orientation(&self, result: &Path) -> io::Result<Likeness> {
        has_orientation(result, self.orientation).map(Likeness::of)
    }

    /// Decodes a whole result, and compares it with any pixels given and any that were converted to
    /// sRGB's curve.
    pub fn compare(
        &self,
        exec: &impl Exec,
        result: &Path,
        mut exact: Option<ExactComparison>,
        work_folder: &WorkFolder,
    ) -> Result<Option<Compared>, Failure> {
        let mut converted = match &self.converted {
            Some(converted) => Some(self.compare_with(exec, converted, work_folder)?),
            None if exact.is_none() => return Ok(None),
            None => None,
        };

        let mut measure = Measure::default();
        let mut read = Ok(());
        let decoded = jxl::decode_to_pam(exec, result, &mut |bytes| {
            measure.add(bytes);
            if let Some(exact) = &mut exact {
                exact.add(bytes);
            }
            if let Some(converted) = &mut converted
                && read.is_ok()
            {
                read = converted.add(bytes);
            }
        });
        read?;
        let has_right_colours = match (&self.converted, converted) {
            (Some(Converted { coordinates, .. }), Some(converted)) => {
                let has_coordinates = matches!(
                    scan::jxl_colours(result)?,
                    Some(JxlColours::Described { coordinates: Some(described), curve: JxlCurve::Srgb })
                        if described.look_the_same_as(coordinates)
                );
                converted.matches() && has_coordinates
            }
            _ => true,
        };
        Ok(Some(Compared {
            colours: Likeness::of(has_right_colours),
            dimensions: decoded.map(|()| measure.dimensions()),
            pixels: Likeness::of(exact.is_none_or(|exact| exact.is_same())),
        }))
    }

    /// `djxl` converts the misread result by itself, so a mistake in converto's own conversion shows.
    fn compare_with(
        &self,
        exec: &impl Exec,
        converted: &Converted,
        work_folder: &WorkFolder,
    ) -> Result<Comparison<BufReader<File>>, Failure> {
        let mut converted_by_djxl = None;
        if let Some(misread) = &converted.misread {
            let pam = work_folder.create_unfinished()?;
            let colour_space = jxl::colour_space_with_srgb_curve(&converted.coordinates);
            jxl::decode_to_pam_with_colours(exec, misread.path(), &colour_space, pam.path())?;
            converted_by_djxl = Some(pam);
        }
        let expected = converted_by_djxl
            .as_ref()
            .map_or(self.path(), Unfinished::path);
        Ok(Comparison::new(BufReader::new(File::open(expected)?))?)
    }
}

/// Only `cjxl` is given pixels that aren't upright, and it stores how to turn them.
const fn orientation_in_result(format: ImageFormat, original: Image) -> Orientation {
    match (format, original) {
        (ImageFormat::Webp, _)
        // `djxl` turns these when they're copied.
        | (
            _,
            Image::JpegXl { .. }
            | Image::Png {
                jxl_reading: JxlReading::Misread { .. } | JxlReading::NeedsRgb(_),
                ..
            },
        ) => Orientation::UPRIGHT,
        _ => original.orientation(),
    }
}

fn has_orientation(encoded: &Path, expected: Orientation) -> io::Result<bool> {
    Ok(matches!(
        scan::identify(encoded)?,
        Contents::Image(image)
            if image.orientation() == expected
                && image.features().extra != Some(Extra::UnclearRotation)
    ))
}

/// Reads the pixels that a lossless JPEG XL should have, if its original is a BMP, PNG, TIFF, or WebP.
/// They come from the original itself, so that nothing lost in making a copy goes unnoticed.
pub fn expected_pixels(
    exec: &impl Exec,
    image: Image,
    original: &Path,
) -> Result<Option<ExactComparison>, Failure> {
    let (picture, orientation, curve) = match image {
        Image::Bmp { .. } => (pam::read_bmp(original)??, Orientation::UPRIGHT, None),
        Image::Png {
            jxl_reading,
            orientation,
            ..
        } => {
            let curve = match jxl_reading {
                JxlReading::Misread { curve, .. } => Some(curve),
                _ => None,
            };
            (pam::read_png(original)?, orientation, curve)
        }
        Image::Tiff { orientation, .. } => (pam::read_tiff(original)?, orientation, None),
        Image::WebP { orientation, .. } => {
            (webp::decode_picture(exec, original)?, orientation, None)
        }
        _ => return Ok(None),
    };
    Ok(Some(ExactComparison::new(picture, orientation, curve)))
}

fn write_each(
    metadata: Vec<(MetadataKind, Vec<u8>)>,
    work_folder: &WorkFolder,
) -> io::Result<Vec<(MetadataKind, Unfinished)>> {
    metadata
        .into_iter()
        .map(|(kind, contents)| Ok((kind, write(&contents, work_folder)?)))
        .collect()
}

/// A GIF or WebP can carry a profile for grey pictures, which `cjxl` refuses beside its RGB pixels
/// and image viewers ignore.
fn without_grey_profile(mut metadata: Metadata) -> Metadata {
    metadata.retain(|(kind, contents)| {
        *kind != MetadataKind::ColourProfile || scan::describes_rgb(contents)
    });
    metadata
}

type Metadata = Vec<(MetadataKind, Vec<u8>)>;

/// Adds metadata in place of any of the same kinds.
fn add(metadata: &mut Metadata, added: impl IntoIterator<Item = (MetadataKind, Vec<u8>)>) {
    for (kind, contents) in added {
        metadata.retain(|(found, _)| *found != kind);
        metadata.push((kind, contents));
    }
}

fn list(exif: Option<Vec<u8>>, xmp: Option<Vec<u8>>) -> Metadata {
    let exif = exif.map(|exif| (MetadataKind::Exif, exif));
    let xmp = xmp.map(|xmp| (MetadataKind::Xmp, xmp));
    exif.into_iter().chain(xmp).collect()
}

/// Finds what an encoder could pass over. `cwebp` from before 1.6 reads EXIF data only from text
/// chunks, `cjxl` can choose another chunk than macOS does, and both leave out some XMP that's long or
/// laid out in an unusual way.
fn metadata_in_png(png: &Path) -> Result<Metadata, Failure> {
    let PngMetadata { exif, xmp } = scan::png_metadata(png)??;
    Ok(list(exif, xmp))
}

/// A copy for the encoder, if it needs one, and the metadata to go with it.
type Prepared = (Option<Unfinished>, Metadata);

fn prepare_heic(
    exec: &impl Exec,
    conversion: &Conversion,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let png = work_folder.create_unfinished_png()?;
    heif::decode_to_png(exec, &conversion.original.path, png.path())?;
    let chunks = scan::png_chunks(png.path())?;
    let metadata = metadata_in_png(png.path())?;
    let found_exif = metadata
        .iter()
        .any(|(kind, contents)| *kind == MetadataKind::Exif && scan::is_exif(contents));
    // It succeeds even if it refused some of these, or didn't understand them.
    let lost = match conversion.image {
        _ if chunks.last() != Some(b"IEND") => "some pixels",
        Image::Heic {
            colours: ImageColours::Profile,
            ..
        } if !chunks.contains(b"iCCP") => "the colour profile",
        Image::Heic { has_exif: true, .. } if !found_exif => "the EXIF data",
        Image::Heic { has_xmp: true, .. } if !chunks.contains(b"iTXt") => "the XMP",
        _ => return Ok((Some(png), metadata)),
    };
    Err(ToolFailure::Failed {
        errors: format!("it left out {lost}"),
        tool: Tool::HeifDec,
    }
    .into())
}

/// `cjxl` reads JPEG XL itself, but before 0.12 it can turn a rotated picture twice.
fn prepare_jpeg_xl(
    exec: &impl Exec,
    conversion: &Conversion,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let png = work_folder.create_unfinished()?;
    // An exact repack can name more than its JPEG has.
    let bits_per_channel = match conversion.image {
        Image::JpegXl {
            compression: Compression::RepackedJpeg,
            features,
            ..
        } => Some(features.bits_per_channel),
        _ => None,
    };
    let original = &conversion.original.path;
    jxl::decode_to_png(exec, original, bits_per_channel, png.path())?;
    // Its header doesn't always show that its profile is HDR.
    if conversion.format == ImageFormat::Webp
        && let Contents::Image(image) = scan::identify(png.path())?
        && image.features().range == Range::High
    {
        return Err(Failure::Unsuitable(SkipReason::HdrForWebP));
    }
    let metadata = metadata_in_png(png.path())?;
    if conversion.needs_rgb() {
        let metadata = write_each(metadata, work_folder)?;
        let decodable = encode_for_djxl(
            exec,
            png.path(),
            None,
            metadata.iter().map(|(kind, file)| (*kind, file.path())),
            Orientation::UPRIGHT,
            work_folder,
        )?;
        return copy_as_rgb(exec, decodable.path(), Copying::WithProfile, work_folder);
    }
    Ok((Some(png), metadata))
}

fn prepare_bmp(
    exec: &impl Exec,
    original: &Path,
    has_opacity: bool,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let picture = pam::read_bmp(original)??;
    let still = Still::Bmp { has_opacity };
    let copy = decode_checked(exec, still, original, picture, work_folder)?;
    Ok((Some(copy), list(scan::bmp_exif(original)??, None)))
}

fn prepare_tiff(
    exec: &impl Exec,
    conversion: &Conversion,
    orientation: Orientation,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    const UNREADABLE: SkipReason = SkipReason::Tiff(TiffReason::Decodings);

    let original = &conversion.original.path;
    let picture = pam::read_tiff(original)?;
    let mut copy = decode_checked(exec, Still::Tiff, original, picture, work_folder)?;
    if conversion.format == ImageFormat::Webp && orientation != Orientation::UPRIGHT {
        let picture = Picture::parse(fs::read(copy.path())?);
        let picture = picture.ok_or(Failure::Unsuitable(UNREADABLE))?;
        copy = write_upright(&picture, orientation, work_folder)?;
    }
    let mut profile = scan::tiff_profile(original)??;
    if conversion.needs_rgb() {
        let rgb = work_folder.create_unfinished()?;
        let mut converter = Converter::new(None, BufWriter::new(File::create(rgb.path())?));
        converter.add(&fs::read(copy.path())?)?;
        converter.finish()?;
        copy = rgb;
        profile = profile.map(|grey| rgb_profile(&grey)).transpose()?;
    }
    let profile = profile.map(|profile| (MetadataKind::ColourProfile, profile));
    Ok((Some(copy), profile.into_iter().collect()))
}

/// Copies the pixels that `ffmpeg` finds, unless they differ from what another decoder found. If it's
/// `ffmpeg` that doesn't work, it fails on a tiny picture too.
fn decode_checked(
    exec: &impl Exec,
    still: Still,
    original: &Path,
    expected: Picture,
    work_folder: &WorkFolder,
) -> Result<Unfinished, Failure> {
    if let Ok(copy) = decode_exactly(exec, still, original, expected, work_folder)? {
        return Ok(copy);
    }
    let (tiny, expected, differs) = match still {
        Still::Bmp { .. } => {
            let tiny = write(TINY_BMP, work_folder)?;
            let expected = pam::read_bmp(tiny.path())??;
            (tiny, expected, SkipReason::Bmp(BmpReason::Decodings))
        }
        Still::Tiff => {
            let tiny = write(TINY_TIFF, work_folder)?;
            let expected = pam::read_tiff(tiny.path())?;
            (tiny, expected, SkipReason::Tiff(TiffReason::Decodings))
        }
    };
    decode_exactly(exec, still, tiny.path(), expected, work_folder)??;
    Err(Failure::Unsuitable(differs))
}

/// Gives why there's no copy if `ffmpeg` fails, or finds other pixels than it should.
fn decode_exactly(
    exec: &impl Exec,
    still: Still,
    original: &Path,
    expected: Picture,
    work_folder: &WorkFolder,
) -> Result<Result<Unfinished, ToolFailure>, Failure> {
    let mut comparison = ExactComparison::new(expected, Orientation::UPRIGHT, None);
    let copy = work_folder.create_unfinished()?;
    let mut output = BufWriter::new(File::create(copy.path())?);
    let mut written = Ok(());
    let decoded = ffmpeg::decode(exec, still, original, &mut |bytes| {
        comparison.add(bytes);
        if written.is_ok() {
            written = output.write_all(bytes);
        }
    });
    match decoded {
        Err(failure @ ToolFailure::Failed { .. }) => return Ok(Err(failure)),
        ending => ending?,
    }
    written?;
    output.flush()?;
    if !comparison.is_same() {
        return Ok(Err(ToolFailure::Failed {
            errors: "it decoded a picture wrongly".to_owned(),
            tool: Tool::Ffmpeg,
        }));
    }
    Ok(Ok(copy))
}

/// Names a PNG's colours, if its pixels go into a copy that doesn't describe them.
fn colour_space_of_png(reading: JxlReading) -> Option<String> {
    let colours = match reading {
        JxlReading::Misread { coordinates, .. } => {
            return Some(jxl::colour_space_with_srgb_curve(&coordinates));
        }
        JxlReading::NeedsRgb(colours) => colours,
        _ => return None,
    };
    match colours {
        ImageColours::Numbered { curve, primaries } => jxl::colour_space(primaries, curve),
        ImageColours::Profile | ImageColours::Undescribed => None,
        ImageColours::Standard => Some(jxl::colour_space_with_srgb_curve(&Coordinates::SRGB)),
    }
}

fn prepare_png(
    exec: &impl Exec,
    conversion: &Conversion,
    reading: JxlReading,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let original = &conversion.original.path;
    let copy = scan::png_for_jxl(original, conversion.image)?
        .map(|png| write(&png, work_folder))
        .transpose()?;
    let original = copy.as_ref().map_or(&**original, Unfinished::path);
    let metadata = metadata_in_png(original)?;
    let copying = match reading {
        JxlReading::Misread { curve, .. } => Copying::FromCurve(curve),
        JxlReading::DependsOnProfile
        | JxlReading::MisreadOriginal
        | JxlReading::MisreadWithCoordinates
        | JxlReading::ReadProperly => {
            return Ok((copy, metadata));
        }
        JxlReading::OfSrgb => {
            // macOS shows a JPEG XL too bright if it holds sRGB's gamma instead of its name.
            let copy = write(&scan::png_marked_as_srgb(original)?, work_folder)?;
            return Ok((Some(copy), metadata));
        }
        JxlReading::NeedsRgb(ImageColours::Profile | ImageColours::Undescribed) => {
            Copying::WithProfile
        }
        JxlReading::NeedsRgb(_) => Copying::Unchanged,
    };
    let metadata = write_each(metadata, work_folder)?;
    let metadata = metadata.iter().map(|(kind, file)| (*kind, file.path()));
    let orientation = conversion.image.orientation();
    let decodable = encode_for_djxl(exec, original, None, metadata, orientation, work_folder)?;
    copy_as_rgb(exec, decodable.path(), copying, work_folder)
}

fn prepare_png_for_webp(
    exec: &impl Exec,
    conversion: &Conversion,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let original = &conversion.original.path;
    let without_profile = match conversion.image {
        Image::Png {
            has_unused_profile: true,
            ..
        } => Some(write(&scan::png_without_profile(original)?, work_folder)?),
        _ => None,
    };
    let png = without_profile
        .as_ref()
        .map_or(&**original, Unfinished::path);
    let orientation = conversion.image.orientation();
    let (upright, mut metadata) = turn_upright(exec, png, orientation, work_folder)?;
    add(&mut metadata, metadata_in_png(original)?);
    Ok((upright.or(without_profile), metadata))
}

#[derive(Clone, Copy)]
enum Copying {
    /// To sRGB's curve.
    FromCurve(MisreadCurve),
    Unchanged,
    /// Without changing the levels, but with a profile that describes them.
    WithProfile,
}

/// Turns a GIF, JPEG, PAM, or PNG into a file that keeps everything. Only `cjxl` reads every kind of PNG
/// without applying the gamma or losing depth.
fn encode_for_djxl<'a>(
    exec: &impl Exec,
    source: &Path,
    colour_space: Option<&str>,
    metadata: impl IntoIterator<Item = (MetadataKind, &'a Path)>,
    orientation: Orientation,
    work_folder: &WorkFolder,
) -> Result<Unfinished, Failure> {
    let decodable = work_folder.create_unfinished()?;
    jxl::encode(
        exec,
        jxl::Encoding::Intermediate,
        source,
        colour_space,
        metadata,
        jxl::MetadataStorage::Plain,
        decodable.path(),
    )?;
    if !has_orientation(decodable.path(), orientation)? {
        return Err(FailedCheck::Turned.into());
    }
    Ok(decodable)
}

/// Describes the pixels of a lossy JPEG XL with the gamma that macOS draws them with, instead of BT.709's
/// curve.
pub fn describe_as_drawn(
    exec: &impl Exec,
    jxl: &Path,
    coordinates: &Coordinates,
    work_folder: &WorkFolder,
) -> Result<Unfinished, Failure> {
    let [stored, drawn] = [MisreadCurve::Bt709, MisreadCurve::BT_709_AS_DRAWN]
        .map(|curve| jxl::colour_space_with_misread_curve(coordinates, curve));
    let pam = work_folder.create_unfinished()?;
    jxl::decode_to_pam_with_colours(exec, jxl, &stored, pam.path())?;
    let described = work_folder.create_unfinished()?;
    jxl::encode(
        exec,
        jxl::Encoding::Lossy,
        pam.path(),
        Some(&drawn),
        [],
        jxl::MetadataStorage::Plain,
        described.path(),
    )?;
    Ok(described)
}

/// Whether macOS can open a JPEG XL, going by any profile that it keeps.
pub fn can_be_opened(
    exec: &impl Exec,
    jxl: &Path,
    work_folder: &WorkFolder,
) -> Result<bool, Failure> {
    if scan::jxl_colours(jxl)? != Some(JxlColours::Profile) {
        return Ok(true);
    }
    let profile = read_profile(exec, jxl, work_folder)?;
    Ok(scan::profile_can_be_kept_in_jxl(&profile))
}

/// Reads the profile that a JPEG XL keeps.
pub fn read_profile(
    exec: &impl Exec,
    jxl: &Path,
    work_folder: &WorkFolder,
) -> Result<Vec<u8>, Failure> {
    let profile = work_folder.create_unfinished()?;
    jxl::decode_to_pam_and_profile(exec, jxl, profile.path(), &mut |_| {})?;
    Ok(fs::read(profile.path())?)
}

/// Copies the pixels as red, green, and blue, the right way up, and finds the metadata to go with them.
fn copy_as_rgb(
    exec: &impl Exec,
    decodable: &Path,
    copying: Copying,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let pam = work_folder.create_unfinished()?;
    let output = BufWriter::new(File::create(pam.path())?);
    let curve = match copying {
        Copying::FromCurve(curve) => Some(curve),
        Copying::Unchanged | Copying::WithProfile => None,
    };
    let mut converter = Converter::new(curve, output);
    let mut written = Ok(());
    let mut on_pam = |bytes: &[u8]| {
        if written.is_ok() {
            written = converter.add(bytes);
        }
    };
    let mut profile = None;
    if matches!(copying, Copying::WithProfile) {
        let grey = work_folder.create_unfinished()?;
        jxl::decode_to_pam_and_profile(exec, decodable, grey.path(), &mut on_pam)?;
        profile = Some(rgb_profile(&fs::read(grey.path())?)?);
    } else {
        jxl::decode_to_pam(exec, decodable, &mut on_pam)?;
    }
    written?;
    if converter.finish()?.is_none() {
        return Err(ToolFailure::Failed {
            errors: "it left out some pixels".to_owned(),
            tool: Tool::Djxl,
        }
        .into());
    }

    let mut metadata = scan::jxl_metadata(decodable)?;
    for (kind, contents) in &mut metadata {
        if *kind == MetadataKind::Exif {
            scan::reset_orientation(contents);
        }
    }
    metadata.extend(profile.map(|profile| (MetadataKind::ColourProfile, profile)));
    Ok((Some(pam), metadata))
}

fn rgb_profile(grey: &[u8]) -> Result<Vec<u8>, Failure> {
    scan::grey_profile_as_rgb(grey).ok_or(Failure::GreyProfile)
}

fn write(contents: &[u8], work_folder: &WorkFolder) -> io::Result<Unfinished> {
    let file = work_folder.create_unfinished()?;
    fs::write(file.path(), contents)?;
    Ok(file)
}

/// Copies the pixels the right way up, because some browsers ignore a WebP's rotation tag. An
/// original that's already upright needs no copy.
fn turn_upright(
    exec: &impl Exec,
    original: &Path,
    orientation: Orientation,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    if orientation == Orientation::UPRIGHT {
        return Ok((None, Vec::new()));
    }
    let unturned = work_folder.create_unfinished()?;
    webp::encode(
        exec,
        webp::Encoding::Intermediate,
        original,
        [],
        unturned.path(),
    )?;
    let picture = webp::decode_picture(exec, unturned.path())?;
    let upright = write_upright(&picture, orientation, work_folder)?;
    Ok((Some(upright), scan::webp_metadata(unturned.path())?))
}

fn write_upright(
    picture: &Picture,
    orientation: Orientation,
    work_folder: &WorkFolder,
) -> io::Result<Unfinished> {
    let upright = work_folder.create_unfinished()?;
    let mut output = BufWriter::new(File::create(upright.path())?);
    picture.write_upright(orientation, &mut output)?;
    output.flush()?;
    Ok(upright)
}

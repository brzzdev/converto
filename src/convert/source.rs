use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use super::{Decoded, Failure};
use crate::check::Colours;
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::plan::Conversion;
use crate::replace::{Unfinished, WorkFolder};
use crate::scan::{
    self, Coordinates, Image, ImageColours, JpegXmp, JxlReading, MetadataKind, Orientation,
};
use crate::tools::pam::{Comparison, Converter};
use crate::tools::{Tool, ToolFailure, heif, jxl, webp};

/// What an encoder reads: the original, or a copy in a form that the encoder understands.
pub struct Source {
    /// XMP with fields added that a JPEG has only as IPTC.
    added_xmp: Option<AddedXmp>,
    /// The name of its colours, if the copy may not describe them.
    colour_space: Option<String>,
    /// Where its colours are, if its pixels were converted to sRGB's curve.
    converted_coordinates: Option<Coordinates>,
    copy: Option<Unfinished>,
    /// Metadata that the encoder wouldn't find by itself, each in a file of its own.
    metadata: Vec<(MetadataKind, Unfinished)>,
    original: PathBuf,
}

pub struct AddedXmp {
    pub contents: Vec<u8>,
    /// Whether it replaces some that the original has.
    pub replaces_original: bool,
}

pub struct Compared {
    pub colours: Colours,
    pub dimensions: Decoded,
}

impl Source {
    pub fn prepare(
        exec: &impl Exec,
        conversion: &Conversion,
        xmp: Option<JpegXmp>,
        work_folder: &WorkFolder,
    ) -> Result<Self, Failure> {
        let original = &conversion.original.path;
        let (original_xmp, with_iptc) =
            xmp.map_or((None, None), |xmp| (xmp.original, xmp.with_iptc.ok()));
        let added_xmp = with_iptc.flatten().map(|contents| AddedXmp {
            contents,
            replaces_original: original_xmp.is_some(),
        });
        let mut colour_space = None;
        let mut converted_coordinates = None;
        let (copy, mut metadata) = match (conversion.format, conversion.image) {
            // `gif2webp` finds the metadata by itself.
            _ if conversion.is_gif_to_webp() => (None, Vec::new()),
            (_, Image::Gif { .. }) => {
                let metadata = scan::gif_metadata(original)?;
                (None, without_grey_profile(metadata))
            }
            (
                format,
                Image::Heic {
                    colours: described,
                    has_exif,
                    has_xmp,
                    ..
                },
            ) => {
                if let ImageColours::Numbered { curve, primaries } = described {
                    colour_space = jxl::colour_space(primaries, curve);
                }
                let png = work_folder.create_unfinished_png()?;
                heif::decode_to_png(exec, original, png.path())?;
                let chunks = scan::png_chunks(png.path())?;
                let exif = scan::png_exif(png.path())?.filter(|exif| scan::is_exif(exif));
                // It succeeds even if it refused some of these, or didn't understand them.
                for (is_lost, name) in [
                    (chunks.last() != Some(b"IEND"), "some pixels"),
                    (
                        described == ImageColours::Profile && !chunks.contains(b"iCCP"),
                        "the colour profile",
                    ),
                    (has_exif && exif.is_none(), "the EXIF data"),
                    (has_xmp && !chunks.contains(b"iTXt"), "the XMP"),
                ] {
                    if is_lost {
                        return Err(ToolFailure::Failed {
                            errors: format!("it left out {name}"),
                            tool: Tool::HeifDec,
                        }
                        .into());
                    }
                }
                let exif = exif.filter(|_| format == ImageFormat::Webp);
                let exif = exif.map(|exif| (MetadataKind::Exif, exif));
                (Some(png), exif.into_iter().collect())
            }
            (_, Image::JpegXl { .. }) => prepare_jpeg_xl(exec, conversion, work_folder)?,
            (
                ImageFormat::Webp,
                Image::Jpeg { orientation, .. } | Image::WebP { orientation, .. },
            ) => turn_upright(exec, original, orientation, work_folder)?,
            (ImageFormat::Webp, Image::Png { orientation, .. }) => {
                let (copy, mut metadata) = turn_upright(exec, original, orientation, work_folder)?;
                // `cwebp` from before 1.6 passes over EXIF data that isn't in a text chunk.
                if let Some(mut exif) = scan::png_exif(original)? {
                    scan::reset_orientation(&mut exif);
                    metadata.retain(|(kind, _)| *kind != MetadataKind::Exif);
                    metadata.push((MetadataKind::Exif, exif));
                }
                (copy, metadata)
            }
            (ImageFormat::Jxl, Image::Jpeg { .. }) => {
                let xmp = original_xmp.map(|xmp| (MetadataKind::Xmp, xmp));
                (None, xmp.into_iter().collect())
            }
            (ImageFormat::Jxl | ImageFormat::JxlLossless, Image::WebP { .. }) => {
                let png = work_folder.create_unfinished()?;
                webp::decode_to_png(exec, original, png.path())?;
                let metadata = scan::webp_metadata(original)?;
                (Some(png), without_grey_profile(metadata))
            }
            (ImageFormat::Jxl | ImageFormat::JxlLossless, Image::Png { jxl_reading, .. }) => {
                converted_coordinates = jxl_reading.coordinates_to_keep();
                colour_space = colour_space_of_png(jxl_reading);
                prepare_png(exec, original, jxl_reading, work_folder)?
            }
            // An exact repack keeps a JPEG's metadata by itself.
            (ImageFormat::JxlLossless, Image::Jpeg { .. }) => (None, Vec::new()),
        };

        if let Some(AddedXmp { contents, .. }) = &added_xmp {
            metadata.retain(|(kind, _)| *kind != MetadataKind::Xmp);
            metadata.push((MetadataKind::Xmp, contents.clone()));
        }

        Ok(Self {
            added_xmp,
            colour_space,
            converted_coordinates,
            copy,
            metadata: write_each(metadata, work_folder)?,
            original: original.clone(),
        })
    }

    pub fn path(&self) -> &Path {
        self.copy.as_ref().map_or(&self.original, Unfinished::path)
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

    /// Decodes a whole result and compares it with the pixels it was made from, if they had to be
    /// converted first.
    pub fn compare(&self, exec: &impl Exec, result: &Path) -> Result<Option<Compared>, Failure> {
        let Some(coordinates) = &self.converted_coordinates else {
            return Ok(None);
        };
        let mut comparison = Comparison::new(BufReader::new(File::open(self.path())?))?;
        let mut read = Ok(());
        let decoded = jxl::decode_to_pam(exec, result, &mut |bytes| {
            if read.is_ok() {
                read = comparison.add(bytes);
            }
        });
        read?;
        let described = scan::jxl_coordinates_on_srgb_curve(result)?;
        let is_same = comparison.matches()
            && described.is_some_and(|described| described.look_the_same_as(coordinates));
        Ok(Some(Compared {
            colours: if is_same {
                Colours::Same
            } else {
                Colours::Different
            },
            dimensions: decoded.map(|()| comparison.dimensions()),
        }))
    }
}

fn write_each(
    metadata: Vec<(MetadataKind, Vec<u8>)>,
    work_folder: &WorkFolder,
) -> io::Result<Vec<(MetadataKind, Unfinished)>> {
    metadata
        .into_iter()
        .map(|(kind, contents)| {
            let file = work_folder.create_unfinished()?;
            fs::write(file.path(), contents)?;
            Ok((kind, file))
        })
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

/// A copy for the encoder, if it needs one, and the metadata to go with it.
type Prepared = (Option<Unfinished>, Metadata);

/// `cjxl` reads JPEG XL itself, but before 0.12 it can turn a rotated picture twice.
fn prepare_jpeg_xl(
    exec: &impl Exec,
    conversion: &Conversion,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let png = work_folder.create_unfinished()?;
    jxl::decode_to_png(exec, &conversion.original.path, png.path())?;
    if conversion.is_unseen_unless_rgb() {
        return copy_as_rgb(exec, png.path(), Copying::WithProfile, work_folder);
    }
    Ok((Some(png), Vec::new()))
}

/// Names a PNG's colours, if its pixels go into a copy that doesn't describe them.
fn colour_space_of_png(reading: JxlReading) -> Option<String> {
    let colours = match reading {
        JxlReading::Misread { coordinates, .. } => {
            return Some(jxl::colour_space_with_srgb_curve(&coordinates));
        }
        JxlReading::Unseen(colours) => colours,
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
    original: &Path,
    reading: JxlReading,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    let copying = match reading {
        JxlReading::Misread { gamma, .. } => Copying::FromGamma(gamma),
        JxlReading::MisreadWithCoordinates | JxlReading::ReadProperly => {
            return Ok((None, Vec::new()));
        }
        JxlReading::OfSrgb => {
            let copy = copy_marked_as_srgb(original, work_folder)?;
            return Ok((Some(copy), Vec::new()));
        }
        JxlReading::Unseen(ImageColours::Profile | ImageColours::Undescribed) => {
            Copying::WithProfile
        }
        JxlReading::Unseen(_) => Copying::Unchanged,
    };
    copy_as_rgb(exec, original, copying, work_folder)
}

#[derive(Clone, Copy)]
enum Copying {
    /// To sRGB's curve, from a gamma in hundred-thousandths.
    FromGamma(u32),
    Unchanged,
    /// Without changing the levels, but with a profile that describes them.
    WithProfile,
}

/// Copies a PNG's pixels as red, green, and blue, the right way up, and finds the metadata to go with
/// them.
fn copy_as_rgb(
    exec: &impl Exec,
    original: &Path,
    copying: Copying,
    work_folder: &WorkFolder,
) -> Result<Prepared, Failure> {
    // Only `cjxl` reads every kind of PNG without applying the gamma or losing depth.
    let decodable = work_folder.create_unfinished()?;
    jxl::encode(
        exec,
        jxl::Encoding::Intermediate,
        original,
        None,
        [],
        jxl::MetadataStorage::Plain,
        decodable.path(),
    )?;

    let pam = work_folder.create_unfinished()?;
    let output = BufWriter::new(File::create(pam.path())?);
    let gamma = match copying {
        Copying::FromGamma(gamma) => Some(gamma),
        Copying::Unchanged | Copying::WithProfile => None,
    };
    let mut converter = Converter::new(gamma, output);
    let mut written = Ok(());
    let mut on_pam = |bytes: &[u8]| {
        if written.is_ok() {
            written = converter.add(bytes);
        }
    };
    let mut profile = None;
    if matches!(copying, Copying::WithProfile) {
        let grey = work_folder.create_unfinished()?;
        jxl::decode_to_pam_and_profile(exec, decodable.path(), grey.path(), &mut on_pam)?;
        let rgb = scan::grey_profile_as_rgb(&fs::read(grey.path())?);
        profile = Some(rgb.ok_or(Failure::GreyProfile)?);
    } else {
        jxl::decode_to_pam(exec, decodable.path(), &mut on_pam)?;
    }
    written?;
    if converter.finish()?.is_none() {
        return Err(ToolFailure::Failed {
            errors: "it left out some pixels".to_owned(),
            tool: Tool::Djxl,
        }
        .into());
    }

    let mut metadata = scan::jxl_metadata(decodable.path())?;
    reset_orientation(&mut metadata);
    metadata.extend(profile.map(|profile| (MetadataKind::ColourProfile, profile)));
    Ok((Some(pam), metadata))
}

fn reset_orientation(metadata: &mut Metadata) {
    for (kind, contents) in metadata {
        if *kind == MetadataKind::Exif {
            scan::reset_orientation(contents);
        }
    }
}

/// macOS shows a JPEG XL too bright if it holds sRGB's gamma instead of its name.
fn copy_marked_as_srgb(original: &Path, work_folder: &WorkFolder) -> io::Result<Unfinished> {
    let copy = work_folder.create_unfinished()?;
    fs::write(copy.path(), scan::png_marked_as_srgb(original)?)?;
    Ok(copy)
}

/// Copies the pixels the right way up, and resets the rotation tag, because some browsers ignore
/// that tag in a WebP. An original that's already upright needs no copy.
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

    let upright = work_folder.create_unfinished()?;
    let mut output = BufWriter::new(File::create(upright.path())?);
    picture.write_upright(orientation, &mut output)?;
    output.flush()?;

    let mut metadata = scan::webp_metadata(unturned.path())?;
    reset_orientation(&mut metadata);
    Ok((Some(upright), metadata))
}

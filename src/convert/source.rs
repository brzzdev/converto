use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use super::Failure;
use crate::check::FailedCheck;
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::plan::Conversion;
use crate::replace::{Unfinished, WorkFolder};
use crate::scan::{self, Image, ImageColours, JpegXmp, MetadataKind, Orientation};
use crate::tools::{Tool, ToolFailure, heif, jxl, webp};

/// What an encoder reads: the original, or a copy in a form that the encoder understands.
pub struct Source {
    /// XMP with fields added that a JPEG has only as IPTC.
    added_xmp: Option<AddedXmp>,
    /// The original's colours, if the copy may not describe them.
    colours: Option<ImageColours>,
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

impl Source {
    pub fn prepare(
        exec: &impl Exec,
        conversion: &Conversion,
        work_folder: &WorkFolder,
    ) -> Result<Self, Failure> {
        let original = &conversion.original.path;
        let (original_xmp, added_xmp) = jpeg_xmp(conversion)?;
        let mut colours = None;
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
                colours = Some(described);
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
            // `cjxl` reads JPEG XL itself, but before 0.12 it can turn a rotated picture twice.
            (_, Image::JpegXl { .. }) => {
                let png = work_folder.create_unfinished()?;
                jxl::decode_to_png(exec, original, png.path())?;
                (Some(png), Vec::new())
            }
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
            (
                ImageFormat::Jxl | ImageFormat::JxlLossless,
                Image::Png {
                    is_srgb_by_gamma, ..
                },
            ) => {
                let copy = is_srgb_by_gamma.then(|| copy_marked_as_srgb(original, work_folder));
                (copy.transpose()?, Vec::new())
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
            colours,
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

    pub const fn colours(&self) -> Option<ImageColours> {
        self.colours
    }

    pub fn metadata(&self) -> impl Iterator<Item = (MetadataKind, &Path)> {
        self.metadata
            .iter()
            .map(|(kind, file)| (*kind, file.path()))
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

/// Gives the XMP that a JPEG has, and what it becomes if fields are added.
fn jpeg_xmp(conversion: &Conversion) -> Result<(Option<Vec<u8>>, Option<AddedXmp>), Failure> {
    if !matches!(conversion.image, Image::Jpeg { .. }) {
        return Ok((None, None));
    }
    let JpegXmp {
        original,
        with_iptc,
    } = scan::jpeg_xmp(&conversion.original.path)?;
    let contents = match with_iptc {
        Ok(contents) => contents,
        // The JPEG can be restored with its IPTC as it was.
        Err(_) if conversion.format == ImageFormat::JxlLossless => None,
        // The plan would have skipped it.
        Err(_) => return Err(FailedCheck::OriginalChanged.into()),
    };
    let added = contents.map(|contents| AddedXmp {
        contents,
        replaces_original: original.is_some(),
    });
    Ok((original, added))
}

/// A GIF or WebP can carry a profile for grey pictures, which `cjxl` refuses beside its RGB pixels
/// and image viewers ignore.
fn without_grey_profile(
    mut metadata: Vec<(MetadataKind, Vec<u8>)>,
) -> Vec<(MetadataKind, Vec<u8>)> {
    metadata.retain(|(kind, contents)| {
        *kind != MetadataKind::ColourProfile || scan::describes_rgb(contents)
    });
    metadata
}

/// macOS shows a JPEG XL too bright if it holds sRGB's gamma instead of its name.
fn copy_marked_as_srgb(original: &Path, work_folder: &WorkFolder) -> io::Result<Unfinished> {
    let copy = work_folder.create_unfinished()?;
    fs::write(copy.path(), scan::png_marked_as_srgb(original)?)?;
    Ok(copy)
}

type Upright = (Option<Unfinished>, Vec<(MetadataKind, Vec<u8>)>);

/// Copies the pixels the right way up, and resets the rotation tag, because some browsers ignore
/// that tag in a WebP. An original that's already upright needs no copy.
fn turn_upright(
    exec: &impl Exec,
    original: &Path,
    orientation: Orientation,
    work_folder: &WorkFolder,
) -> Result<Upright, Failure> {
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
    for (kind, contents) in &mut metadata {
        if *kind == MetadataKind::Exif {
            scan::reset_orientation(contents);
        }
    }
    Ok((Some(upright), metadata))
}

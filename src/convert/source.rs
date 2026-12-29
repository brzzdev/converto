use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use super::Failure;
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::plan::Conversion;
use crate::replace::{Unfinished, WorkFolder};
use crate::scan::{self, Image, MetadataKind, Orientation};
use crate::tools::{jxl, webp};

/// An ICC profile names the colours it describes here.
const PROFILE_COLOURS: std::ops::Range<usize> = 16..20;

/// What an encoder reads: the original, or a copy in a form that the encoder understands.
pub struct Source {
    copy: Option<Unfinished>,
    /// Metadata that the encoder wouldn't find by itself, each in a file of its own.
    metadata: Vec<(MetadataKind, Unfinished)>,
    original: PathBuf,
}

impl Source {
    pub fn prepare(
        exec: &impl Exec,
        conversion: &Conversion,
        work_folder: &WorkFolder,
    ) -> Result<Self, Failure> {
        let original = &conversion.original.path;
        let (copy, metadata) = match (conversion.format, conversion.image) {
            // `gif2webp` finds the metadata by itself.
            (_, Image::Gif { .. }) if conversion.becomes_webp() => (None, Vec::new()),
            (_, Image::Gif { .. }) => {
                let metadata = scan::gif_metadata(original)?;
                (None, without_grey_profile(metadata))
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
                let xmp = scan::jpeg_xmp(original)?;
                let xmp = xmp.map(|xmp| (MetadataKind::Xmp, xmp));
                (None, xmp.into_iter().collect())
            }
            (ImageFormat::Jxl | ImageFormat::JxlLossless, Image::WebP { .. }) => {
                let png = work_folder.create_unfinished()?;
                webp::decode_to_png(exec, original, png.path())?;
                let metadata = scan::webp_metadata(original)?;
                (Some(png), without_grey_profile(metadata))
            }
            // An exact repack keeps a JPEG's metadata by itself.
            (ImageFormat::JxlLossless, Image::Jpeg { .. })
            | (ImageFormat::Jxl | ImageFormat::JxlLossless, Image::Png { .. }) => {
                (None, Vec::new())
            }
        };

        let metadata = metadata
            .into_iter()
            .map(|(kind, contents)| {
                let file = work_folder.create_unfinished()?;
                fs::write(file.path(), contents)?;
                Ok((kind, file))
            })
            .collect::<io::Result<_>>()?;
        Ok(Self {
            copy,
            metadata,
            original: original.clone(),
        })
    }

    pub fn path(&self) -> &Path {
        self.copy.as_ref().map_or(&self.original, Unfinished::path)
    }

    pub fn metadata(&self) -> impl Iterator<Item = (MetadataKind, &Path)> {
        self.metadata
            .iter()
            .map(|(kind, file)| (*kind, file.path()))
    }
}

/// A GIF or WebP can carry a profile for grey pictures, which `cjxl` refuses beside its RGB pixels
/// and image viewers ignore.
fn without_grey_profile(
    mut metadata: Vec<(MetadataKind, Vec<u8>)>,
) -> Vec<(MetadataKind, Vec<u8>)> {
    metadata.retain(|(kind, contents)| {
        *kind != MetadataKind::ColourProfile || contents.get(PROFILE_COLOURS) == Some(b"RGB ")
    });
    metadata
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

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::check::{Animations, Candidate, Checked, Colours, Efficiency, Facts, FailedCheck};
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::plan::{Conversion, SkipReason};
use crate::replace::{self, Opened, Removal, ReplaceError, Trash, Unfinished, WorkFolder};
use crate::scan::{
    self, Compression, Contents, Dimensions, Image, JpegXmp, MetadataKind, ScannedFile, Unread,
};
use crate::tools::download::NotDownloaded;
use crate::tools::{self, ToolError, ToolFailure, gif, jxl, webp};

mod source;
mod tags;
mod video;

use source::{AddedXmp, Source};
pub use video::convert_video;

#[derive(Debug)]
pub enum Outcome {
    Converted {
        original_place: OriginalPlace,
        original_size: u64,
        result: PathBuf,
        result_size: u64,
        side_effects: SideEffects,
    },
    Dropped {
        original_size: u64,
        /// Nothing if it was given up on early.
        result_size: Option<u64>,
    },
    Failed(Failure),
    /// Left unfinished by an interruption, even if it also hit an error.
    NotReached,
    Skipped(SkipReason),
}

impl Outcome {
    const fn dropped(original_size: u64, result_size: Option<u64>) -> Self {
        Self::Dropped {
            original_size,
            result_size,
        }
    }
}

/// How far a file has got. An image says only that it's downloading.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    Checking,
    Downloading,
    Encoding {
        encoded_frames: u64,
        frames: u64,
        length: Duration,
    },
    Sampling,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OriginalPlace {
    Deleted,
    Kept,
    Trash,
}

/// How a result differs from its original.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SideEffects {
    pub became_mkv: bool,
    pub lost_hidden_data: bool,
}

#[derive(Debug, Error)]
pub enum Failure {
    #[error(transparent)]
    Check(#[from] FailedCheck),
    #[error("a file couldn't be read or written: {0}")]
    File(#[from] io::Error),
    #[error("its colour profile for grey can't become one for RGB, which its transparency needs")]
    GreyProfile,
    #[error(transparent)]
    NotDownloaded(#[from] NotDownloaded),
    #[error("the result couldn't be put in place: {0}")]
    NotPutInPlace(io::Error),
    #[error(transparent)]
    NotReplaced(#[from] ReplaceError),
    #[error(transparent)]
    Tool(#[from] ToolFailure),
    #[error(transparent)]
    ToolUnusable(#[from] ToolError),
}

/// Converts one original, and replaces it if there's a way given to remove it, unless there's a new
/// reason to skip it by then.
pub fn convert(
    exec: &impl Exec,
    conversion: Conversion,
    work_folder: &WorkFolder,
    removal: Option<&Removal<'_, impl Trash>>,
    reason_since: impl Fn(&ScannedFile) -> Option<SkipReason>,
) -> Outcome {
    encode_and_check(exec, conversion, work_folder, removal, reason_since)
        .unwrap_or_else(Outcome::Failed)
}

fn encode_and_check(
    exec: &impl Exec,
    conversion: Conversion,
    work_folder: &WorkFolder,
    removal: Option<&Removal<'_, impl Trash>>,
    reason_since: impl Fn(&ScannedFile) -> Option<SkipReason>,
) -> Result<Outcome, Failure> {
    let opened = match open_original(&conversion.original)? {
        Err(unread) => return Ok(Outcome::Skipped(unread.into())),
        Ok(opened) => opened,
    };
    let xmp = match read_jpeg(exec, &conversion, work_folder)? {
        Err(reason) => return Ok(Outcome::Skipped(reason)),
        Ok(xmp) => xmp,
    };
    let original_checksum = removal.map(|_| opened.checksum()).transpose()?;
    let source = Source::prepare(exec, &conversion, xmp, work_folder)?;
    let encoded = encode_smallest(exec, &conversion, &source, work_folder)?;
    let is_gif_to_webp = conversion.is_gif_to_webp();
    let Conversion {
        format,
        image,
        original,
        result: destination,
    } = conversion;
    let result = encoded.file.path();
    let efficiency = Efficiency::of(&image);
    let Some(candidate) = Candidate::new(result, encoded.size, original.stamp.size, efficiency)
    else {
        return Ok(Outcome::dropped(original.stamp.size, Some(encoded.size)));
    };

    let result_checksum = replace::checksum(result)?;
    let compared = source.compare(exec, result)?;
    // Its other files take up space that the checks may need.
    let added_xmp = source.into_added_xmp();
    let (animations, colours, result_dimensions) = if is_gif_to_webp {
        let (animations, dimensions) =
            read_back_from_gif(exec, image, &original.path, result, work_folder)?;
        (animations, Colours::Same, dimensions)
    } else if let Some(compared) = compared {
        (None, compared.colours, compared.dimensions)
    } else {
        (None, Colours::Same, tools::decode(exec, format, result))
    };
    let original_is_complete = match image {
        Image::Jpeg { .. } => scan::jpeg_reaches_end_marker(&original.path)?,
        // Reading a GIF's header already takes reading to its end.
        Image::Gif { .. }
        | Image::Heic { .. }
        | Image::JpegXl { .. }
        | Image::Png { .. }
        | Image::WebP { .. } => true,
    };
    let attributes_copied = finish_writing(&original.path, result)?;
    let has_added_xmp = match &added_xmp {
        Some(xmp) => has_added_xmp(format, result, xmp)?,
        None => true,
    };
    let facts = Facts {
        animations,
        attributes_copied,
        colours,
        encoding_failure: encoded.other_failure.map(|failure| failure.to_string()),
        has_added_xmp,
        original_dimensions: image.dimensions(),
        original_is_complete,
        original_is_unchanged: opened.is_unchanged()?,
        result_checksum,
        result_dimensions: result_dimensions.map_err(|failure| failure.to_string()),
    };
    let checked = candidate.check(facts)?;

    if let Some(reason) = removal.and_then(|_| reason_since(&original)) {
        return Ok(skipped_unless_interrupted(exec, reason));
    }
    put_in_place(
        exec,
        removal.zip(original_checksum),
        &checked,
        encoded.file,
        opened,
        destination,
        SideEffects::default(),
    )
}

/// Opens an original for as long as it's being converted, unless it's best left unread.
fn open_original(original: &ScannedFile) -> Result<Result<Opened, Unread>, Failure> {
    // It may have changed since the scan.
    if let Some(unread) = Unread::check(&original.path)? {
        return Ok(Err(unread));
    }
    let opened = Opened::new(&original.path)?;
    if opened.stamp() != original.stamp {
        return Err(FailedCheck::OriginalChanged.into());
    }
    Ok(Ok(opened))
}

/// Copies the original's attributes, and says why if that failed. Then writes the result to disk,
/// which is when some disks first say that they're full.
fn finish_writing(original: &Path, result: &Path) -> io::Result<Result<(), String>> {
    let attributes_copied =
        replace::copy_attributes(original, result).map_err(|error| error.to_string());
    replace::write_to_disk(result)?;
    Ok(attributes_copied)
}

/// An interruption can stop the tool that was looking for the reason.
fn skipped_unless_interrupted(exec: &impl Exec, reason: SkipReason) -> Outcome {
    if exec.interruption().is_some() {
        return Outcome::NotReached;
    }
    Outcome::Skipped(reason)
}

/// Puts a result in its original's place if that's to be given up, or else beside or apart from it.
/// Changes nothing if the run has been interrupted.
fn put_in_place(
    exec: &impl Exec,
    removal: Option<(&Removal<'_, impl Trash>, u64)>,
    checked: &Checked,
    file: Unfinished,
    original: Opened,
    destination: PathBuf,
    side_effects: SideEffects,
) -> Result<Outcome, Failure> {
    if exec.interruption().is_some() {
        return Ok(Outcome::NotReached);
    }
    let original_size = original.stamp().size;
    let result_size = fs::metadata(checked.result())?.len();
    let original_place = if let Some((removal, original_checksum)) = removal {
        replace::replace(
            removal,
            checked,
            file,
            original,
            original_checksum,
            &destination,
        )?;
        match removal {
            Removal::Delete => OriginalPlace::Deleted,
            Removal::Trash(_) => OriginalPlace::Trash,
        }
    } else {
        replace::put_in_place(checked, &file, original.path(), &destination)
            .map_err(Failure::NotPutInPlace)?;
        OriginalPlace::Kept
    };
    Ok(Outcome::Converted {
        original_place,
        original_size,
        result: destination,
        result_size,
        side_effects,
    })
}

/// Reads all of a JPEG, or of the one that a JPEG XL was repacked from. Gives its XMP, or a reason to
/// skip the original that its header didn't show.
fn read_jpeg(
    exec: &impl Exec,
    conversion: &Conversion,
    work_folder: &WorkFolder,
) -> Result<Result<Option<JpegXmp>, SkipReason>, Failure> {
    let original = &conversion.original.path;
    let (extra, xmp) = match conversion.image {
        Image::Jpeg { .. } => (scan::jpeg_extra(original)?, scan::jpeg_xmp(original)?),
        Image::JpegXl {
            compression: Compression::RepackedJpeg,
            ..
        } => {
            let jpeg = work_folder.create_unfinished()?;
            match jxl::restore_jpeg(exec, original, jpeg.path()) {
                Err(ToolFailure::Failed { .. }) => {
                    // A damaged file fails here too.
                    jxl::decode(exec, original)?;
                    return Ok(Err(SkipReason::UnrestorableJpeg));
                }
                ending => ending?,
            }
            (
                scan::jpeg_extra(jpeg.path())?,
                scan::repacked_jpeg_xmp(jpeg.path(), original)?,
            )
        }
        Image::Gif { .. }
        | Image::Heic { .. }
        | Image::JpegXl { .. }
        | Image::Png { .. }
        | Image::WebP { .. } => return Ok(Ok(None)),
    };
    let extra = extra.max(xmp.with_iptc.as_ref().err().copied());
    let reason = extra.and_then(|extra| SkipReason::for_extra(extra, conversion.format));
    Ok(reason.map_or(Ok(Some(xmp)), Err))
}

/// Whether a result has the XMP that was made for it. An exact repack can do without, because the
/// JPEG that it restores has the IPTC.
fn has_added_xmp(format: ImageFormat, result: &Path, xmp: &[u8]) -> io::Result<bool> {
    if format == ImageFormat::Webp {
        let metadata = scan::webp_metadata(result)?;
        return Ok(metadata
            .iter()
            .any(|(kind, contents)| *kind == MetadataKind::Xmp && contents == xmp));
    }
    let is_exact_repack = matches!(
        scan::identify(result)?,
        Contents::Image(Image::JpegXl {
            compression: Compression::RepackedJpeg,
            ..
        })
    );
    Ok(is_exact_repack || scan::jxl_plain_xmp(result)?.is_some_and(|found| found == xmp))
}

type Decoded = Result<Option<Dimensions>, ToolFailure>;

/// Reads what `gif2webp` wrote, which can be an animation of one frame if the original is still.
fn read_back_from_gif(
    exec: &impl Exec,
    image: Image,
    original: &Path,
    result: &Path,
    work_folder: &WorkFolder,
) -> Result<(Option<Animations>, Decoded), Failure> {
    let animated = scan::animated_webp(result)?;
    let decoded = match &animated {
        Some(contents) => {
            let frame = work_folder.create_unfinished()?;
            webp::decode_animation(exec, result, contents, frame.path())
        }
        None => webp::decode(exec, result),
    };
    if !image.is_animated_gif() {
        return Ok((None, decoded));
    }
    let animations = Animations {
        original: scan::gif_animation(original)?,
        result: animated.map(|contents| contents.animation),
    };
    Ok((Some(animations), decoded))
}

struct Encoded {
    file: Unfinished,
    /// Why another encoding of the same original failed, if it shouldn't have.
    other_failure: Option<Failure>,
    size: u64,
}

fn encode_smallest(
    exec: &impl Exec,
    conversion: &Conversion,
    source: &Source,
    work_folder: &WorkFolder,
) -> Result<Encoded, Failure> {
    match (conversion.format, conversion.image) {
        (format, image) if conversion.is_gif_to_webp() => smallest(
            gif::Encoding::candidates(format),
            |_| false,
            |encoding, result| Ok(gif::encode_as_webp(exec, encoding, source.path(), result)?),
            |file| {
                if !image.is_animated_gif() {
                    return Ok(None);
                }
                Ok(scan::animated_webp(file)?.map(|contents| contents.animation.frames))
            },
            work_folder,
        ),
        (ImageFormat::Jxl | ImageFormat::JxlLossless, _) => smallest(
            jxl::Encoding::candidates(&conversion.image, conversion.format),
            jxl::Encoding::may_be_refused,
            |encoding, result| {
                jxl::encode(
                    exec,
                    encoding,
                    source.path(),
                    source.colour_space(),
                    source.metadata(),
                    if source.added_xmp().is_some() {
                        jxl::MetadataStorage::Plain
                    } else {
                        jxl::MetadataStorage::Compressed
                    },
                    result,
                )?;
                match source.added_xmp() {
                    Some(xmp) if encoding == jxl::Encoding::ExactRepack => {
                        add_xmp_if_still_exact(exec, source.path(), xmp, result, work_folder)
                    }
                    _ => Ok(()),
                }
            },
            |_| Ok(()),
            work_folder,
        ),
        (ImageFormat::Webp, _) => smallest(
            &webp::Encoding::CANDIDATES,
            |_| false,
            |encoding, result| {
                Ok(webp::encode(
                    exec,
                    encoding,
                    source.path(),
                    source.metadata(),
                    result,
                )?)
            },
            |_| Ok(()),
            work_folder,
        ),
    }
}

/// Adds XMP to an exact repack of a JPEG, unless the JPEG couldn't be restored from it any more.
fn add_xmp_if_still_exact(
    exec: &impl Exec,
    jpeg: &Path,
    xmp: &AddedXmp,
    repack: &Path,
    work_folder: &WorkFolder,
) -> Result<(), Failure> {
    // Restoring the JPEG takes the XMP it had, and a file has room for only one.
    if xmp.replaces_original {
        return Ok(());
    }
    let Some(with_xmp) = scan::jxl_with_xmp(repack, &xmp.contents)? else {
        return Ok(());
    };
    let candidate = work_folder.create_unfinished()?;
    fs::write(candidate.path(), &with_xmp)?;
    let restored = work_folder.create_unfinished()?;
    match jxl::restore_jpeg(exec, candidate.path(), restored.path()) {
        Err(ToolFailure::Failed { .. }) => return Ok(()),
        ending => ending?,
    }
    if fs::read(restored.path())? == fs::read(jpeg)? {
        fs::write(repack, with_xmp)?;
    }
    Ok(())
}

/// Finds the smallest file, out of those with the same `trait_to_match` as the first.
fn smallest<E: Copy, T: PartialEq>(
    encodings: &[E],
    may_be_refused: impl Fn(E) -> bool,
    encode: impl Fn(E, &Path) -> Result<(), Failure>,
    trait_to_match: impl Fn(&Path) -> io::Result<T>,
    work_folder: &WorkFolder,
) -> Result<Encoded, Failure> {
    let mut smallest: Option<(Unfinished, u64)> = None;
    let mut first = None;
    let mut other_failure = None;
    for &encoding in encodings {
        let file = work_folder.create_unfinished()?;
        if let Err(failure) = encode(encoding, file.path()) {
            if !may_be_refused(encoding) {
                other_failure = Some(failure);
            }
            continue;
        }
        let found = trait_to_match(file.path())?;
        if first.as_ref().is_some_and(|first| *first != found) {
            continue;
        }
        first.get_or_insert(found);
        let size = fs::metadata(file.path())?.len();
        if smallest.as_ref().is_none_or(|(_, other)| size < *other) {
            smallest = Some((file, size));
        }
    }

    let Some((file, size)) = smallest else {
        return Err(other_failure
            .expect("the first file matches itself, and one encoding can't be refused"));
    };
    Ok(Encoded {
        file,
        other_failure,
        size,
    })
}

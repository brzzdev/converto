use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use png::DecodingError;
use thiserror::Error;
use tiff::TiffError;

use crate::check::{Animations, Candidate, Checked, Efficiency, Facts, FailedCheck, Likeness};
use crate::cli::ImageFormat;
use crate::exec::Exec;
use crate::plan::{Conversion, SkipReason, TiffReason};
use crate::replace::{self, Opened, Removal, ReplaceError, Trash, Unfinished, WorkFolder};
use crate::scan::{
    self, BmpProblem, Compression, Contents, Dimensions, Image, ImageGroup, JxlReading,
    LostMetadata, MetadataKind, MetadataWithIptc, MisreadCurve, ProfileReading, ScannedFile,
    TiffProblem, UnclearRotation, Unread,
};
use crate::tools::download::NotDownloaded;
use crate::tools::{self, ToolError, ToolFailure, gif, jxl, pam, webp};

mod patches;
mod source;
mod tags;
mod video;

pub use patches::PatchSearches;
use source::{AddedXmp, Source};
pub use video::convert_video;

/// Part of the errors from `cjxl` when it runs out of room.
const DISK_IS_FULL: &str = "No space left on device";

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

    /// Whether to say that the file has the wrong extension, because it's still there as it was read.
    #[must_use]
    pub const fn reports_misnamed(&self) -> bool {
        match self {
            Self::Converted { .. }
            | Self::Failed(
                Failure::Check(FailedCheck::OriginalChanged)
                | Failure::NotReplaced(ReplaceError::Displaced(_)),
            )
            | Self::NotReached => false,
            Self::Dropped { .. } | Self::Failed(_) => true,
            Self::Skipped(reason) => reason.reports_misnamed(),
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
    /// Whether a result is lossless only because nobody chose a format for it.
    pub lossless_by_default: bool,
    pub lost_hidden_data: bool,
}

#[derive(Debug, Error)]
pub enum Failure {
    #[error(transparent)]
    Check(#[from] FailedCheck),
    #[error("it's damaged: part of it is missing or can't be read")]
    Damaged,
    #[error("a file couldn't be read or written: {0}")]
    File(#[from] io::Error),
    #[error(
        "its colour profile for grey can't become one for RGB, which macOS needs to show it properly"
    )]
    GreyProfile,
    #[error(transparent)]
    NotDownloaded(#[from] NotDownloaded),
    #[error("the result couldn't be put in place: {0}")]
    NotPutInPlace(io::Error),
    #[error(transparent)]
    NotReplaced(#[from] ReplaceError),
    #[error("its pixels couldn't be read: {0}")]
    Pixels(DecodingError),
    #[error(transparent)]
    Tool(#[from] ToolFailure),
    #[error(transparent)]
    ToolUnusable(#[from] ToolError),
    #[error(transparent)]
    Unsuitable(SkipReason),
}

impl From<LostMetadata> for Failure {
    fn from(LostMetadata: LostMetadata) -> Self {
        Self::Unsuitable(SkipReason::LostMetadata)
    }
}

impl From<BmpProblem> for Failure {
    fn from(problem: BmpProblem) -> Self {
        Self::Unsuitable(problem.into())
    }
}

impl From<TiffError> for Failure {
    fn from(error: TiffError) -> Self {
        match error {
            TiffError::IoError(source)
                if source.raw_os_error().is_some() || source.kind() == ErrorKind::OutOfMemory =>
            {
                Self::File(source)
            }
            _ => Self::Unsuitable(SkipReason::Tiff(TiffReason::Decodings)),
        }
    }
}

impl From<TiffProblem> for Failure {
    fn from(problem: TiffProblem) -> Self {
        Self::Unsuitable(problem.into())
    }
}

impl From<UnclearRotation> for Failure {
    fn from(UnclearRotation: UnclearRotation) -> Self {
        Self::Unsuitable(SkipReason::UnclearRotation)
    }
}

impl From<DecodingError> for Failure {
    fn from(error: DecodingError) -> Self {
        match error {
            DecodingError::Format(_) => Self::Damaged,
            DecodingError::IoError(source) if source.kind() == ErrorKind::UnexpectedEof => {
                Self::Damaged
            }
            DecodingError::IoError(source) if source.raw_os_error().is_some() => Self::File(source),
            _ => Self::Pixels(error),
        }
    }
}

/// Converts one original, and replaces it if there's a way given to remove it, unless there's a new
/// reason to skip it by then.
pub fn convert(
    exec: &impl Exec,
    conversion: Conversion,
    work_folder: &WorkFolder,
    removal: Option<&Removal<'_, impl Trash>>,
    patch_searches: &PatchSearches,
    reason_since: impl Fn(&ScannedFile) -> Option<SkipReason>,
) -> Outcome {
    encode_and_check(
        exec,
        conversion,
        work_folder,
        removal,
        patch_searches,
        reason_since,
    )
    .unwrap_or_else(|failure| match failure {
        Failure::Unsuitable(reason) => skipped_unless_interrupted(exec, reason),
        failure => Outcome::Failed(failure),
    })
}

fn encode_and_check(
    exec: &impl Exec,
    conversion: Conversion,
    work_folder: &WorkFolder,
    removal: Option<&Removal<'_, impl Trash>>,
    patch_searches: &PatchSearches,
    reason_since: impl Fn(&ScannedFile) -> Option<SkipReason>,
) -> Result<Outcome, Failure> {
    let opened = match open_original(&conversion.original)? {
        Err(unread) => return Ok(Outcome::Skipped(unread.into())),
        Ok(opened) => opened,
    };
    let with_iptc = match read_jpeg_or_tiff(exec, &conversion, work_folder)? {
        Err(reason) => return Ok(Outcome::Skipped(reason)),
        Ok(metadata) => metadata,
    };
    find_damage(conversion.image, &conversion.original.path)?;
    let original_checksum = removal.map(|_| opened.checksum()).transpose()?;
    let source = Source::prepare(exec, &conversion, with_iptc, work_folder)?;
    let mut encoded = encode_smallest(exec, &conversion, &source, work_folder, patch_searches)?;
    let needs_mark = encoded.needs_mark(conversion.image);
    if needs_mark {
        encoded.mark()?;
    }
    let is_gif_to_webp = conversion.is_gif_to_webp();
    let Conversion {
        format,
        image,
        is_format_unchosen,
        original,
        result: destination,
    } = conversion;
    let result = encoded.file.path();
    let efficiency = Efficiency::of(&image);
    let Some(candidate) = Candidate::new(result, encoded.size, original.stamp.size, efficiency)
    else {
        return Ok(Outcome::dropped(original.stamp.size, Some(encoded.size)));
    };

    let is_jxl = format != ImageFormat::Webp;
    if is_jxl && !source::can_be_opened(exec, result, work_folder)? {
        return Ok(Outcome::Skipped(SkipReason::ProfileForJxl));
    }
    // A lossless result is compared with the original itself.
    if !encoded.is_lossless_jxl && source.has_wrong_copy(exec, image)? {
        return Err(FailedCheck::Colours.into());
    }

    let result_checksum = replace::checksum(result)?;
    if needs_mark && !is_marked(result)? {
        return Err(FailedCheck::Mark.into());
    }
    let expected_pixels = if encoded.is_lossless_jxl {
        source::expected_pixels(exec, image, &original.path)?
    } else {
        None
    };
    let restored_jpeg = compare_restored_jpeg(exec, image, &original.path, &encoded)?;
    let encoded_source = encoded.converted.as_ref().unwrap_or(&source);
    let compared = encoded_source.compare(exec, result, expected_pixels, work_folder)?;
    let orientation = encoded_source.compare_orientation(result)?;
    // Their other files take up space that the checks may need.
    drop(encoded.converted);
    let added_xmp = source.into_added_xmp();
    let (colours, pixels) = compared
        .as_ref()
        .map_or((Likeness::Same, Likeness::Same), |compared| {
            (compared.colours, compared.pixels)
        });
    let (animations, result_dimensions) = if is_gif_to_webp {
        read_back_from_gif(exec, image, &original.path, result, work_folder)?
    } else if let Some(compared) = compared {
        (None, compared.dimensions)
    } else {
        (None, tools::decode(exec, format, result))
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
        original_is_complete: is_complete(image, &original.path)?,
        original_is_unchanged: opened.is_untouched()?,
        orientation,
        pixels,
        restored_jpeg,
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
        side_effects(is_format_unchosen),
    )
}

fn side_effects(is_format_unchosen: bool) -> SideEffects {
    SideEffects {
        lossless_by_default: is_format_unchosen,
        ..SideEffects::default()
    }
}

/// Fails if an original has damage that the encoders can pass over without an error.
fn find_damage(image: Image, original: &Path) -> Result<(), Failure> {
    match image {
        Image::Jpeg { .. } if !scan::jpeg_has_every_scan(original)? => Err(Failure::Damaged),
        Image::Png { .. } => Ok(pam::check_png(original)?),
        _ => Ok(()),
    }
}

/// Compares a JPEG with the one that's restored from its exact repack, if that's what it became.
fn compare_restored_jpeg(
    exec: &impl Exec,
    image: Image,
    original: &Path,
    encoded: &Encoded,
) -> Result<Likeness, Failure> {
    if !encoded.is_lossless_jxl || !matches!(image, Image::Jpeg { .. }) {
        return Ok(Likeness::Same);
    }
    let is_same = jxl::restores(exec, encoded.file.path(), &fs::read(original)?)?;
    Ok(Likeness::of(is_same))
}

/// Opens an original for as long as it's being converted, unless it's best left unread.
fn open_original(original: &ScannedFile) -> Result<Result<Opened, Unread>, Failure> {
    // It may have changed since the scan.
    if let Some(unread) = Unread::check(&original.path)? {
        return Ok(Err(unread));
    }
    let opened = Opened::new(&original.path)?;
    if !opened.is_still(original)? {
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

/// Reads all of a JPEG, or of the one that a JPEG XL was repacked from, or the metadata of a TIFF. Gives
/// its metadata, or a reason to skip the original that its header didn't show.
fn read_jpeg_or_tiff(
    exec: &impl Exec,
    conversion: &Conversion,
    work_folder: &WorkFolder,
) -> Result<Result<Option<MetadataWithIptc>, SkipReason>, Failure> {
    let original = &conversion.original.path;
    let (extra, metadata) = match conversion.image {
        Image::Jpeg { .. } => (scan::jpeg_extra(original)?, scan::jpeg_metadata(original)?),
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
            if scan::repacked_jpeg_has_spare_bytes(original)?
                || !scan::jpeg_has_every_scan(jpeg.path())?
                || !scan::jpeg_reaches_end_marker(jpeg.path())?
            {
                return Ok(Err(SkipReason::DamagedJpeg));
            }
            (
                scan::jpeg_extra(jpeg.path())?,
                scan::repacked_jpeg_metadata(jpeg.path(), original)?,
            )
        }
        Image::Tiff { .. } => return Ok(Ok(Some(scan::tiff_metadata(original)??))),
        Image::Bmp { .. }
        | Image::Gif { .. }
        | Image::Heic { .. }
        | Image::JpegXl { .. }
        | Image::Png { .. }
        | Image::WebP { .. } => return Ok(Ok(None)),
    };
    let extra = extra.max(metadata.xmp_with_iptc.as_ref().err().copied());
    let reason = extra.and_then(|extra| SkipReason::for_extra(extra, conversion.format));
    Ok(reason.map_or(Ok(Some(metadata)), Err))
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

fn is_complete(image: Image, original: &Path) -> io::Result<bool> {
    Ok(match image {
        Image::Jpeg { .. } => scan::jpeg_reaches_end_marker(original)?,
        Image::Bmp { .. }
        // Reading a GIF's header already takes reading to its end.
        | Image::Gif { .. }
        | Image::Heic { .. }
        | Image::JpegXl { .. }
        | Image::Png { .. }
        | Image::Tiff { .. }
        | Image::WebP { .. } => true,
    })
}

fn is_marked(result: &Path) -> io::Result<bool> {
    Ok(matches!(scan::identify(result)?, Contents::Image(image) if image.is_marked()))
}

/// A file that could be the result, unless another turns out smaller.
struct Attempt {
    /// What it was made from instead of the source, if macOS would have misread that.
    converted: Option<Source>,
    file: Unfinished,
    is_lossless_jxl: bool,
}

impl Attempt {
    const fn from_source(file: Unfinished) -> Self {
        Self {
            converted: None,
            file,
            is_lossless_jxl: false,
        }
    }
}

struct Encoded {
    converted: Option<Source>,
    file: Unfinished,
    is_lossless_jxl: bool,
    /// Why another encoding of the same original failed, if it shouldn't have.
    other_failure: Option<Failure>,
    size: u64,
}

impl Encoded {
    const fn needs_mark(&self, original: Image) -> bool {
        self.is_lossless_jxl && matches!(original.group(), ImageGroup::TiffsAndBmps)
    }

    fn mark(&mut self) -> Result<(), Failure> {
        let marked = scan::jxl_with_mark(self.file.path())?.ok_or(FailedCheck::Mark)?;
        fs::write(self.file.path(), &marked)?;
        self.size = marked.len() as u64;
        Ok(())
    }
}

fn encode_smallest(
    exec: &impl Exec,
    conversion: &Conversion,
    source: &Source,
    work_folder: &WorkFolder,
    patch_searches: &PatchSearches,
) -> Result<Encoded, Failure> {
    match (conversion.format, conversion.image) {
        (format, image) if conversion.is_gif_to_webp() => smallest(
            gif::Encoding::candidates(format),
            |encoding, file| {
                gif::encode_as_webp(exec, encoding, source.path(), file.path())?;
                scan::mark_bare_webp_canvas(file.path())?;
                scan::reset_webp_orientation(file.path())??;
                Ok(Some(Attempt::from_source(file)))
            },
            |file| {
                if !image.is_animated_gif() {
                    return Ok(None);
                }
                Ok(scan::animated_webp(file)?.map(|contents| contents.animation.frames))
            },
            work_folder,
        ),
        (ImageFormat::Jxl | ImageFormat::JxlLossless, _) => {
            let mut may_be_damaged = false;
            let mut sizes = Vec::new();
            let encoded = smallest(
                jxl::Encoding::candidates(&conversion.image, conversion.format),
                |encoding, file| {
                    // Only an exact repack keeps what could still be rescued.
                    if encoding.is_lossy() && may_be_damaged {
                        return Ok(None);
                    }
                    let attempt = encode_as_jxl(exec, encoding, source, file, work_folder)?;
                    if let Some(attempt) = &attempt {
                        let result = attempt.file.path();
                        if encoding == jxl::Encoding::ExactRepack {
                            may_be_damaged = scan::repacked_jpeg_has_spare_bytes(result)?;
                        }
                        sizes.push((encoding, fs::metadata(result)?.len()));
                    }
                    Ok(attempt)
                },
                |_| Ok(()),
                work_folder,
            )?;
            let image = &conversion.image;
            let Some(encoding) = jxl::Encoding::worth_adding(image, &sizes) else {
                return Ok(encoded);
            };
            let mut pixels = image.dimensions().pixels();
            // Lossless searches take up to twice as much memory if the picture isn't mostly plain.
            if !encoding.is_lossy() && encoded.size.saturating_mul(8) > pixels {
                pixels *= 2;
            }
            let Some(_search) = patch_searches.start(exec, pixels) else {
                return Ok(encoded);
            };
            add_attempt(exec, encoding, source, encoded, work_folder)
        }
        (ImageFormat::Webp, _) => smallest(
            &webp::Encoding::CANDIDATES,
            |encoding, file| {
                webp::encode(
                    exec,
                    encoding,
                    source.path(),
                    source.metadata(),
                    file.path(),
                )?;
                scan::reset_webp_orientation(file.path())??;
                Ok(Some(Attempt::from_source(file)))
            },
            |_| Ok(()),
            work_folder,
        ),
    }
}

/// Replaces the smallest JPEG XL so far if another encoding gives a smaller one. If that fails, nothing
/// changes, because it isn't needed, unless the disk is full.
fn add_attempt(
    exec: &impl Exec,
    encoding: jxl::Encoding,
    source: &Source,
    smallest: Encoded,
    work_folder: &WorkFolder,
) -> Result<Encoded, Failure> {
    // Converting the pixels again would take up space for another copy.
    let source = smallest.converted.as_ref().unwrap_or(source);
    let file = work_folder.create_unfinished()?;
    let attempt = match encode_as_jxl(exec, encoding, source, file, work_folder) {
        Err(Failure::Tool(ToolFailure::Failed { errors, .. }))
            if !errors.contains(DISK_IS_FULL) =>
        {
            return Ok(smallest);
        }
        Err(Failure::Tool(ToolFailure::NotRun { .. })) | Ok(None) => return Ok(smallest),
        Err(failure) => return Err(failure),
        Ok(Some(attempt)) => attempt,
    };
    let size = fs::metadata(attempt.file.path())?.len();
    if size >= smallest.size {
        return Ok(smallest);
    }
    Ok(Encoded {
        converted: attempt.converted.or(smallest.converted),
        file: attempt.file,
        is_lossless_jxl: attempt.is_lossless_jxl,
        other_failure: smallest.other_failure,
        size,
    })
}

/// Gives nothing if `cjxl` refuses the encoding, or if macOS wouldn't show the original's colours.
fn encode_as_jxl(
    exec: &impl Exec,
    encoding: jxl::Encoding,
    source: &Source,
    file: Unfinished,
    work_folder: &WorkFolder,
) -> Result<Option<Attempt>, Failure> {
    let storage = if source.added_xmp().is_some() {
        jxl::MetadataStorage::Plain
    } else {
        jxl::MetadataStorage::Compressed
    };
    let encode = |encoding, source: &Source, result: &Unfinished| {
        jxl::encode(
            exec,
            encoding,
            source.path(),
            source.colour_space(),
            source.metadata(),
            storage,
            result.path(),
        )
    };
    if source.still_needs_rgb() && encoding == jxl::Encoding::LossyFromJpeg {
        let Ok(rgb) = source.copy_as_rgb(exec, work_folder) else {
            return Ok(None);
        };
        let attempt = encode_as_jxl(exec, jxl::Encoding::Lossy, &rgb, file, work_folder)?;
        return Ok(attempt.map(|attempt| Attempt {
            converted: attempt.converted.or(Some(rgb)),
            ..attempt
        }));
    }
    match encode(encoding, source, &file) {
        Err(_) if encoding.may_be_refused() => return Ok(None),
        ending => ending?,
    }
    if encoding == jxl::Encoding::ExactRepack {
        if source.path() != source.original() {
            restore_original(exec, source.original(), file.path(), work_folder)?;
        }
        if source.still_needs_rgb()
            && let Some(repack) = scan::repack_without_black_edge(file.path())?
        {
            fs::write(file.path(), repack)?;
        }
        if let Some(xmp) = source.added_xmp() {
            add_xmp_if_still_exact(exec, source.original(), xmp, file.path(), work_folder)?;
        }
    }
    if !encoding.is_lossy() {
        return Ok(Some(Attempt {
            is_lossless_jxl: true,
            ..Attempt::from_source(file)
        }));
    }

    let (coordinates, curve) = match source.reading_of(file.path())? {
        Some(JxlReading::DependsOnProfile) => {
            let profile = source::read_profile(exec, file.path(), work_folder)?;
            let is_misread = scan::has_flat_start(&profile) || scan::has_tables(&profile);
            return Ok((!is_misread).then(|| Attempt::from_source(file)));
        }
        Some(JxlReading::Misread { coordinates, curve }) => (coordinates, curve),
        Some(JxlReading::ReadProperly) => return Ok(Some(Attempt::from_source(file))),
        _ => return Ok(None),
    };
    let decodable = source.encode_for_djxl(exec, work_folder)?;
    let profile = source::read_profile(exec, decodable.path(), work_folder)?;
    let reading = scan::reading_of_profile(&profile, curve);
    if scan::jxl_colours(file.path())?.is_some_and(|colours| colours.are_drawn_as(reading)) {
        return Ok(Some(Attempt::from_source(file)));
    }
    let (curve, misread) = match reading {
        ProfileReading::AsWritten => (curve, file),
        ProfileReading::ByName => (
            MisreadCurve::BT_709_AS_DRAWN,
            source::describe_as_drawn(exec, file.path(), &coordinates, work_folder)?,
        ),
        ProfileReading::Lightened | ProfileReading::Unknown => return Ok(None),
    };
    let converted = source.convert_to_srgb_curve(
        exec,
        curve,
        coordinates,
        decodable.path(),
        misread,
        work_folder,
    )?;
    let file = work_folder.create_unfinished()?;
    let encoding = match encoding {
        jxl::Encoding::LossyFromJpeg => jxl::Encoding::Lossy,
        encoding => encoding,
    };
    encode(encoding, &converted, &file)?;
    Ok(Some(Attempt {
        converted: Some(converted),
        ..Attempt::from_source(file)
    }))
}

/// Makes the exact repack of a JPEG's copy restore the JPEG itself.
fn restore_original(
    exec: &impl Exec,
    jpeg: &Path,
    repack: &Path,
    work_folder: &WorkFolder,
) -> Result<(), Failure> {
    let other = work_folder.create_unfinished()?;
    jxl::encode(
        exec,
        jxl::Encoding::ExactRepack,
        jpeg,
        None,
        [],
        jxl::MetadataStorage::Compressed,
        other.path(),
    )?;
    if let Some(restoring) = scan::jxl_restoring_jpeg_of(repack, other.path())? {
        fs::write(repack, restoring)?;
    }
    Ok(())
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
    if jxl::restores(exec, candidate.path(), &fs::read(jpeg)?)? {
        fs::write(repack, with_xmp)?;
    }
    Ok(())
}

/// Finds the smallest file, out of those with the same `trait_to_match` as the first. At least one
/// encoding has to give a file or a failure.
fn smallest<E: Copy, T: PartialEq>(
    encodings: &[E],
    mut encode: impl FnMut(E, Unfinished) -> Result<Option<Attempt>, Failure>,
    trait_to_match: impl Fn(&Path) -> io::Result<T>,
    work_folder: &WorkFolder,
) -> Result<Encoded, Failure> {
    let mut smallest: Option<(Attempt, u64)> = None;
    let mut first = None;
    let mut other_failure = None;
    for &encoding in encodings {
        let attempt = match encode(encoding, work_folder.create_unfinished()?) {
            Err(failure) => {
                other_failure = Some(failure);
                continue;
            }
            Ok(None) => continue,
            Ok(Some(attempt)) => attempt,
        };
        let found = trait_to_match(attempt.file.path())?;
        if first.as_ref().is_some_and(|first| *first != found) {
            continue;
        }
        first.get_or_insert(found);
        let size = fs::metadata(attempt.file.path())?.len();
        if smallest.as_ref().is_none_or(|(_, other)| size < *other) {
            smallest = Some((attempt, size));
        }
    }

    let Some((attempt, size)) = smallest else {
        return Err(other_failure
            .expect("the first file matches itself, and one encoding gives a file or a failure"));
    };
    let Attempt {
        converted,
        file,
        is_lossless_jxl,
    } = attempt;
    Ok(Encoded {
        converted,
        file,
        is_lossless_jxl,
        other_failure,
        size,
    })
}

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use thiserror::Error;
use unicode_normalization::UnicodeNormalization;

use crate::cli::{Choices, Cloud, ImageFormat, VideoFormat};
use crate::scan::{
    BmpProblem, Compression, Container, Contents, Dimensions, Extension, Extra, Format, Image,
    ImageColours, Ink, JpegColours, JxlReading, Kind, Motion, Orientation, RESULTS_SUFFIX, Range,
    ScannedFile, TiffProblem, Unread, Video, could_have_result_by_name,
};
use crate::tools::{jxl, webp};

pub mod video;

use video::ResultContainer;

/// What a run does with every file it considers, by name.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Plan {
    pub conversions: Vec<Conversion>,
    /// Files to download first, and then plan too.
    pub downloads: Vec<ScannedFile>,
    pub skipped: Vec<(PathBuf, SkipReason)>,
    pub taken: Taken,
    pub video_conversions: Vec<VideoConversion>,
}

impl Plan {
    /// Whether anything will be converted, or may be once it's downloaded.
    #[must_use]
    pub const fn has_conversions(&self) -> bool {
        !(self.conversions.is_empty()
            && self.downloads.is_empty()
            && self.video_conversions.is_empty())
    }
}

/// The names that results have been given, each with the original it's for.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Taken(HashMap<Name, PathBuf>);

type Name = (PathBuf, Kind, OsString);

impl Taken {
    /// Keeps the name of a file from every result in the same folder, wherever results go.
    pub fn reserve(&mut self, file: &Path) {
        let names = names_around(file).map(|name| (name, file.to_owned()));
        self.0.extend(names);
    }

    /// Whether a file can have another name in its folder without taking one that's needed for
    /// something else.
    #[must_use]
    pub fn can_rename(&self, file: &Path, name: &Path) -> bool {
        names_around(name).all(|name| self.is_free_for(file, &name))
    }

    fn is_free_for(&self, original: &Path, name: &Name) -> bool {
        self.0.get(name).is_none_or(|other| other == original)
    }
}

/// Gives the names that would get in the way of a file: its own, and that without its extension.
fn names_around(file: &Path) -> impl Iterator<Item = Name> {
    let names = own_names(file).into_iter();
    names.flat_map(|name| [Kind::Image, Kind::Video].map(|kind| name_beside(file, kind, &name)))
}

/// The originals that a result with each name could be from, whether or not a run would convert
/// them now, each with its date. The names are in the originals' own folders.
#[derive(Debug, Default)]
pub struct Namesakes(HashMap<Name, Vec<(PathBuf, SystemTime)>>);

impl Namesakes {
    pub fn add(&mut self, file: &ScannedFile) {
        let could_have_result = |kind| file.could_have_result(kind);
        self.insert(&file.path, file.stamp.modified, could_have_result);
    }

    /// Adds a file that couldn't be opened, but may still have been converted before.
    pub fn add_unopened(&mut self, path: &Path, modified: SystemTime) {
        let could_have_result = |kind| could_have_result_by_name(path, kind);
        self.insert(path, modified, could_have_result);
    }

    fn insert(
        &mut self,
        path: &Path,
        modified: SystemTime,
        could_have_result: impl Fn(Kind) -> bool,
    ) {
        for kind in [Kind::Image, Kind::Video] {
            for name in own_names(path) {
                // Kept even if it's empty, so that others with the name are looked for.
                let namesakes = self.0.entry(name_beside(path, kind, &name)).or_default();
                if could_have_result(kind) {
                    namesakes.push((path.to_owned(), modified));
                }
            }
        }
    }

    /// Whether any file that was added shares a name with one at this path.
    #[must_use]
    pub fn share_a_name_with(&self, path: &Path) -> bool {
        own_names(path).iter().any(|name| {
            let mut kinds = [Kind::Image, Kind::Video].into_iter();
            kinds.any(|kind| self.0.contains_key(&name_beside(path, kind, name)))
        })
    }

    /// The originals that share a name with a file, whatever kind of result they could have.
    fn of_any_kind(&self, path: &Path) -> impl Iterator<Item = &Path> {
        names_around(path)
            .filter_map(|name| self.0.get(&name))
            .flatten()
            .map(|(path, _)| path.as_path())
    }

    /// The other originals that a result with one of an original's names could be from.
    fn others(
        &self,
        original: &Path,
        kind: Kind,
        name: &OsStr,
    ) -> impl Iterator<Item = &(PathBuf, SystemTime)> {
        let namesakes = self.0.get(&name_beside(original, kind, name));
        let others = namesakes.into_iter().flatten();
        others.filter(move |(path, _)| path != original)
    }
}

/// What a result of an original can be named after, in order of preference.
fn own_names(original: &Path) -> [OsString; 2] {
    [original.file_stem(), original.file_name()].map(|name| name.unwrap_or_default().to_owned())
}

fn name_beside(original: &Path, kind: Kind, name: &OsStr) -> Name {
    let folder = original.parent().unwrap_or(original);
    (folder.to_owned(), kind, comparable(name))
}

/// What a plan has to leave as it is.
pub struct Around<'a> {
    /// Files that are already known to be skipped.
    pub left_alone: &'a BTreeMap<PathBuf, SkipReason>,
    pub namesakes: &'a Namesakes,
    pub taken: Taken,
}

/// A file that will be converted, or may be once it's downloaded.
enum Accepted {
    Download(Kind),
    Image(Image, ImageFormat),
    Video(Box<AcceptedVideo>),
}

struct AcceptedVideo {
    container: Container,
    format: VideoFormat,
    result_container: ResultContainer,
    video: Video,
}

impl Accepted {
    const fn kind(&self) -> Kind {
        match self {
            Self::Download(kind) => *kind,
            Self::Image(..) => Kind::Image,
            Self::Video(_) => Kind::Video,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conversion {
    /// Not always the one it becomes.
    pub format: ImageFormat,
    pub image: Image,
    pub is_format_unchosen: bool,
    pub original: ScannedFile,
    pub result: PathBuf,
}

impl Conversion {
    #[must_use]
    pub const fn becomes_webp(&self) -> bool {
        becomes_webp(&self.image, self.format)
    }

    #[must_use]
    pub const fn is_gif_to_webp(&self) -> bool {
        matches!(self.image, Image::Gif { .. }) && self.becomes_webp()
    }

    /// Whether macOS would draw its result wrongly if that stayed grey.
    #[must_use]
    pub const fn needs_rgb(&self) -> bool {
        !self.becomes_webp() && self.image.needs_rgb_in_jxl()
    }

    /// How much space to have free before starting. A result can be larger than its original, but
    /// hardly ever larger than a decoded copy.
    #[must_use]
    pub fn space_needed(&self) -> u64 {
        self.image
            .largest_decoded_size()
            .saturating_mul(self.decoded_copies())
            .saturating_add(self.original.stamp.size)
    }

    /// How many decoded copies to have room for, whether or not any are made.
    fn decoded_copies(&self) -> u64 {
        match (self.format, self.image) {
            // One as it's stored, and one the right way up.
            (
                ImageFormat::Webp,
                Image::Jpeg { orientation, .. }
                | Image::Png { orientation, .. }
                | Image::Tiff { orientation, .. }
                | Image::WebP { orientation, .. },
            ) if orientation != Orientation::UPRIGHT => 2,
            (
                ImageFormat::Jxl,
                Image::Png {
                    jxl_reading: JxlReading::DependsOnProfile | JxlReading::Misread { .. },
                    ..
                }
                | Image::Gif { .. }
                | Image::Jpeg { .. },
            ) => self.copies_to_convert(),
            // One that `cjxl` can read as well.
            (
                ImageFormat::Jxl,
                Image::Heic {
                    colours: ImageColours::Profile,
                    ..
                }
                | Image::JpegXl { .. }
                | Image::Png {
                    jxl_reading: JxlReading::NeedsRgb(ImageColours::Profile),
                    ..
                }
                | Image::Tiff { .. }
                | Image::WebP { .. },
            ) => 1 + self.copies_to_convert(),
            // Grey ones take half as much as one with red, green, and blue.
            _ if self.needs_rgb() => 2,
            _ => 1,
        }
    }

    /// One as it's stored and one with 16 bits a channel, in case macOS would misread the original's
    /// curve. `cjxl` shows that only once it has encoded a profile.
    fn copies_to_convert(&self) -> u64 {
        if self.image.features().bits_per_channel > 8 {
            2
        } else {
            3
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoConversion {
    pub container: Container,
    pub format: VideoFormat,
    pub original: ScannedFile,
    pub result: PathBuf,
    pub result_container: ResultContainer,
    pub video: Video,
}

impl VideoConversion {
    /// How many are in each frame, or none if there's no telling.
    #[must_use]
    pub fn pixels(&self) -> u64 {
        let track = self.video.video_tracks.first();
        let dimensions = track.and_then(|track| track.dimensions);
        dimensions.map_or(0, Dimensions::pixels)
    }

    /// How much space to have free before starting. Encoding stops before a result gets as large as
    /// this, and samples are never written to the disk.
    #[must_use]
    pub const fn space_needed(&self) -> u64 {
        self.original.stamp.size
    }
}

/// Where results go.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Destination {
    /// The folder a single file is in, where the file is kept.
    Beside(PathBuf),
    /// The originals' own places. The folder is the target, or the one a single file is in.
    InPlace {
        folder: PathBuf,
        is_for_one_file: bool,
    },
    /// A folder with the same layout as the originals' own.
    Separate {
        originals: PathBuf,
        results: PathBuf,
    },
}

impl Destination {
    #[must_use]
    pub fn folder(&self) -> &Path {
        match self {
            Self::Beside(folder) | Self::InPlace { folder, .. } => folder,
            Self::Separate { results, .. } => results,
        }
    }

    #[must_use]
    pub fn originals(&self) -> &Path {
        match self {
            Self::Beside(folder) | Self::InPlace { folder, .. } => folder,
            Self::Separate { originals, .. } => originals,
        }
    }

    #[must_use]
    pub fn folder_for(&self, original: &Path) -> PathBuf {
        match self {
            Self::Beside(folder) => folder.clone(),
            Self::InPlace { folder, .. } => original.parent().unwrap_or(folder).to_owned(),
            Self::Separate { originals, results } => {
                let folder = original.parent().unwrap_or(originals);
                results.join(folder.strip_prefix(originals).unwrap_or(folder))
            }
        }
    }

    fn is_for_one_file(&self) -> bool {
        match self {
            Self::Beside(_) => true,
            Self::InPlace {
                is_for_one_file, ..
            } => *is_for_one_file,
            Self::Separate { .. } => false,
        }
    }

    /// Gives the name of a result, without an extension, from one of its original's own.
    fn name_result(&self, own_name: &OsStr) -> OsString {
        let mut name = own_name.to_owned();
        if let Self::Beside(_) = self {
            name.push(RESULTS_SUFFIX);
        }
        name
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EarlierFile {
    pub modified: SystemTime,
    pub name: OsString,
}

#[derive(Clone, Copy, Debug, Eq, Error, Ord, PartialEq, PartialOrd)]
pub enum SkipReason {
    #[error(
        "it has Active Format Description, which says which part of its picture matters and would be lost"
    )]
    ActiveFormat,
    #[error("it's already converted")]
    AlreadyConverted,
    #[error("it's already a JPEG XL")]
    AlreadyJpegXl,
    #[error("it's already in an efficient lossy format")]
    AlreadyLossy,
    #[error("it's animated, and the animation would be lost")]
    Animated,
    #[error("its audio is in a format that converto can't copy")]
    AudioFormat,
    #[error("its audio changes its format partway, which a copy can't follow")]
    AudioFormatChanges,
    #[error("a repair that may need it has to wait")]
    AwaitsRepair,
    #[error("it's a BMP {0}")]
    Bmp(BmpReason),
    #[error("it has closed captions inside its picture, which would be lost")]
    ClosedCaptions,
    #[error("it's a CMYK JPEG, which neither image encoder can read")]
    Cmyk,
    #[error("its colours or HDR details change partway, or are given in two different ways")]
    ColoursDiffer,
    #[error("macOS ignores how it describes its colours, so a JPEG XL would look different")]
    ColoursIgnored,
    #[error("it doesn't say what its colours are, so converto can't be sure of keeping them")]
    ColoursUnknown,
    #[error("its colours are described in a way that the chosen format can't store")]
    ColoursUnsupported,
    #[error("it describes its tracks in a compressed form, which converto can't check for edits")]
    CompressedDescription,
    #[error("its cover art is in a format that converto can't copy")]
    CoverArtFormat,
    #[error("it has a brightness curve that macOS would misread in a lossless JPEG XL")]
    CurveForLosslessJxl,
    #[error("it's damaged")]
    Damaged,
    #[error("the JPEG inside it may be damaged, so it's best kept as it is")]
    DamagedJpeg,
    #[error("it's in a kind of Dolby Vision that would be lost")]
    DolbyVision,
    #[error(
        "it's in Dolby Vision without the screen it was made on, which H.265 needs but AV1 doesn't"
    )]
    DolbyVisionForH265,
    #[error("it's in HDR10+ or a similar kind of HDR that would be lost")]
    DynamicHdr,
    #[error("an editing app changed its speed, length, or sound in a way that would be lost")]
    Edited,
    #[error("it's encrypted")]
    Encrypted,
    #[error(
        "it holds more than its main picture, such as an HDR gain map or a depth map, which would be lost"
    )]
    ExtraPicture,
    #[error(
        "it has a gamma and unusual primary colours or white, which macOS would misread in a JPEG XL"
    )]
    GammaAndCoordinates,
    #[error("it's HDR, which a WebP can't store")]
    HdrForWebP,
    #[error("an edit cuts into its sound, subtitles, or chapters in a way that a copy can't keep")]
    HiddenByEdit,
    #[error("it's an image, and this run only converts videos")]
    ImagesLeftOut,
    #[error("it's interlaced")]
    Interlaced,
    #[error(
        "its IPTC caption or other details don't say how their accents and symbols are stored, so copying them could garble them"
    )]
    IptcEncoding,
    #[error("its IPTC caption or other details can't be read or copied safely")]
    IptcUnreadable,
    #[error(
        "another MKV is played together with it, as an episode is with its opening, and wouldn't find a result"
    )]
    Linked,
    #[error("it's half of a Live Photo, whose two files belong together")]
    LivePhoto,
    #[error("it has EXIF or XMP data that converto can't keep in this format")]
    LostMetadata,
    #[error("it has no extension")]
    MissingExtension,
    #[error("it's a motion photo, and its video would be lost")]
    MotionPhoto,
    #[error("the installed `heif-dec` can't decode HEIC")]
    NoHeicDecoder,
    #[error("there isn't enough free space to convert it")]
    NoRoom,
    #[error(
        "converting a TIFF or BMP takes `cjxl`, `djxl`, and `ffmpeg`, and one of those is missing, too old, or broken"
    )]
    NoTools,
    #[error("every name that its result could have is taken or too long")]
    NoUsableName,
    #[error("it has no video track")]
    NoVideoTrack,
    #[error(
        "its width or height is odd, which H.265 can't store but recent versions of AV1's encoder can (SVT-AV1 3 and later)"
    )]
    OddSizeForH265,
    #[error("it's only in the cloud")]
    OnlyInCloud,
    #[error("its pixel shape or rotation changes partway, or is given in two different ways")]
    PictureShapeChanges,
    #[error("its picture size changes partway")]
    PictureSizeChanges,
    #[error("its colours aren't stored as 8-bit or 10-bit 4:2:0")]
    PixelFormat,
    #[error("it may be half of a Live Photo, and part of that is only in the cloud")]
    PossibleLivePhotoInCloud,
    #[error("it may be half of a Live Photo, and converto couldn't check")]
    PossibleLivePhotoUnread,
    #[error("it may be half of a Live Photo, and converto can't tell without `ffprobe`")]
    PossibleLivePhotoWithoutFfprobe,
    #[error("its colours are stored already multiplied by their opacity, and would get darker")]
    PremultipliedOpacity,
    #[error("it has a colour profile that macOS may not open in a JPEG XL")]
    ProfileForJxl,
    #[error("its result has a different modification date, and may be out of date")]
    ResultDiffers,
    #[error("a result already there could be from this file or another with its name")]
    ResultUnclear,
    #[error("it has several hard links, so converting it would free no space")]
    SeveralHardLinks,
    #[error("it has several video tracks")]
    SeveralVideoTracks,
    #[error("it's several videos joined into one file, and ffmpeg can miss all but the first")]
    SeveralVideos,
    #[error(
        "its sound tracks may be in the same language, and a copy wouldn't say if they're for different regions"
    )]
    SimilarLanguages,
    #[error(
        "its picture is transparent, stereo, 360°, or special in another way that would be lost"
    )]
    SpecialPicture,
    #[error("its subtitles are in a format that converto can't copy")]
    SubtitleFormat,
    #[error("the installed ffmpeg can't tell how long its subtitles last, but a newer one might")]
    SubtitleLength,
    #[error("its subtitles count their times from before it starts, which a copy would get wrong")]
    SubtitleTimes,
    #[error("it's a TIFF {0}")]
    Tiff(TiffReason),
    #[error("it has more than the 8 bits a channel that a WebP can store")]
    TooDeepForWebP,
    #[error("it's over 16,383 pixels a side, which is the most a WebP can store")]
    TooLargeForWebP,
    #[error("its colours are more precise than converto can keep")]
    TooPrecise,
    #[error("its metadata isn't clear about its rotation, so apps could show it different ways up")]
    UnclearRotation,
    #[error("the installed ffmpeg can't decode it")]
    UndecodableVideo,
    #[error("its extension isn't a common one for images or videos")]
    UnfamiliarExtension,
    #[error("it has a track that ffmpeg can't identify")]
    UnidentifiedTrack,
    #[error("ffprobe can't read it, so it may be damaged")]
    UnreadableVideo,
    #[error("the JPEG inside it can't be restored, so converto can't tell what would be lost")]
    UnrestorableJpeg,
    #[error("converto can't convert this kind of file")]
    Unsupported,
    #[error("converting it would change how it looks, or leave out some of its details")]
    UnsupportedHeic,
    #[error("it's a raw photo or AVIF, which converto can't convert")]
    UnsupportedImage,
    #[error(
        "it has chapters that a copy can't keep, such as nested or hidden ones, several versions of them, or ones that play it in another order"
    )]
    UnusualChapters,
    #[error("its audio is for an unusual set of speakers, which a copy wouldn't say")]
    UnusualSpeakers,
    #[error("it's a video, and this run only converts images")]
    VideosLeftOut,
}

/// Why a BMP is skipped, as the end of a sentence that has already said it's one.
#[derive(Clone, Copy, Debug, Eq, Error, Ord, PartialEq, PartialOrd)]
pub enum BmpReason {
    #[error(
        "compressed in a way that converto can't be sure of decoding exactly, such as with run-length encoding"
    )]
    Compression,
    #[error(
        "that converto's two ways of decoding don't both read as the same picture, so it may be damaged"
    )]
    Decodings,
    #[error("with a fourth channel that may be opacity, or may mean nothing")]
    Opacity,
    #[error("with 16 bits a pixel, which converto can't be sure of decoding exactly")]
    SixteenBits,
    #[error("with more pixels than ffmpeg can decode, which is about 268 million")]
    TooLarge,
    #[error("stored in a way that converto can't be sure of decoding exactly")]
    Unusual,
}

/// Why a TIFF is skipped, as the end of a sentence that has already said it's one.
#[derive(Clone, Copy, Debug, Eq, Error, Ord, PartialEq, PartialOrd)]
pub enum TiffReason {
    #[error(
        "whose captions or other details differ between IPTC and XMP, and only those in XMP would be kept"
    )]
    CaptionsDiffer,
    #[error("with extra channels, or opacity that converto can't be sure of keeping")]
    Channels,
    #[error("in CMYK or other colours that converto can't convert")]
    Colours,
    #[error(
        "compressed in a way that converto can't be sure of decoding exactly, such as with a JPEG inside"
    )]
    Compression,
    #[error(
        "that converto's two ways of decoding don't both read as the same picture, so it may be damaged"
    )]
    Decodings,
    #[error(
        "with details that converto can't be sure of keeping, such as a place on a map or a camera's own data"
    )]
    Details,
    #[error("with layers, which would be lost")]
    Layers,
    #[error("whose colours aren't stored as whole numbers of 8 or 16 bits")]
    Levels,
    #[error("with several pages or pictures, and all but one would be lost")]
    Pictures,
    #[error("stored in tiles, which ffmpeg can decode wrongly")]
    Tiles,
    #[error("with more pixels than ffmpeg can decode, which is about 268 million")]
    TooLarge,
    #[error("stored in a way that converto can't be sure of decoding exactly")]
    Unusual,
}

impl SkipReason {
    /// Whether a video is skipped for this only once it's known to have a video track.
    #[must_use]
    pub const fn shows_video_track(self) -> bool {
        matches!(
            self,
            Self::ActiveFormat
                | Self::AudioFormat
                | Self::AudioFormatChanges
                | Self::ClosedCaptions
                | Self::ColoursDiffer
                | Self::CoverArtFormat
                | Self::DolbyVision
                | Self::DolbyVisionForH265
                | Self::DynamicHdr
                | Self::HiddenByEdit
                | Self::Interlaced
                | Self::NoRoom
                | Self::NoUsableName
                | Self::OddSizeForH265
                | Self::PictureShapeChanges
                | Self::PictureSizeChanges
                | Self::PixelFormat
                | Self::SeveralVideoTracks
                | Self::SimilarLanguages
                | Self::SpecialPicture
                | Self::SubtitleFormat
                | Self::SubtitleLength
                | Self::SubtitleTimes
                | Self::UndecodableVideo
                | Self::UnidentifiedTrack
                | Self::UnusualSpeakers
        )
    }

    /// The reason to skip an original because of an extra, unless its result would keep it.
    #[must_use]
    pub const fn for_extra(extra: Extra, format: ImageFormat) -> Option<Self> {
        match (extra, format) {
            (
                Extra::ExtendedMetadata | Extra::IptcEncoding | Extra::IptcUnreadable,
                ImageFormat::JxlLossless,
            ) => None,
            (Extra::ExtendedMetadata, ImageFormat::Jxl | ImageFormat::Webp)
            | (Extra::LostMetadata, _) => Some(Self::LostMetadata),
            (Extra::DamagedProfile, _) => Some(Self::Damaged),
            (Extra::IptcEncoding, ImageFormat::Jxl | ImageFormat::Webp) => Some(Self::IptcEncoding),
            (Extra::IptcUnreadable, ImageFormat::Jxl | ImageFormat::Webp) => {
                Some(Self::IptcUnreadable)
            }
            (Extra::Picture, _) => Some(Self::ExtraPicture),
            (Extra::UnclearRotation, _) => Some(Self::UnclearRotation),
            (Extra::Video, _) => Some(Self::MotionPhoto),
        }
    }
}

impl SkipReason {
    const fn is_damage(self) -> bool {
        matches!(
            self,
            Self::Damaged | Self::DamagedJpeg | Self::UndecodableVideo | Self::UnreadableVideo
        )
    }

    /// Whether to say that a file skipped for it has the wrong extension. One that was converted
    /// earlier has a result with the right one.
    #[must_use]
    pub const fn reports_misnamed(self) -> bool {
        !matches!(self, Self::AlreadyConverted | Self::OnlyInCloud)
    }

    #[must_use]
    pub const fn left_out(kind: Kind) -> Self {
        match kind {
            Kind::Image => Self::ImagesLeftOut,
            Kind::Video => Self::VideosLeftOut,
        }
    }
}

impl From<Unread> for SkipReason {
    fn from(unread: Unread) -> Self {
        match unread {
            Unread::OnlyInCloud => Self::OnlyInCloud,
            Unread::SeveralHardLinks => Self::SeveralHardLinks,
        }
    }
}

impl From<BmpProblem> for SkipReason {
    fn from(problem: BmpProblem) -> Self {
        match problem {
            BmpProblem::ColourDetails => Self::ColoursUnsupported,
            BmpProblem::Compression => Self::Bmp(BmpReason::Compression),
            BmpProblem::CutShort => Self::Damaged,
            BmpProblem::Opacity => Self::Bmp(BmpReason::Opacity),
            BmpProblem::SixteenBits => Self::Bmp(BmpReason::SixteenBits),
            BmpProblem::TooLarge => Self::Bmp(BmpReason::TooLarge),
            BmpProblem::Unusual => Self::Bmp(BmpReason::Unusual),
        }
    }
}

impl From<TiffProblem> for SkipReason {
    fn from(problem: TiffProblem) -> Self {
        match problem {
            TiffProblem::CaptionsDiffer => Self::Tiff(TiffReason::CaptionsDiffer),
            TiffProblem::Channels => Self::Tiff(TiffReason::Channels),
            TiffProblem::ColourDetails => Self::ColoursUnsupported,
            TiffProblem::Colours => Self::Tiff(TiffReason::Colours),
            TiffProblem::Compression => Self::Tiff(TiffReason::Compression),
            TiffProblem::CutShort => Self::Damaged,
            TiffProblem::Details => Self::Tiff(TiffReason::Details),
            // Only an exact repack of a JPEG could keep one.
            TiffProblem::Extra(extra) => {
                Self::for_extra(extra, ImageFormat::Jxl).unwrap_or(Self::Tiff(TiffReason::Details))
            }
            TiffProblem::Layers => Self::Tiff(TiffReason::Layers),
            TiffProblem::Levels => Self::Tiff(TiffReason::Levels),
            TiffProblem::RawPhoto => Self::UnsupportedImage,
            TiffProblem::SeveralPictures => Self::Tiff(TiffReason::Pictures),
            TiffProblem::Tiles => Self::Tiff(TiffReason::Tiles),
            TiffProblem::TooLarge => Self::Tiff(TiffReason::TooLarge),
            TiffProblem::Unusual => Self::Tiff(TiffReason::Unusual),
        }
    }
}

/// Plans every file around some others, where `list` gives the files already in a folder of results,
/// `identify_results` the kind of original that each of those could be from, and `read_video` what a
/// video holds if it can be read.
pub fn plan(
    mut files: Vec<ScannedFile>,
    choices: Choices,
    destination: &Destination,
    around: Around,
    list: impl FnMut(&Path) -> Vec<EarlierFile>,
    identify_results: impl FnOnce(Vec<PathBuf>) -> HashMap<PathBuf, Kind>,
    mut read_video: impl FnMut(&Path, Container) -> Option<Video>,
) -> Plan {
    files.sort_by(|one, other| one.path.cmp(&other.path));
    let Around {
        left_alone,
        namesakes,
        taken,
    } = around;
    let mut names = Names {
        destination,
        earlier: HashMap::new(),
        list,
        namesakes,
        results: HashMap::new(),
        taken,
    };
    let mut plan = Plan::default();
    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    for file in files {
        if !destination.is_for_one_file() && !is_considered(&file, choices) {
            continue;
        }
        if let Some(&reason) = left_alone.get(&file.path) {
            plan.skipped.push((file.path, reason));
            continue;
        }
        match accept(&file, choices, destination, &mut read_video) {
            Ok(as_what) => accepted.push((file, as_what)),
            Err(reason) => refused.push((file, reason)),
        }
    }
    let accepted_files = accepted.iter().map(|(file, _)| file);
    let considered = accepted_files.chain(refused.iter().map(|(file, _)| file));
    names.results = identify_results(names.find_earlier_files(considered));
    for (file, reason) in refused {
        let reason = names.find_edit(&file, choices, reason).unwrap_or(reason);
        plan.skipped.push((file.path, reason));
    }
    accepted.retain(|(file, as_what)| {
        let reason = names.find_earlier_result(file, as_what.kind());
        let skipped = reason.map(|reason| (file.path.clone(), reason));
        plan.skipped.extend(skipped);
        reason.is_none()
    });
    // A file that's only in the cloud gets a name even if it's left there, or another could have a
    // different name once it's downloaded.
    for (file, as_what) in accepted {
        let path = file.path.clone();
        let mut assign = |kind, extension| names.assign(&file, kind, extension);
        let refused = match as_what {
            Accepted::Download(kind) => {
                for extension in extensions_once_downloaded(&file, kind, choices) {
                    // What it becomes may still have a free name, which is known once it's here.
                    let _ = assign(kind, extension);
                }
                if choices.cloud == Some(Cloud::Download) {
                    plan.downloads.push(file);
                    continue;
                }
                SkipReason::OnlyInCloud
            }
            Accepted::Image(image, format) => {
                match assign(Kind::Image, extension(&image, format)) {
                    Ok(result) => {
                        plan.conversions.push(Conversion {
                            format,
                            image,
                            is_format_unchosen: choices.leaves_format_unchosen(image.group()),
                            original: file,
                            result,
                        });
                        continue;
                    }
                    Err(reason) => reason,
                }
            }
            Accepted::Video(accepted) => {
                let AcceptedVideo {
                    container,
                    format,
                    result_container,
                    video,
                } = *accepted;
                match assign(Kind::Video, result_container.extension()) {
                    Ok(result) => {
                        plan.video_conversions.push(VideoConversion {
                            container,
                            format,
                            original: file,
                            result,
                            result_container,
                            video,
                        });
                        continue;
                    }
                    Err(reason) => reason,
                }
            }
        };
        plan.skipped.push((path, refused));
    }
    plan.skipped.sort_by(|(one, _), (other, _)| one.cmp(other));
    plan.taken = names.taken;
    plan
}

fn accept(
    file: &ScannedFile,
    choices: Choices,
    destination: &Destination,
    read_video: impl FnMut(&Path, Container) -> Option<Video>,
) -> Result<Accepted, SkipReason> {
    if let Some(kind) = kind_to_download(file, choices) {
        return Ok(Accepted::Download(kind));
    }
    if let Contents::Video(container) = file.contents {
        let video = accept_video(file, container, choices, destination, read_video)?;
        return Ok(Accepted::Video(Box::new(video)));
    }
    let (image, format) = convertible_image(file, choices, destination)?;
    Ok(Accepted::Image(image, format))
}

/// The kind that a file seems to be from its extension, if it's only in the cloud and the run could
/// convert it.
#[must_use]
pub fn kind_to_download(file: &ScannedFile, choices: Choices) -> Option<Kind> {
    match file.extension {
        Extension::Common(kind)
            if file.is_only_in_cloud()
                && !file.has_unsupported_extension()
                && choices.include(kind) =>
        {
            Some(kind)
        }
        _ => None,
    }
}

/// Whether planning a file would read what video it holds.
#[must_use]
pub fn would_read_video(file: &ScannedFile, choices: Choices, destination: &Destination) -> bool {
    matches!(file.contents, Contents::Video(_))
        && choices.include(Kind::Video)
        && check_extension(file, destination).is_ok()
}

fn check_extension(file: &ScannedFile, destination: &Destination) -> Result<(), SkipReason> {
    match file.extension {
        Extension::Missing if !destination.is_for_one_file() => Err(SkipReason::MissingExtension),
        Extension::Unfamiliar => Err(SkipReason::UnfamiliarExtension),
        Extension::Common(_) | Extension::Missing => Ok(()),
    }
}

/// Whether a file found in a folder is of a kind that the run converts.
fn is_considered(file: &ScannedFile, choices: Choices) -> bool {
    match (file.contents, file.extension) {
        (
            Contents::AnimatedHeic
            | Contents::Damaged
            | Contents::Image(_)
            | Contents::UnsuitableBmp(_)
            | Contents::UnsuitableTiff { .. }
            | Contents::UnsupportedHeic
            | Contents::UnsupportedImage(_),
            _,
        ) => choices.include(Kind::Image),
        (Contents::Unread(_) | Contents::Unsupported, Extension::Common(kind)) => {
            choices.include(kind)
        }
        (Contents::Unread(_) | Contents::Unsupported, _) => false,
        (Contents::Video(_), _) => choices.include(Kind::Video),
    }
}

struct Names<'a, List> {
    destination: &'a Destination,
    earlier: HashMap<PathBuf, HashMap<OsString, Vec<EarlierFile>>>,
    list: List,
    namesakes: &'a Namesakes,
    /// The kind of original that each result already there could be from.
    results: HashMap<PathBuf, Kind>,
    taken: Taken,
}

impl<List: FnMut(&Path) -> Vec<EarlierFile>> Names<'_, List> {
    /// Lists the files already there that could be results of some originals or of others that share
    /// a name with them, going by their names.
    fn find_earlier_files<'f>(
        &mut self,
        originals: impl Iterator<Item = &'f ScannedFile>,
    ) -> Vec<PathBuf> {
        if matches!(self.destination, Destination::InPlace { .. }) {
            return Vec::new();
        }
        let namesakes = self.namesakes;
        let paths: HashSet<_> = originals
            .flat_map(|original| {
                let others = namesakes.of_any_kind(&original.path);
                others.chain([original.path.as_path()])
            })
            .collect();
        let mut found = HashSet::new();
        for path in paths {
            let folder = self.destination.folder_for(path);
            for own_name in own_names(path) {
                let name = self.destination.name_result(&own_name);
                let files = self.earlier_files(&folder, &name).iter();
                found.extend(files.map(|file| folder.join(&file.name)));
            }
        }
        found.into_iter().collect()
    }

    /// Gives the reason to skip an original that an earlier run seems to have converted.
    fn find_earlier_result(&mut self, original: &ScannedFile, kind: Kind) -> Option<SkipReason> {
        if matches!(self.destination, Destination::InPlace { .. }) {
            return None;
        }
        self.find_same_date(original, kind)
            .or_else(|| self.find_other_date(original, kind))
    }

    /// Gives a better reason to skip a file that can't be converted, if it could be before an edit.
    fn find_edit(
        &mut self,
        file: &ScannedFile,
        choices: Choices,
        reason: SkipReason,
    ) -> Option<SkipReason> {
        if reason.is_damage() || matches!(self.destination, Destination::InPlace { .. }) {
            return None;
        }
        [Kind::Image, Kind::Video]
            .into_iter()
            .filter(|&kind| choices.include(kind))
            // An edit can change its contents, but not its name.
            .filter(|&kind| {
                file.could_have_result(kind) || could_have_result_by_name(&file.path, kind)
            })
            .find_map(|kind| {
                let has_same_date = self.find_same_date(file, kind).is_some();
                (!has_same_date).then(|| self.find_other_date(file, kind))?
            })
    }

    fn find_same_date(&mut self, original: &ScannedFile, kind: Kind) -> Option<SkipReason> {
        let modified = original.stamp.modified;
        let mut unclear = None;
        for own_name in own_names(&original.path) {
            if !self
                .earlier_dates(&original.path, kind, &own_name)
                .contains(&modified)
            {
                continue;
            }
            let mut others = self.namesakes.others(&original.path, kind, &own_name);
            if !others.any(|(_, other)| *other == modified) {
                return Some(SkipReason::AlreadyConverted);
            }
            unclear = Some(SkipReason::ResultUnclear);
        }
        unclear
    }

    /// Looks for a result that has the date of no original, as after its own was edited.
    fn find_other_date(&mut self, original: &ScannedFile, kind: Kind) -> Option<SkipReason> {
        let namesakes = self.namesakes;
        // The longer name says more about whose result it is.
        for own_name in own_names(&original.path).into_iter().rev() {
            let mut dates = self.earlier_dates(&original.path, kind, &own_name);
            let others = || namesakes.others(&original.path, kind, &own_name);
            dates.retain(|date| others().all(|(_, other)| other != date));
            if dates.is_empty() {
                continue;
            }
            let is_only_from_this = others().all(|(path, modified)| {
                let mut names = own_names(path).into_iter();
                names.any(|name| self.earlier_dates(path, kind, &name).contains(modified))
            });
            return Some(if is_only_from_this {
                SkipReason::ResultDiffers
            } else {
                SkipReason::ResultUnclear
            });
        }
        None
    }

    /// Where a result named after an original would go, its name there, and how that's looked up.
    fn place(&self, original: &Path, kind: Kind, own_name: &OsStr) -> (PathBuf, OsString, Name) {
        let folder = self.destination.folder_for(original);
        let name = self.destination.name_result(own_name);
        let taken = (folder.clone(), kind, comparable(&name));
        (folder, name, taken)
    }

    /// The dates of the results already there that are named after an original, unless another has
    /// been given that name.
    fn earlier_dates(&mut self, original: &Path, kind: Kind, own_name: &OsStr) -> Vec<SystemTime> {
        let (folder, name, taken) = self.place(original, kind, own_name);
        if !self.taken.is_free_for(original, &taken) {
            return Vec::new();
        }
        let mut files = self.earlier_files(&folder, &name).to_vec();
        files.retain(|file| self.results.get(&folder.join(&file.name)) == Some(&kind));
        files.into_iter().map(|file| file.modified).collect()
    }

    /// Names the result of an original, which can share its name with a result of the other kind.
    fn assign(
        &mut self,
        original: &ScannedFile,
        kind: Kind,
        extension: &str,
    ) -> Result<PathBuf, SkipReason> {
        if matches!(self.destination, Destination::InPlace { .. }) {
            let folder = self.destination.folder_for(&original.path);
            return self.assign_in_place(original, kind, extension, &folder);
        }
        let mut own_names = own_names(&original.path);
        // A name that another original could have given it wouldn't tell a later run whose it is.
        own_names.sort_by_key(|own_name| {
            let mut others = self.namesakes.others(&original.path, kind, own_name);
            others.next().is_some()
        });
        for own_name in own_names {
            let (folder, mut name, taken) = self.place(&original.path, kind, &own_name);
            let is_there = |file: &EarlierFile| has_extension(&file.name, extension);
            if !self.taken.is_free_for(&original.path, &taken)
                || self.earlier_files(&folder, &name).iter().any(is_there)
                || !self
                    .earlier_dates(&original.path, kind, &own_name)
                    .is_empty()
            {
                continue;
            }
            name.push(".");
            name.push(extension);
            if is_too_long(&name) {
                continue;
            }
            self.taken.0.insert(taken, original.path.clone());
            return Ok(folder.join(name));
        }
        Err(SkipReason::NoUsableName)
    }

    /// Finds a name that no other file has, though the original itself may.
    fn assign_in_place(
        &mut self,
        original: &ScannedFile,
        kind: Kind,
        extension: &str,
        folder: &Path,
    ) -> Result<PathBuf, SkipReason> {
        for mut name in own_names(&original.path) {
            let has_other = self.earlier_files(folder, &name).iter().any(|file| {
                let is_original = Some(file.name.as_os_str()) == original.path.file_name();
                !is_original && has_extension(&file.name, extension)
            });
            name.push(".");
            name.push(extension);
            let taken = (folder.to_owned(), kind, comparable(&name));
            if !has_other && !is_too_long(&name) && self.taken.is_free_for(&original.path, &taken) {
                self.taken.0.insert(taken, original.path.clone());
                return Ok(folder.join(name));
            }
        }
        Err(SkipReason::NoUsableName)
    }

    /// The files already there with this name and any extension.
    fn earlier_files(&mut self, folder: &Path, name: &OsStr) -> &[EarlierFile] {
        let earlier = self.earlier.entry(folder.to_owned()).or_insert_with(|| {
            let mut files: HashMap<_, Vec<_>> = HashMap::new();
            for file in (self.list)(folder) {
                let name = Path::new(&file.name).file_stem().unwrap_or_default();
                files.entry(comparable(name)).or_default().push(file);
            }
            files
        });
        earlier.get(&comparable(name)).map_or(&[], Vec::as_slice)
    }
}

fn has_extension(name: &OsStr, extension: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
}

fn comparable(name: &OsStr) -> OsString {
    name.to_str()
        .map_or_else(|| name.to_owned(), |name| folded(name).into())
}

/// Gives a name in one case and form of Unicode, because many disks take others as the same.
pub(crate) fn folded(name: &str) -> String {
    /// A Turkish letter that disks tell from an `i`, though both have the same capital in Unicode.
    const DOTLESS: &str = "ı";

    if name.is_ascii() {
        return name.to_ascii_uppercase();
    }
    // Only both changes give the same for every form of a letter, such as a Greek sigma or a German ẞ.
    // Changing the case first could leave accents in a different order.
    let lower = name.nfd().collect::<String>().to_lowercase();
    let upper: Vec<_> = lower.split(DOTLESS).map(str::to_uppercase).collect();
    upper.join(DOTLESS).nfc().collect()
}

fn is_too_long(name: &OsStr) -> bool {
    /// In bytes on Linux, and in units of UTF-16 on a Mac's own disks.
    const LONGEST: usize = 255;

    let length = if cfg!(target_os = "macos") {
        name.to_string_lossy().encode_utf16().count()
    } else {
        name.len()
    };
    length > LONGEST
}

fn convertible_image(
    file: &ScannedFile,
    choices: Choices,
    destination: &Destination,
) -> Result<(Image, ImageFormat), SkipReason> {
    let image = match file.contents {
        Contents::AnimatedHeic => Err(SkipReason::Animated),
        Contents::Damaged => Err(SkipReason::Damaged),
        Contents::Image(image) => Ok(image),
        Contents::Unread(unread) => {
            return Err(match file.extension {
                _ if file.is_only_in_cloud() && file.has_unsupported_extension() => {
                    SkipReason::Unsupported
                }
                Extension::Common(kind) if file.is_only_in_cloud() && !choices.include(kind) => {
                    SkipReason::left_out(kind)
                }
                _ => unread.into(),
            });
        }
        Contents::UnsuitableBmp(problem) => Err(problem.into()),
        Contents::UnsuitableTiff { format, .. }
            if format != Format::Tiff && file.extension == Extension::Unfamiliar =>
        {
            return Err(SkipReason::UnsupportedImage);
        }
        Contents::UnsuitableTiff { problem, .. } => Err(problem.into()),
        Contents::Unsupported | Contents::Video(_) => return Err(SkipReason::Unsupported),
        Contents::UnsupportedHeic => Err(SkipReason::UnsupportedHeic),
        Contents::UnsupportedImage(_) => return Err(SkipReason::UnsupportedImage),
    };
    if !choices.include(Kind::Image) {
        return Err(SkipReason::ImagesLeftOut);
    }
    check_extension(file, destination)?;
    let image = image?;
    let format = choices
        .image_format(image.group())
        .ok_or(SkipReason::ImagesLeftOut)?;
    match reason_to_skip(&image, format) {
        Some(reason) => Err(reason),
        None => Ok((image, format)),
    }
}

fn reason_to_skip(image: &Image, format: ImageFormat) -> Option<SkipReason> {
    match image {
        Image::Jpeg { ink: Ink::Cmyk, .. } => return Some(SkipReason::Cmyk),
        Image::JpegXl { .. } if format == ImageFormat::JxlLossless => {
            return Some(SkipReason::AlreadyJpegXl);
        }
        Image::JpegXl {
            motion: Motion::Animated,
            ..
        }
        | Image::Png {
            motion: Motion::Animated,
            ..
        }
        | Image::WebP {
            motion: Motion::Animated,
            ..
        } => return Some(SkipReason::Animated),
        Image::JpegXl {
            compression: Compression::Lossy,
            ..
        }
        | Image::WebP {
            compression: Compression::Lossy,
            ..
        } => return Some(SkipReason::AlreadyLossy),
        Image::JpegXl {
            has_premultiplied_opacity: true,
            ..
        } => return Some(SkipReason::PremultipliedOpacity),
        _ => {}
    }
    let features = image.features();
    if let Some(reason) = features
        .extra
        .and_then(|extra| SkipReason::for_extra(extra, format))
    {
        return Some(reason);
    }
    if let Image::Heic {
        colours: ImageColours::Undescribed,
        ..
    } = image
    {
        return Some(SkipReason::ColoursUnknown);
    }
    if let Image::Jpeg {
        colours: JpegColours::Other,
        ..
    } = image
    {
        return Some(SkipReason::ColoursUnsupported);
    }
    if becomes_webp(image, format) {
        return reason_against_webp(image);
    }
    reason_against_jxl(image, format)
}

fn reason_against_jxl(image: &Image, format: ImageFormat) -> Option<SkipReason> {
    let features = image.features();
    if features.bits_per_channel > jxl::MOST_BITS_PER_CHANNEL {
        return Some(SkipReason::TooPrecise);
    }
    if features.has_risky_profile {
        return Some(SkipReason::ProfileForJxl);
    }
    match image {
        Image::Heic {
            colours: ImageColours::Numbered { curve, primaries },
            ..
        }
        | Image::Png {
            jxl_reading: JxlReading::NeedsRgb(ImageColours::Numbered { curve, primaries }),
            ..
        } if jxl::colour_space(*primaries, *curve).is_none() => {
            Some(SkipReason::ColoursUnsupported)
        }
        Image::Png {
            jxl_reading: JxlReading::MisreadWithCoordinates,
            ..
        } => Some(SkipReason::GammaAndCoordinates),
        // Only changing its pixels would help.
        Image::Png {
            jxl_reading: JxlReading::Misread { .. },
            ..
        } if format == ImageFormat::JxlLossless => Some(SkipReason::CurveForLosslessJxl),
        Image::Png {
            jxl_reading: JxlReading::MisreadOriginal,
            ..
        } => Some(SkipReason::ColoursIgnored),
        _ => None,
    }
}

fn reason_against_webp(image: &Image) -> Option<SkipReason> {
    let features = image.features();
    if features.range == Range::High {
        return Some(SkipReason::HdrForWebP);
    }
    if features.bits_per_channel > webp::MOST_BITS_PER_CHANNEL {
        return Some(SkipReason::TooDeepForWebP);
    }
    if features.loses_colours_as_webp {
        return Some(SkipReason::ColoursUnsupported);
    }
    let Dimensions { height, width } = image.dimensions();
    (height.max(width) > webp::LONGEST_SIDE).then_some(SkipReason::TooLargeForWebP)
}

/// An animated GIF becomes a WebP whichever format is chosen.
pub(crate) const fn becomes_webp(image: &Image, format: ImageFormat) -> bool {
    matches!(format, ImageFormat::Webp) || image.is_animated_gif()
}

/// Those that the result of a file could have, going only by what it seems to be.
fn extensions_once_downloaded(
    file: &ScannedFile,
    kind: Kind,
    choices: Choices,
) -> &'static [&'static str] {
    match (kind, choices.image_format(file.likely_group())) {
        (Kind::Image, Some(ImageFormat::Webp)) => &["webp"],
        (Kind::Image, _) => &["jxl", "webp"],
        (Kind::Video, _) => &["mkv", "mp4"],
    }
}

const fn extension(image: &Image, format: ImageFormat) -> &'static str {
    if becomes_webp(image, format) {
        "webp"
    } else {
        "jxl"
    }
}

fn accept_video(
    file: &ScannedFile,
    container: Container,
    choices: Choices,
    destination: &Destination,
    mut read_video: impl FnMut(&Path, Container) -> Option<Video>,
) -> Result<AcceptedVideo, SkipReason> {
    let format = choices.videos.ok_or(SkipReason::VideosLeftOut)?;
    check_extension(file, destination)?;
    let video = read_video(&file.path, container).ok_or(SkipReason::UnreadableVideo)?;
    Ok(AcceptedVideo {
        container,
        format,
        result_container: video::accept(&video, container, format)?,
        video,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::cli::{Misnamed, Mode, Originals};
    use crate::known_folder::Identity;
    use crate::scan::{Features, Format, Orientation, Stamp, Subfolders};

    const CHOICES: Choices = Choices {
        cloud: None,
        images: Some(ImageFormat::Jxl),
        misnamed: Misnamed::Leave,
        mode: Mode::Fast,
        originals: Originals::Keep,
        subfolders: Subfolders::Included,
        tiffs_and_bmps: Some(ImageFormat::JxlLossless),
        videos: None,
    };
    const ANIMATED: Contents = Contents::Image(Image::Png {
        dimensions: Dimensions {
            height: 1,
            width: 1,
        },
        features: Features::PLAIN,
        has_needless_numbers: false,
        has_unused_profile: false,
        jxl_reading: JxlReading::ReadProperly,
        motion: Motion::Animated,
        orientation: Orientation::UPRIGHT,
    });
    const DNG: Contents = Contents::UnsupportedImage(Format::Dng);
    const IN_CLOUD: Contents = Contents::Unread(Unread::OnlyInCloud);
    const PNG: Contents = Contents::Image(Image::Png {
        dimensions: Dimensions {
            height: 1,
            width: 1,
        },
        features: Features::PLAIN,
        has_needless_numbers: false,
        has_unused_profile: false,
        jxl_reading: JxlReading::ReadProperly,
        motion: Motion::Still,
        orientation: Orientation::UPRIGHT,
    });

    fn file(name: &str, contents: Contents, extension: Extension) -> ScannedFile {
        ScannedFile {
            contents,
            extension,
            identity: Identity::of(Path::new("/")).unwrap(),
            path: Path::new("/Holiday").join(name),
            stamp: Stamp {
                modified: SystemTime::UNIX_EPOCH,
                size: 1,
            },
        }
    }

    fn dated(name: &str, contents: Contents, modified: SystemTime) -> ScannedFile {
        let mut file = file(name, contents, Extension::of(Path::new(name)));
        file.stamp.modified = modified;
        file
    }

    fn plan_folder(files: Vec<ScannedFile>) -> Plan {
        let destination = Destination::Separate {
            originals: "/Holiday".into(),
            results: "/Holiday (converted)".into(),
        };
        plan_simply(files, CHOICES, &destination, &BTreeMap::new(), |_| {
            Vec::new()
        })
    }

    fn plan_simply(
        files: Vec<ScannedFile>,
        choices: Choices,
        destination: &Destination,
        left_alone: &BTreeMap<PathBuf, SkipReason>,
        list: impl FnMut(&Path) -> Vec<EarlierFile>,
    ) -> Plan {
        let namesakes = namesakes_among(&files);
        let around = Around {
            left_alone,
            namesakes: &namesakes,
            taken: Taken::default(),
        };
        plan(
            files,
            choices,
            destination,
            around,
            list,
            all_images,
            |_, _| None,
        )
    }

    fn all_images(files: Vec<PathBuf>) -> HashMap<PathBuf, Kind> {
        files.into_iter().map(|file| (file, Kind::Image)).collect()
    }

    fn namesakes_among(files: &[ScannedFile]) -> Namesakes {
        let mut namesakes = Namesakes::default();
        for file in files {
            namesakes.add(file);
        }
        namesakes
    }

    #[test]
    fn an_image_needs_room_for_decoded_copies_as_well_as_its_own_size() {
        const ORIGINAL: u64 = 1_000;
        const PIXELS: u64 = 40 * 30;
        let dimensions = Dimensions {
            height: 30,
            width: 40,
        };
        let png = |orientation| Image::Png {
            dimensions,
            features: Features::PLAIN,
            has_needless_numbers: false,
            has_unused_profile: false,
            jxl_reading: JxlReading::ReadProperly,
            motion: Motion::Still,
            orientation,
        };
        let heic = |bits_per_channel| Image::Heic {
            colours: ImageColours::Profile,
            dimensions,
            features: Features {
                bits_per_channel,
                ..Features::PLAIN
            },
            has_exif: false,
            has_xmp: false,
        };
        let sideways = Orientation::QUARTER_TURN;

        for (image, format, copies) in [
            (png(Orientation::UPRIGHT), ImageFormat::Webp, PIXELS * 4),
            (png(sideways), ImageFormat::Jxl, PIXELS * 4),
            (png(sideways), ImageFormat::Webp, 2 * PIXELS * 4),
            (heic(8), ImageFormat::Webp, PIXELS * 4),
            (heic(8), ImageFormat::Jxl, 4 * PIXELS * 4),
            (heic(10), ImageFormat::Jxl, 3 * PIXELS * 4 * 2),
        ] {
            let mut original = file("photo", Contents::Image(image), Extension::Missing);
            original.stamp.size = ORIGINAL;
            let conversion = Conversion {
                format,
                image,
                is_format_unchosen: false,
                original,
                result: PathBuf::new(),
            };
            assert_eq!(
                conversion.space_needed(),
                ORIGINAL + copies,
                "{conversion:?}"
            );
        }
    }

    #[test]
    fn originals_that_want_the_same_name_get_different_ones_in_order_of_name() {
        let image = |name| file(name, PNG, Extension::Common(Kind::Image));

        let plan = plan_folder(vec![
            image("IMG_1.png"),
            image("Party/IMG_1.png"),
            image("IMG_1.jpg"),
            image("IMG_1.PNG"),
            image("STRASSE.png"),
            image("straße.jpg"),
        ]);

        let results: Vec<_> = plan
            .conversions
            .iter()
            .map(|conversion| {
                (
                    conversion.original.path.to_str().unwrap(),
                    conversion.result.to_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            results,
            [
                ("/Holiday/IMG_1.PNG", "/Holiday (converted)/IMG_1.jxl"),
                ("/Holiday/IMG_1.jpg", "/Holiday (converted)/IMG_1.jpg.jxl"),
                ("/Holiday/IMG_1.png", "/Holiday (converted)/IMG_1.png.jxl"),
                (
                    "/Holiday/Party/IMG_1.png",
                    "/Holiday (converted)/Party/IMG_1.jxl"
                ),
                (
                    "/Holiday/STRASSE.png",
                    "/Holiday (converted)/STRASSE.png.jxl"
                ),
                ("/Holiday/straße.jpg", "/Holiday (converted)/straße.jpg.jxl"),
            ]
        );
        assert_eq!(plan.skipped, []);
    }

    #[test]
    fn an_original_is_skipped_if_both_its_names_are_taken_or_too_long() {
        let image = |name: &str| file(name, PNG, Extension::Common(Kind::Image));
        let long = "l".repeat(251);

        let plan = plan_folder(vec![
            image("IMG_1.JPG"),
            image("IMG_1.PNG"),
            image("IMG_1.Png"),
            image("IMG_1.png"),
            image(&format!("{long}.jpg")),
            image(&format!("{long}.png")),
        ]);

        assert_eq!(plan.conversions.len(), 4);
        let result = &plan.conversions[3].result;
        assert_eq!(
            result.file_name().unwrap(),
            OsStr::new(&format!("{long}.jxl"))
        );
        assert_eq!(
            plan.skipped,
            [
                ("/Holiday/IMG_1.png".into(), SkipReason::NoUsableName),
                (
                    format!("/Holiday/{long}.png").into(),
                    SkipReason::NoUsableName
                ),
            ]
        );
    }

    #[test]
    fn a_result_in_its_originals_place_takes_no_other_files_name() {
        let long = "l".repeat(251);
        let [long_jpg, long_png] = ["jpg", "png"].map(|extension| format!("{long}.{extension}"));
        let long_jxl = format!("{long}.jxl");
        let names = [
            "a.jpg",
            "b.jpg",
            "b.JXL",
            "c.jpg",
            "c.jpg.jxl",
            "c.jxl",
            "d.jxl",
            "d.mp4",
            &long_jpg,
            &long_png,
        ];
        let files = names
            .map(|name| file(name, PNG, Extension::Common(Kind::Image)))
            .to_vec();
        let destination = Destination::InPlace {
            folder: "/Holiday".into(),
            is_for_one_file: false,
        };
        let list = |_: &Path| {
            names
                .map(|name| EarlierFile {
                    modified: SystemTime::UNIX_EPOCH,
                    name: name.into(),
                })
                .to_vec()
        };

        let plan = plan_simply(files, CHOICES, &destination, &BTreeMap::new(), list);

        let results: Vec<_> = plan
            .conversions
            .iter()
            .map(|conversion| {
                let name = |path: &Path| path.file_name().unwrap().to_str().unwrap().to_owned();
                (name(&conversion.original.path), name(&conversion.result))
            })
            .collect();
        let expected = [
            ("a.jpg", "a.jxl"),
            ("b.JXL", "b.jxl"),
            ("b.jpg", "b.jpg.jxl"),
            ("c.jpg.jxl", "c.jpg.jxl"),
            ("c.jxl", "c.jxl"),
            ("d.jxl", "d.jxl"),
            ("d.mp4", "d.mp4.jxl"),
            (&long_jpg, &long_jxl),
        ]
        .map(|(original, result)| (original.to_owned(), result.to_owned()));
        assert_eq!(results, expected);
        let long_png = Path::new("/Holiday").join(&long_png);
        assert_eq!(
            plan.skipped,
            [
                ("/Holiday/c.jpg".into(), SkipReason::NoUsableName),
                (long_png, SkipReason::NoUsableName),
            ]
        );
    }

    #[test]
    fn only_files_of_a_chosen_kind_are_considered_in_a_folder() {
        let plan = plan_folder(vec![
            file("a.bak", PNG, Extension::Unfamiliar),
            file("b", PNG, Extension::Missing),
            file(
                "c.gif",
                Contents::Unsupported,
                Extension::Common(Kind::Image),
            ),
            file(
                "d.mp4",
                Contents::Unsupported,
                Extension::Common(Kind::Video),
            ),
            file("e.txt", Contents::Unsupported, Extension::Unfamiliar),
            file("f.jpg", IN_CLOUD, Extension::Common(Kind::Image)),
            file("g.mp4", IN_CLOUD, Extension::Common(Kind::Video)),
            file("h.txt", IN_CLOUD, Extension::Unfamiliar),
        ]);

        assert_eq!(
            plan.skipped,
            [
                ("/Holiday/a.bak".into(), SkipReason::UnfamiliarExtension),
                ("/Holiday/b".into(), SkipReason::MissingExtension),
                ("/Holiday/c.gif".into(), SkipReason::Unsupported),
                ("/Holiday/f.jpg".into(), SkipReason::OnlyInCloud),
            ]
        );
        assert_eq!(plan.conversions, []);
    }

    #[test]
    fn a_cloud_only_file_is_downloaded_only_if_that_was_chosen_and_it_could_be_converted() {
        let photo = || file("a.jpg", IN_CLOUD, Extension::Common(Kind::Image));
        let half = || file("half.jpg", IN_CLOUD, Extension::Common(Kind::Image));
        let others = || {
            [
                file("b", IN_CLOUD, Extension::Missing),
                file("c.txt", IN_CLOUD, Extension::Unfamiliar),
                file("d.mp4", IN_CLOUD, Extension::Common(Kind::Video)),
                file("scan.AVIF", IN_CLOUD, Extension::Common(Kind::Image)),
            ]
        };
        let left_alone = [(half().path, SkipReason::PossibleLivePhotoInCloud)].into();
        let destination = Destination::Separate {
            originals: "/Holiday".into(),
            results: "/Holiday (converted)".into(),
        };
        let plan_with = |cloud| {
            let choices = Choices { cloud, ..CHOICES };
            let files = others().into_iter().chain([photo(), half()]).collect();
            plan_simply(files, choices, &destination, &left_alone, |_| Vec::new())
        };
        let left_half = (half().path, SkipReason::PossibleLivePhotoInCloud);

        let downloading = plan_with(Some(Cloud::Download));
        assert_eq!(downloading.downloads, [photo()]);
        let unsupported = ("/Holiday/scan.AVIF".into(), SkipReason::Unsupported);
        assert_eq!(
            downloading.skipped,
            [left_half.clone(), unsupported.clone()]
        );

        let leaving = plan_with(Some(Cloud::Leave));
        assert_eq!(leaving.downloads, []);
        assert_eq!(
            leaving.skipped,
            [
                (photo().path, SkipReason::OnlyInCloud),
                left_half,
                unsupported
            ]
        );
    }

    #[test]
    fn a_cloud_only_file_that_an_earlier_run_converted_is_not_downloaded_again() {
        let in_cloud = |name| file(name, IN_CLOUD, Extension::Common(Kind::Image));
        let files = vec![
            file("a.jpg", PNG, Extension::Common(Kind::Image)),
            in_cloud("a.png"),
            in_cloud("b.png"),
            in_cloud("c.png"),
            in_cloud("d.heic"),
        ];
        let destination = Destination::Separate {
            originals: "/Holiday".into(),
            results: "/Holiday (converted)".into(),
        };
        let choices = Choices {
            cloud: Some(Cloud::Download),
            ..CHOICES
        };
        let list = |_: &Path| {
            [("a.jpg.jxl", 0), ("b.jxl", 0), ("d.jxl", 60)]
                .map(|(name, age)| EarlierFile {
                    modified: SystemTime::UNIX_EPOCH + Duration::from_secs(age),
                    name: name.into(),
                })
                .to_vec()
        };

        let plan = plan_simply(files, choices, &destination, &BTreeMap::new(), list);

        assert_eq!(plan.downloads, ["a.png", "c.png"].map(in_cloud));
        assert_eq!(
            plan.skipped,
            [
                ("a.jpg", SkipReason::AlreadyConverted),
                ("b.png", SkipReason::AlreadyConverted),
                ("d.heic", SkipReason::ResultDiffers),
            ]
            .map(|(name, reason)| (in_cloud(name).path, reason))
        );
    }

    #[test]
    fn an_earlier_result_stays_with_the_original_it_seems_to_be_from() {
        const ALREADY: SkipReason = SkipReason::AlreadyConverted;
        const DIFFERS: SkipReason = SkipReason::ResultDiffers;
        const UNCLEAR: SkipReason = SkipReason::ResultUnclear;
        let date = |age| SystemTime::UNIX_EPOCH + Duration::from_secs(age);
        let destination = Destination::Separate {
            originals: "/Holiday".into(),
            results: "/Holiday (converted)".into(),
        };
        let choices = Choices {
            cloud: Some(Cloud::Download),
            ..CHOICES
        };

        // Each has the ages of its files and results, and what's expected of the files in turn. None
        // stands for one that isn't skipped.
        for (originals, results, expected) in [
            // Either could have been edited, or be new.
            (
                [("a.heic", IN_CLOUD, 1), ("a.jpg", PNG, 9)],
                [("a.jxl", 2), ("other.jxl", 0)],
                [Some(UNCLEAR), Some(UNCLEAR)],
            ),
            // The photo was edited, and the cloud's is new.
            (
                [("a.heic", IN_CLOUD, 1), ("a.jpg", PNG, 9)],
                [("a.jpg.jxl", 2), ("other.jxl", 0)],
                [None, Some(DIFFERS)],
            ),
            // The second photo is new.
            (
                [("a.heic", PNG, 1), ("a.jpg", PNG, 2)],
                [("a.jxl", 2), ("other.jxl", 0)],
                [None, Some(ALREADY)],
            ),
            // The longer name of one is the shorter name of the other.
            (
                [("a.jpg", PNG, 1), ("a.jpg.png", PNG, 1)],
                [("a.jxl", 1), ("a.jpg.jxl", 1)],
                [Some(ALREADY), Some(UNCLEAR)],
            ),
            // Either could have been converted before the other came.
            (
                [("a.jpg", PNG, 1), ("a.png", PNG, 1)],
                [("a.jxl", 1), ("other.jxl", 0)],
                [Some(UNCLEAR), Some(UNCLEAR)],
            ),
            (
                [("a.heic", IN_CLOUD, 1), ("a.jpg", PNG, 1)],
                [("a.jxl", 1), ("a.jpg.jxl", 1)],
                [Some(UNCLEAR), Some(ALREADY)],
            ),
            // A file that this run can't convert may have been converted before.
            (
                [("a.jpg", PNG, 1), ("a.png", Contents::Damaged, 1)],
                [("a.jxl", 1), ("other.jxl", 0)],
                [Some(UNCLEAR), Some(SkipReason::Damaged)],
            ),
            (
                [("a.jpg", PNG, 1), ("a.png", Contents::Damaged, 2)],
                [("a.jxl", 2), ("other.jxl", 0)],
                [None, Some(SkipReason::Damaged)],
            ),
            // An edit animated the first, so it can't be converted again.
            (
                [("a.jpg", ANIMATED, 9), ("other.png", PNG, 2)],
                [("a.jxl", 1), ("other.jxl", 2)],
                [Some(DIFFERS), Some(ALREADY)],
            ),
            (
                [("a.jpg", ANIMATED, 9), ("a.png", PNG, 2)],
                [("a.jxl", 1), ("other.jxl", 2)],
                [Some(UNCLEAR), Some(UNCLEAR)],
            ),
            // A raw photo never has a result.
            (
                [("a.dng", DNG, 1), ("a.jpg", PNG, 1)],
                [("a.jxl", 1), ("other.jxl", 0)],
                [Some(SkipReason::UnsupportedImage), Some(ALREADY)],
            ),
            // Another file had the shorter name when the first was converted.
            (
                [("a.jpg", PNG, 1), ("a.jpg.png", PNG, 2)],
                [("a.jxl", 3), ("a.jpg.jxl", 1)],
                [Some(ALREADY), None],
            ),
            // The second has its own result, so the first photo's was edited.
            (
                [("a.png", PNG, 1), ("a.png.png", PNG, 2)],
                [("a.png.jxl", 3), ("a.png.png.jxl", 2)],
                [Some(DIFFERS), Some(ALREADY)],
            ),
            // The same letter, stored as one character and as two.
            (
                [("caf\u{e9}.png", PNG, 1), ("other.png", PNG, 2)],
                [("cafe\u{301}.jxl", 1), ("other.jxl", 2)],
                [Some(ALREADY), Some(ALREADY)],
            ),
        ] {
            let files = originals.map(|(name, contents, age)| dated(name, contents, date(age)));
            let list = |_: &Path| {
                let results = results.iter().map(|&(name, age)| EarlierFile {
                    modified: date(age),
                    name: name.into(),
                });
                results.collect()
            };
            let paths = files.clone().map(|file| file.path);
            let left_alone = BTreeMap::new();
            let plan = plan_simply(files.to_vec(), choices, &destination, &left_alone, list);
            let skipped: HashMap<_, _> = plan.skipped.into_iter().collect();
            let reasons = paths.map(|path| skipped.get(&path).copied());
            assert_eq!(reasons, expected, "{originals:?}");
        }
    }

    #[test]
    fn a_cloud_only_file_reserves_only_names_that_its_result_could_have() {
        let destination = Destination::InPlace {
            folder: "/Holiday".into(),
            is_for_one_file: false,
        };
        let choices = Choices {
            cloud: Some(Cloud::Download),
            images: Some(ImageFormat::Webp),
            ..CHOICES
        };
        for contents in [IN_CLOUD, PNG] {
            let image = |name, contents| file(name, contents, Extension::Common(Kind::Image));
            let list = |_: &Path| {
                ["a.jpg", "a.jxl", "a.png"]
                    .map(|name| EarlierFile {
                        modified: SystemTime::UNIX_EPOCH,
                        name: name.into(),
                    })
                    .to_vec()
            };

            let plan = plan_simply(
                vec![image("a.jpg", contents), image("a.png", PNG)],
                choices,
                &destination,
                &BTreeMap::new(),
                list,
            );

            let result = &plan.conversions.last().unwrap().result;
            assert_eq!(result, Path::new("/Holiday/a.png.webp"), "{contents:?}");
        }
    }

    #[test]
    fn a_result_has_the_same_name_whenever_a_cloud_only_file_is_downloaded() {
        let image = |name, contents| file(name, contents, Extension::Common(Kind::Image));
        let clip = file("same.mov", IN_CLOUD, Extension::Common(Kind::Video));
        let png = image("same.png", PNG);
        let files = [image("same.jpg", IN_CLOUD), clip, png.clone()];
        let namesakes = namesakes_among(&files);
        let plan_run = |files: &[ScannedFile], cloud, taken, results: &[PathBuf]| {
            let destination = Destination::Separate {
                originals: "/Holiday".into(),
                results: "/Holiday (converted)".into(),
            };
            let choices = Choices {
                cloud: Some(cloud),
                videos: Some(VideoFormat::H265),
                ..CHOICES
            };
            let list = |_: &Path| {
                let results = results.iter().map(|result| EarlierFile {
                    modified: SystemTime::UNIX_EPOCH,
                    name: result.file_name().unwrap().to_owned(),
                });
                results.collect()
            };
            let around = Around {
                left_alone: &BTreeMap::new(),
                namesakes: &namesakes,
                taken,
            };
            let files = files.to_vec();
            plan(
                files,
                choices,
                &destination,
                around,
                list,
                all_images,
                |_, _| None,
            )
        };
        let results = |plan: &Plan| -> Vec<_> {
            let conversions = plan.conversions.iter();
            conversions.map(|image| image.result.clone()).collect()
        };
        let result = |name| Path::new("/Holiday (converted)").join(name);
        let not_run = || Taken::default();

        let leaving = plan_run(&files, Cloud::Leave, not_run(), &[]);
        assert_eq!(results(&leaving), [result("same.png.jxl")]);
        let downloading = plan_run(&files, Cloud::Download, not_run(), &[]);
        assert_eq!(results(&downloading), [result("same.png.jxl")]);

        // Neither has a result yet, and the clip turns out to be a picture.
        let later = plan_run(&files, Cloud::Download, not_run(), &results(&leaving));
        assert_eq!(later.downloads, files[..2]);
        assert_eq!(
            later.skipped,
            [(png.path.clone(), SkipReason::AlreadyConverted)]
        );
        let misnamed = file("same.mov", PNG, Extension::Common(Kind::Video));
        let misnamed = plan_run(&[misnamed], Cloud::Leave, later.taken, &[]);
        assert_eq!(results(&misnamed), [result("same.mov.jxl")]);
        let jpg = image("same.jpg", PNG);
        let jpg = plan_run(&[jpg], Cloud::Leave, misnamed.taken, &[]);
        assert_eq!(results(&jpg), [result("same.jpg.jxl")]);

        // It no longer needs its name.
        let files = [image("same.jpg", Contents::Damaged), png];
        let last = plan_run(&files, Cloud::Download, not_run(), &results(&leaving));
        assert_eq!(last.conversions, []);
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek};
use std::ops::RangeInclusive;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use thiserror::Error;

use crate::exec::Watched;
use crate::known_folder::{Identity, KnownFolder, goes_through_link};

mod bmp;
mod closed;
mod container;
mod exif;
mod extra;
mod format;
mod gif;
mod heic;
pub(crate) mod hevc;
mod icc;
mod iptc;
mod joined;
mod jpeg;
mod jxl;
pub(crate) mod matroska;
mod mov;
pub(crate) mod mp4;
mod mpf;
mod png;
#[cfg_attr(target_os = "linux", path = "scan/linux.rs")]
#[cfg_attr(target_os = "macos", path = "scan/macos.rs")]
mod system;
mod tiff;
mod unsupported;
mod video;
mod walk;
mod webp;
mod xmp;

pub use bmp::{Bmp, Channels, Rows, read as read_bmp};
use closed::ClosedFolders;
pub use exif::{is_exif, reset_orientation};
pub use format::Format;
pub(crate) use system::keeps_identities;
pub use video::{
    AudioTrack, ColourLabels, Colours, CoverArt, Description, DolbyVision, EditTimes, FrameKind,
    FrameTimes, Frames, Hidden, Language, MASTERING_DISPLAY, Rotation, STILL_HDR_DATA, Span,
    Storage, SubtitleTrack, Text, Timeline, UPRIGHT, Video, VideoTrack,
};
pub use walk::{READS_AT_ONCE, RESULTS_SUFFIX, ScannedFolder, UnreadableFile, UnreadableFolder};
pub use xmp::{reset_orientation as reset_xmp_orientation, without_padding as xmp_without_padding};

/// Those of sound in a container that can also hold video.
const AUDIO_EXTENSIONS: [&str; 6] = ["m4a", "m4b", "m4r", "mka", "weba", "wma"];
const IMAGE_EXTENSIONS: [&str; 16] = [
    "apng", "avif", "bmp", "gif", "heic", "heif", "hif", "jfif", "jpe", "jpeg", "jpg", "jxl",
    "png", "tif", "tiff", "webp",
];
/// Those among the images that converto can't convert.
const UNSUPPORTED_EXTENSIONS: [&str; 1] = ["avif"];
const VIDEO_EXTENSIONS: [&str; 18] = [
    "3g2", "3gp", "asf", "avi", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpe", "mpeg", "mpg",
    "mts", "ts", "vob", "webm", "wmv",
];

#[derive(Debug, Error)]
pub enum ScanError {
    #[error("{} can't be the target, because the files in {} belong to an app, a disc, or a camcorder", target.display(), closed.display())]
    Closed { closed: PathBuf, target: PathBuf },
    #[error("results can't go in {}, because the files in {} belong to an app, a disc, or a camcorder", results.display(), closed.display())]
    ClosedResults { closed: PathBuf, results: PathBuf },
    #[error("{} holds the results of an earlier run, and its originals are still there", .0.display())]
    HoldsResults(PathBuf),
    #[error("{} can't be the target, because emptying the Trash in {} would delete its results too. Move what you want to convert out of there first", target.display(), trash.display())]
    InTrash { target: PathBuf, trash: PathBuf },
    #[error("{} doesn't exist", .0.display())]
    Missing(PathBuf),
    #[error("{} isn't a folder or an ordinary file", .0.display())]
    NotAFileOrFolder(PathBuf),
    #[error("{} couldn't be read: {source}", path.display())]
    Unreadable { path: PathBuf, source: io::Error },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Subfolders {
    Included,
    LeftOut,
}

#[derive(Debug)]
pub enum Scanned {
    File(ScannedFile),
    Folder(ScannedFolder),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScannedFile {
    pub contents: Contents,
    pub extension: Extension,
    pub identity: Identity,
    pub path: PathBuf,
    pub stamp: Stamp,
}

impl ScannedFile {
    #[must_use]
    pub fn is_only_in_cloud(&self) -> bool {
        self.contents == Contents::Unread(Unread::OnlyInCloud)
    }

    #[must_use]
    pub fn has_extension(&self, extension: &str) -> bool {
        let found = self.path.extension();
        found.is_some_and(|found| found.eq_ignore_ascii_case(extension))
    }

    /// What it really is, if its extension is a common one for something else.
    #[must_use]
    pub fn misnamed_format(&self) -> Option<Format> {
        let format = self.contents.format()?;
        let mut right = format.extensions().iter();
        let is_misnamed = matches!(self.extension, Extension::Common(_))
            && !right.any(|extension| self.has_extension(extension));
        is_misnamed.then_some(format)
    }

    /// Whether it's in a format, going by its extension alone.
    #[must_use]
    pub fn seems(&self, format: Format) -> bool {
        format
            .extensions()
            .iter()
            .any(|extension| self.has_extension(extension))
    }

    /// The group that it would be in if it's an image, going by its extension alone.
    #[must_use]
    pub fn likely_group(&self) -> ImageGroup {
        if self.seems(Format::Bmp) || self.seems(Format::Tiff) {
            ImageGroup::TiffsAndBmps
        } else {
            ImageGroup::Others
        }
    }

    /// Whether its extension is enough to tell that converto can't convert it.
    #[must_use]
    pub fn has_unsupported_extension(&self) -> bool {
        has_unsupported_extension(&self.path)
    }

    /// Whether an earlier run could have converted it as this kind, even if none would now.
    #[must_use]
    pub fn could_have_result(&self, kind: Kind) -> bool {
        let could_be = match self.contents {
            Contents::Unread(_) => return could_have_result_by_name(&self.path, kind),
            Contents::Image(
                Image::JpegXl {
                    compression: Compression::Lossy,
                    ..
                }
                | Image::WebP {
                    compression: Compression::Lossy,
                    ..
                },
            )
            | Contents::AnimatedHeic
            | Contents::Unsupported
            | Contents::UnsupportedHeic
            | Contents::UnsupportedImage(_) => false,
            Contents::Damaged
            | Contents::Image(_)
            | Contents::UnsuitableBmp(_)
            | Contents::UnsuitableTiff { .. } => kind == Kind::Image,
            Contents::Video(_) => kind == Kind::Video,
        };
        could_be && self.extension != Extension::Unfamiliar
    }

    /// Whether it's still the file that was scanned, which takes no look inside it.
    pub fn is_unchanged(&self) -> io::Result<bool> {
        self.is_still(&fs::symlink_metadata(&self.path)?)
    }

    /// Whether what its path leads to by now is still the file that was scanned. Goes by its size and
    /// date alone on a disk that can give a file another identity by itself.
    pub fn is_still(&self, found: &Metadata) -> io::Result<bool> {
        Ok(found.is_file()
            && Stamp::of(found)? == self.stamp
            && !goes_through_link(&self.path)
            && (Identity::from(found) == self.identity || !keeps_identities(&self.path)?))
    }

    /// Reads a file that no scan has looked at, unless it's something else, such as a link.
    pub fn read_again(path: PathBuf) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file() {
            return Err(io::Error::other("it's no longer an ordinary file"));
        }
        read_file(path, &metadata)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Contents {
    AnimatedHeic,
    Damaged,
    Image(Image),
    Unread(Unread),
    UnsuitableBmp(BmpProblem),
    UnsuitableTiff {
        format: Format,
        problem: TiffProblem,
    },
    Unsupported,
    /// One that the tools would change, or leave part of out.
    UnsupportedHeic,
    /// A raw photo that isn't stored as TIFF, or an AVIF.
    UnsupportedImage(Format),
    Video(Container),
}

impl Contents {
    #[must_use]
    pub const fn is_picture(&self) -> bool {
        matches!(
            self,
            Self::AnimatedHeic
                | Self::Image(_)
                | Self::UnsuitableBmp(_)
                | Self::UnsuitableTiff { .. }
                | Self::UnsupportedHeic
                | Self::UnsupportedImage(_)
        )
    }

    const fn format(&self) -> Option<Format> {
        Some(match self {
            Self::AnimatedHeic | Self::UnsupportedHeic => Format::Heif,
            Self::Damaged | Self::Unread(_) | Self::Unsupported => return None,
            Self::Image(image) => match image {
                Image::Bmp { .. } => Format::Bmp,
                Image::Gif { .. } => Format::Gif,
                Image::Heic { .. } => Format::Heic,
                Image::Jpeg { .. } => Format::Jpeg,
                Image::JpegXl { .. } => Format::JpegXl,
                Image::Png { .. } => Format::Png,
                Image::Tiff { .. } => Format::Tiff,
                Image::WebP { .. } => Format::WebP,
            },
            Self::UnsuitableBmp(_) => Format::Bmp,
            Self::UnsuitableTiff { format, .. } | Self::UnsupportedImage(format) => *format,
            Self::Video(container) => match container {
                Container::Asf => Format::Asf,
                Container::Avi => Format::Avi,
                Container::Flv => Format::Flv,
                Container::Matroska => Format::Matroska,
                Container::Mp4 => Format::Mp4,
                Container::MpegPs => Format::MpegPs,
                Container::MpegTs => Format::MpegTs,
                Container::WebM => Format::WebM,
            },
        })
    }
}

/// Why converto can't be sure of keeping all of a BMP.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BmpProblem {
    /// Colours described by numbers of its own, or by a profile.
    ColourDetails,
    Compression,
    CutShort,
    /// A fourth channel that may be opacity or mean nothing.
    Opacity,
    SixteenBits,
    TooLarge,
    Unusual,
}

/// Why converto can't be sure of keeping all of a TIFF.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TiffProblem {
    /// IPTC that says something its XMP doesn't, in a field that both have.
    CaptionsDiffer,
    /// Channels that aren't known to be ordinary opacity.
    Channels,
    /// Colours described by numbers of its own, or by a profile for others.
    ColourDetails,
    /// Neither greyscale nor RGB.
    Colours,
    Compression,
    CutShort,
    /// Details that a result has no place for, or that make sense only where they are.
    Details,
    Extra(Extra),
    Layers,
    /// Floating point, or anything else but whole numbers of 8 or 16 bits.
    Levels,
    RawPhoto,
    SeveralPictures,
    Tiles,
    TooLarge,
    Unusual,
}

/// Why a file was left unopened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unread {
    /// Opening it would download it.
    OnlyInCloud,
    SeveralHardLinks,
}

impl Unread {
    pub fn check(path: &Path) -> io::Result<Option<Self>> {
        Ok(Self::of(&fs::metadata(path)?))
    }

    fn of(metadata: &Metadata) -> Option<Self> {
        if is_only_in_cloud(metadata) {
            Some(Self::OnlyInCloud)
        } else if metadata.nlink() > 1 {
            Some(Self::SeveralHardLinks)
        } else {
            None
        }
    }
}

/// Whether reading a file would download it. No test can make a file like that, so unit tests give
/// an ordinary one the sticky bit instead.
#[must_use]
pub fn is_only_in_cloud(metadata: &Metadata) -> bool {
    const STICKY: u32 = 0o1000;

    system::is_only_in_cloud(metadata) || cfg!(test) && metadata.mode() & STICKY != 0
}

/// A video container, known from the start of its file. The tracks in it aren't known yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Container {
    /// WMV.
    Asf,
    Avi,
    Flv,
    Matroska,
    /// MOV and 3GP too, which have the same structure.
    Mp4,
    MpegPs,
    MpegTs,
    WebM,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Image {
    Bmp {
        dimensions: Dimensions,
        has_opacity: bool,
    },
    Gif {
        dimensions: Dimensions,
        features: Features,
        motion: Motion,
    },
    Heic {
        colours: ImageColours,
        dimensions: Dimensions,
        features: Features,
        has_exif: bool,
        has_xmp: bool,
    },
    Jpeg {
        colours: JpegColours,
        dimensions: Dimensions,
        features: Features,
        ink: Ink,
        orientation: Orientation,
    },
    JpegXl {
        compression: Compression,
        dimensions: Dimensions,
        features: Features,
        has_premultiplied_opacity: bool,
        /// Whether converto marked it as the lossless result of a TIFF or BMP.
        is_marked: bool,
        motion: Motion,
        /// Whether macOS would draw it wrongly in another JPEG XL, unless it's stored as RGB.
        needs_rgb: bool,
        orientation: Orientation,
    },
    Png {
        dimensions: Dimensions,
        features: Features,
        /// Whether it has numbers for its colours that say nothing more than the rest of it, or that
        /// macOS ignores for their place or length.
        has_needless_numbers: bool,
        /// Whether it has a profile that macOS ignores because the rest of it says sRGB.
        has_unused_profile: bool,
        jxl_reading: JxlReading,
        motion: Motion,
        orientation: Orientation,
    },
    Tiff {
        dimensions: Dimensions,
        features: Features,
        is_grey: bool,
        orientation: Orientation,
    },
    WebP {
        compression: Compression,
        dimensions: Dimensions,
        features: Features,
        motion: Motion,
        orientation: Orientation,
    },
}

impl Image {
    #[must_use]
    pub const fn group(&self) -> ImageGroup {
        match self {
            Self::Bmp { .. }
            | Self::JpegXl {
                is_marked: true, ..
            }
            | Self::Tiff { .. } => ImageGroup::TiffsAndBmps,
            Self::Gif { .. }
            | Self::Heic { .. }
            | Self::Jpeg { .. }
            | Self::JpegXl { .. }
            | Self::Png { .. }
            | Self::WebP { .. } => ImageGroup::Others,
        }
    }

    #[must_use]
    pub const fn is_marked(&self) -> bool {
        matches!(
            self,
            Self::JpegXl {
                is_marked: true,
                ..
            }
        )
    }

    /// The size as displayed, after any rotation.
    #[must_use]
    pub const fn dimensions(&self) -> Dimensions {
        match self {
            Self::Bmp { dimensions, .. }
            | Self::Gif { dimensions, .. }
            | Self::Heic { dimensions, .. }
            | Self::Jpeg { dimensions, .. }
            | Self::JpegXl { dimensions, .. }
            | Self::Png { dimensions, .. }
            | Self::Tiff { dimensions, .. }
            | Self::WebP { dimensions, .. } => *dimensions,
        }
    }

    /// How its stored pixels have to turn. Those of a BMP, GIF, or HEIC count as upright.
    #[must_use]
    pub const fn orientation(&self) -> Orientation {
        match self {
            Self::Bmp { .. } | Self::Gif { .. } | Self::Heic { .. } => Orientation::UPRIGHT,
            Self::Jpeg { orientation, .. }
            | Self::JpegXl { orientation, .. }
            | Self::Png { orientation, .. }
            | Self::Tiff { orientation, .. }
            | Self::WebP { orientation, .. } => *orientation,
        }
    }

    /// The size of a file with every pixel uncompressed, which no decoded copy exceeds by much.
    #[must_use]
    pub fn largest_decoded_size(&self) -> u64 {
        const CHANNELS: u64 = 4;
        let Dimensions { height, width } = self.dimensions();
        let bytes_per_channel = u64::from(self.features().bits_per_channel.div_ceil(8));
        u64::from(height)
            .saturating_mul(width.into())
            .saturating_mul(CHANNELS * bytes_per_channel)
    }

    #[must_use]
    pub const fn features(&self) -> Features {
        match self {
            Self::Bmp { .. } => Features::PLAIN,
            Self::Gif { features, .. }
            | Self::Heic { features, .. }
            | Self::Jpeg { features, .. }
            | Self::JpegXl { features, .. }
            | Self::Png { features, .. }
            | Self::Tiff { features, .. }
            | Self::WebP { features, .. } => *features,
        }
    }

    /// Whether macOS would draw it wrongly in a JPEG XL, unless it's stored as RGB.
    #[must_use]
    pub const fn needs_rgb_in_jxl(&self) -> bool {
        match self {
            Self::Jpeg {
                dimensions,
                features,
                ink: Ink::Grey,
                ..
            }
            | Self::Tiff {
                dimensions,
                features,
                is_grey: true,
                ..
            } => grey_gets_black_edge(*dimensions, features.bits_per_channel),
            Self::JpegXl { needs_rgb, .. } => *needs_rgb,
            Self::Png { jxl_reading, .. } => matches!(jxl_reading, JxlReading::NeedsRgb(_)),
            _ => false,
        }
    }

    #[must_use]
    pub const fn is_animated_gif(&self) -> bool {
        matches!(
            self,
            Self::Gif {
                motion: Motion::Animated,
                ..
            }
        )
    }
}

/// How macOS takes the colours of a JPEG from its EXIF data and XMP, which it doesn't do for any other
/// format. A profile that macOS follows comes first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JpegColours {
    AdobeRgb,
    /// The EXIF data and XMP change nothing.
    AsUsual,
    /// Any others, those that the XMP has a part in, any beside a profile that macOS ignores, and those
    /// of a profile that isn't for RGB, which macOS ignores but `cjxl` follows.
    Other,
}

/// How a file describes the colours that its pixels stand for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageColours {
    /// By the numbers that H.273 gives to primary colours and brightness curves.
    Numbered {
        curve: u16,
        primaries: u16,
    },
    Profile,
    /// As sRGB.
    Standard,
    /// Not at all, though the compressed pixels may say more.
    Undescribed,
}

impl ImageColours {
    const fn numbered(primaries: u16, curve: u16) -> Self {
        const BT_709: u16 = 1;
        const SRGB: u16 = 13;
        const UNSPECIFIED: u16 = 2;
        match (primaries, curve) {
            (BT_709, SRGB) => Self::Standard,
            (UNSPECIFIED, _) | (_, UNSPECIFIED) => Self::Undescribed,
            _ => Self::Numbered { curve, primaries },
        }
    }
}

/// How macOS would read a picture's pixels from a JPEG XL.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JxlReading {
    /// Only a result shows how `cjxl` describes a profile, and only the profile how macOS reads a
    /// result that keeps it.
    DependsOnProfile,
    Misread {
        coordinates: Coordinates,
        curve: MisreadCurve,
    },
    /// Its original has numbers for its colours that macOS ignores, though not in a JPEG XL.
    MisreadOriginal,
    /// Its coordinates would be ignored, replaced, or refused, whatever its curve.
    MisreadWithCoordinates,
    /// It shows nothing of grey with transparency, and can give other grey a black edge, whatever
    /// describes the colours.
    NeedsRgb(ImageColours),
    /// Its gamma stands for sRGB, or macOS ignores its coordinates because it has no gamma. A JPEG XL
    /// needs sRGB's name instead of either.
    OfSrgb,
    ReadProperly,
}

impl JxlReading {
    /// Goes by where macOS draws it more than one step out of 255 away. Grey has no coordinates.
    #[must_use]
    pub fn of(curve: JxlCurve, coordinates: Option<Coordinates>) -> Self {
        const READ_AS_1_8: RangeInclusive<u32> = 55_472..=55_712;

        let mut name_of_primaries = None;
        if let Some(coordinates) = coordinates {
            let Coordinates { primaries, white } = coordinates;
            name_of_primaries = points_with_name(NAMED_PRIMARIES, &primaries);
            let as_named = Coordinates {
                primaries: name_of_primaries.unwrap_or(primaries),
                white: points_with_name(NAMED_WHITES, &white).unwrap_or(white),
            };
            // macOS goes by the name of the primary colours alone.
            let ignores_white = name_of_primaries.is_some() && as_named.white != D65;
            if ignores_white || !coordinates.look_the_same_as(&as_named) {
                return Self::MisreadWithCoordinates;
            }
        }
        let curve = match curve {
            JxlCurve::Bt709 if coordinates.is_some() => MisreadCurve::Bt709,
            JxlCurve::Gamma(gamma) => MisreadCurve::Gamma(gamma),
            _ => return Self::ReadProperly,
        };
        if let MisreadCurve::Gamma(gamma) = curve
            && (READ_AS_1_8.contains(&gamma)
                // Without a name, only the darkest tones of a steep curve change.
                || (gamma > *READ_AS_1_8.end() && name_of_primaries.is_none()))
        {
            return Self::ReadProperly;
        }
        Self::Misread {
            // Grey stays grey, whatever its coordinates.
            coordinates: coordinates.unwrap_or(Coordinates::SRGB),
            curve,
        }
    }
}

/// A brightness curve that has to be converted to sRGB's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MisreadCurve {
    /// As the standard has it.
    Bt709,
    /// In hundred-thousandths.
    Gamma(u32),
}

impl MisreadCurve {
    /// What macOS makes of BT.709's curve if it knows it by name: a gamma of 2.4.
    pub const BT_709_AS_DRAWN: Self = Self::Gamma(41_667);
}

/// How macOS draws a picture whose profile `cjxl` describes with a curve that's misread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileReading {
    AsWritten,
    /// With [`MisreadCurve::BT_709_AS_DRAWN`].
    ByName,
    /// With dark levels lighter than the profile says.
    Lightened,
    Unknown,
}

/// How a JPEG XL describes its colours.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JxlColours {
    Described {
        /// Nothing for grey.
        coordinates: Option<Coordinates>,
        curve: JxlCurve,
    },
    Profile,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JxlCurve {
    Bt709,
    /// In hundred-thousandths.
    Gamma(u32),
    Other,
    Srgb,
}

impl JxlColours {
    pub const SRGB: Self = Self::Described {
        coordinates: Some(Coordinates::SRGB),
        curve: JxlCurve::Srgb,
    };

    /// Whether macOS draws them as it draws an original whose profile it reads in this way.
    #[must_use]
    pub fn are_drawn_as(&self, reading: ProfileReading) -> bool {
        let Self::Described { coordinates, curve } = self else {
            return false;
        };
        let has_named_primaries = coordinates.is_some_and(|Coordinates { primaries, .. }| {
            points_with_name(NAMED_PRIMARIES, &primaries).is_some()
        });
        let drawn_as = match curve {
            _ if has_named_primaries => return false,
            JxlCurve::Bt709 if coordinates.is_some() => ProfileReading::ByName,
            JxlCurve::Gamma(gamma) if *gamma != DIGITAL_CINEMA_GAMMA => ProfileReading::Lightened,
            _ => return false,
        };
        drawn_as == reading
    }

    /// Whether they're what `cjxl` makes of the Adobe RGB (1998) profile.
    #[must_use]
    pub fn are_adobe_rgb(&self) -> bool {
        /// The profile gives 563/256 instead of 2.2.
        const GAMMA: u32 = 45_471;
        matches!(
            self,
            Self::Described { coordinates: Some(coordinates), curve: JxlCurve::Gamma(GAMMA) }
                if coordinates.look_the_same_as(&Coordinates::ADOBE_RGB)
        )
    }
}

/// Where white, and red, green, and blue are, in hundred-thousandths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Coordinates {
    pub primaries: [u32; 6],
    pub white: [u32; 2],
}

impl Coordinates {
    pub const ADOBE_RGB: Self = Self {
        primaries: [64_000, 33_000, 21_000, 71_000, 15_000, 6_000],
        white: D65,
    };
    pub const BT_2020: Self = Self {
        primaries: [70_800, 29_200, 17_000, 79_700, 13_100, 4_600],
        white: D65,
    };
    /// How far off they can be before any colour looks different.
    const ROUNDING: u32 = 2;
    pub const SRGB: Self = Self {
        primaries: [64_000, 33_000, 30_000, 60_000, 15_000, 6_000],
        white: D65,
    };

    /// Whether they're within the colours that exist, and apart from each other.
    fn are_possible(&self) -> bool {
        const WHOLE: u64 = 100_000;
        let (points, _) = self.primaries.as_chunks::<2>();
        let are_in_range = points
            .iter()
            .chain([&self.white])
            .all(|&[x, y]| u64::from(x) + u64::from(y) <= WHOLE);
        if !are_in_range || self.white[1] == 0 {
            return false;
        }
        let [red_x, red_y, green_x, green_y, blue_x, blue_y] = self.primaries.map(i64::from);
        (green_x - red_x) * (blue_y - red_y) != (blue_x - red_x) * (green_y - red_y)
    }

    #[must_use]
    pub fn look_the_same_as(&self, other: &Self) -> bool {
        are_near(&self.primaries, &other.primaries, Self::ROUNDING)
            && are_near(&self.white, &other.white, Self::ROUNDING)
    }
}

const D65: [u32; 2] = [31_270, 32_900];
/// In hundred-thousandths, for the curve that `cjxl` names after it.
const DIGITAL_CINEMA_GAMMA: u32 = 38_462;
/// The points that `cjxl` has names for, with the number that a JPEG XL gives each.
const NAMED_PRIMARIES: [(u32, [u32; 6]); 3] = [
    (1, Coordinates::SRGB.primaries),
    (9, Coordinates::BT_2020.primaries),
    (11, [68_000, 32_000, 26_500, 69_000, 15_000, 6_000]),
];
const NAMED_WHITES: [(u32, [u32; 2]); 3] =
    [(1, D65), (10, [33_333, 33_333]), (11, [31_400, 35_100])];

/// Gives the points that `cjxl` would name, and so use, in place of these.
fn points_with_name<const N: usize>(
    named: [(u32, [u32; N]); 3],
    points: &[u32; N],
) -> Option<[u32; N]> {
    const FARTHEST: u32 = 100;
    let mut named = named.into_iter().map(|(_, named)| named);
    named.find(|named| are_near(points, named, FARTHEST))
}

fn are_near(points: &[u32], others: &[u32], tolerance: u32) -> bool {
    let mut pairs = points.iter().zip(others);
    pairs.all(|(point, other)| point.abs_diff(*other) <= tolerance)
}

/// Whether macOS can draw the last column or row of a grey JPEG XL as black. Safari does that at any size,
/// but other apps draw most of those with over 40,000 pixels properly.
const fn grey_gets_black_edge(dimensions: Dimensions, bits_per_channel: u32) -> bool {
    bits_per_channel <= 8 && dimensions.has_odd_side()
}

/// What a photo can hold that a conversion might lose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Features {
    pub bits_per_channel: u32,
    pub extra: Option<Extra>,
    /// Whether macOS may not open a JPEG XL with its colour profile. macOS ignores a profile like that in
    /// most originals, though `cjxl` can turn it into colours that macOS follows.
    pub has_risky_profile: bool,
    /// Whether its colours would change in a WebP, which holds only sRGB, or RGB with a profile.
    pub loses_colours_as_webp: bool,
    pub range: Range,
}

impl Features {
    pub const PLAIN: Self = Self {
        bits_per_channel: 8,
        extra: None,
        has_risky_profile: false,
        loses_colours_as_webp: false,
        range: Range::Standard,
    };
}

/// Something stored in a photo as well as its main picture and thumbnails, with the one that matters
/// more last.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Extra {
    /// EXIF data or XMP in a JPEG that isn't in the first segment of its kind.
    ExtendedMetadata,
    /// IPTC text that isn't known to be ASCII or UTF-8, and isn't in the XMP.
    IptcEncoding,
    /// IPTC that can't be read, or can't be added to the XMP.
    IptcUnreadable,
    DamagedProfile,
    LostMetadata,
    Picture,
    /// Metadata that only some apps would turn the picture by.
    UnclearRotation,
    Video,
}

/// The range of brightness that a picture's colours cover, with the wider one last.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Range {
    Standard,
    High,
}

impl Range {
    /// Goes by the numbers that H.273 gives to brightness curves, which every format shares.
    const fn of_curve(number: u32) -> Self {
        const HLG: u32 = 18;
        const PQ: u32 = 16;
        match number {
            HLG | PQ => Self::High,
            _ => Self::Standard,
        }
    }

    fn of_profile(profile: &[u8]) -> Self {
        icc::curve_number(profile).map_or(Self::Standard, Self::of_curve)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Compression {
    Lossy,
    /// The header doesn't say that anything was lost, but can't rule it out.
    PossiblyLossless,
    /// A whole JPEG file, which can be restored.
    RepackedJpeg,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ink {
    Cmyk,
    Colour,
    Grey,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Motion {
    Animated,
    Still,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Animation {
    /// How long each frame shows, in milliseconds.
    pub frames: Vec<u32>,
    /// How many times it plays, or 0 if it never stops.
    pub plays: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnimatedWebp {
    pub animation: Animation,
    pub dimensions: Dimensions,
    /// Smaller than the whole for a frame that changes only part of the one before.
    pub frame_sizes: Vec<Dimensions>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Kind {
    Image,
    Video,
}

/// Images that share a choice of format, in the order it's asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageGroup {
    Others,
    /// Often the only full copy of a scan, but large. Includes marked results.
    TiffsAndBmps,
}

impl ImageGroup {
    pub const ALL: [Self; 2] = [Self::Others, Self::TiffsAndBmps];
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Extension {
    Common(Kind),
    Missing,
    Unfamiliar,
}

impl Extension {
    #[must_use]
    pub fn of(path: &Path) -> Self {
        let Some(extension) = path.extension() else {
            return Self::Missing;
        };
        if is_among(extension, &IMAGE_EXTENSIONS) {
            Self::Common(Kind::Image)
        } else if is_among(extension, &VIDEO_EXTENSIONS) {
            Self::Common(Kind::Video)
        } else {
            Self::Unfamiliar
        }
    }
}

fn has_unsupported_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| is_among(extension, &UNSUPPORTED_EXTENSIONS))
}

fn has_audio_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| is_among(extension, &AUDIO_EXTENSIONS))
}

fn is_among(extension: &OsStr, extensions: &[&str]) -> bool {
    extensions
        .iter()
        .any(|common| extension.eq_ignore_ascii_case(OsStr::new(common)))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Dimensions {
    pub height: u32,
    pub width: u32,
}

impl Dimensions {
    #[must_use]
    pub const fn pixels(self) -> u64 {
        self.height as u64 * self.width as u64
    }

    const fn has_odd_side(self) -> bool {
        self.height % 2 == 1 || self.width % 2 == 1
    }

    /// Whether `ffmpeg` decodes a picture of this size.
    fn fit_in_ffmpeg(self) -> bool {
        const BESIDE: u64 = 128;
        const FIRST_REFUSED: u64 = 1 << 28;
        let [height, width] = [self.height, self.width].map(|side| u64::from(side) + BESIDE);
        let product = height.checked_mul(width);
        product.is_some_and(|product| product < FIRST_REFUSED)
    }

    /// The size once stored pixels are turned upright.
    #[must_use]
    pub const fn displayed(self, orientation: Orientation) -> Self {
        if orientation.swaps_sides() {
            return Self {
                height: self.width,
                width: self.height,
            };
        }
        self
    }
}

/// How stored pixels have to turn to be upright, numbered as in EXIF's rotation tag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Orientation(u8);

impl Orientation {
    pub(crate) const QUARTER_TURN: Self = Self(6);
    pub const UPRIGHT: Self = Self(1);

    fn from_tag(tag: u32) -> Option<Self> {
        let number = u8::try_from(tag).ok()?;
        matches!(number, 1..=8).then_some(Self(number))
    }

    const fn swaps_sides(self) -> bool {
        matches!(self.0, 5..=8)
    }

    /// Finds the stored pixel, as its column and row, that belongs at a place in the upright
    /// picture.
    #[must_use]
    pub const fn stored_pixel(self, column: u32, row: u32, stored: Dimensions) -> (u32, u32) {
        let (mut column, mut row) = if self.swaps_sides() {
            (row, column)
        } else {
            (column, row)
        };
        if matches!(self.0, 2 | 3 | 7 | 8) {
            column = stored.width - 1 - column;
        }
        if matches!(self.0, 3 | 4 | 6 | 7) {
            row = stored.height - 1 - row;
        }
        (column, row)
    }
}

/// Something stored beside a picture's pixels that every result keeps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetadataKind {
    ColourProfile,
    Exif,
    Xmp,
}

/// The EXIF data and first packet of XMP in a JPEG or TIFF, wherever they are.
pub struct MetadataWithIptc {
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<Vec<u8>>,
    /// The same XMP with the fields that only the photo's IPTC has, if there are any, or what stops
    /// them from being added.
    pub xmp_with_iptc: Result<Option<Vec<u8>>, Extra>,
}

/// The EXIF data and XMP in a PNG, whatever chunks they're in.
pub struct PngMetadata {
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<Vec<u8>>,
}

/// EXIF data or XMP in a PNG that's too long, can't be read, or differs from that in another chunk.
#[derive(Clone, Copy, Debug)]
pub struct LostMetadata;

/// XMP that could still turn a picture that's upright.
#[derive(Clone, Copy, Debug)]
pub struct UnclearRotation;

/// What changes when a file is written to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stamp {
    pub modified: SystemTime,
    pub size: u64,
}

impl Stamp {
    pub fn of(metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            modified: metadata.modified()?,
            size: metadata.len(),
        })
    }
}

/// A target that a run may scan.
pub struct Target {
    closed_folders: ClosedFolders,
    metadata: Metadata,
    path: PathBuf,
}

impl Target {
    /// Finds a target, given the user's home folder to tell which folders are closed.
    pub fn find(target: &Path, home: Option<&Path>) -> Result<Self, ScanError> {
        let unreadable = |source| unreadable(target, source);
        let path = fs::canonicalize(target).map_err(unreadable)?;
        let metadata = fs::metadata(&path).map_err(unreadable)?;
        let found = Self {
            closed_folders: ClosedFolders::new(home)?,
            metadata,
            path,
        };
        if let Some(closed) = found.closed_folders.around(found.folder()) {
            return Err(ScanError::Closed {
                closed: closed.to_owned(),
                target: target.to_owned(),
            });
        }
        if found.metadata.is_dir() {
            if walk::holds_results(&found.path).map_err(unreadable)? {
                return Err(ScanError::HoldsResults(target.to_owned()));
            }
        } else if !found.metadata.is_file() {
            return Err(ScanError::NotAFileOrFolder(target.to_owned()));
        }
        Ok(found)
    }

    /// The target itself, or the folder it's in if it's a single file.
    #[must_use]
    pub fn folder(&self) -> &Path {
        if self.metadata.is_dir() {
            return &self.path;
        }
        self.path.parent().unwrap_or(&self.path)
    }

    /// Where the results go when originals are kept.
    pub fn results(&self) -> Result<PathBuf, ScanError> {
        if self.metadata.is_dir() {
            return walk::results_folder(&self.path)
                .map_err(|source| unreadable(&self.path, source));
        }
        Ok(self.folder().to_owned())
    }

    #[must_use]
    pub fn location(&self, folder: KnownFolder) -> Location {
        Location {
            folder,
            path: self.path.clone(),
            results: None,
        }
    }

    pub fn scan(self, subfolders: Subfolders) -> Result<Scanned, ScanError> {
        let scanned = if self.metadata.is_dir() {
            walk::walk(self.path.clone(), subfolders, &self.closed_folders).map(Scanned::Folder)
        } else {
            read_file(self.path.clone(), &self.metadata).map(Scanned::File)
        };
        scanned.map_err(|source| unreadable(&self.path, source))
    }
}

#[derive(Debug)]
pub struct Location {
    /// The target itself, or the folder it's in if it's a single file.
    pub folder: KnownFolder,
    pub path: PathBuf,
    /// Where the results go. Nothing if originals aren't kept, or until it's there.
    pub results: Option<KnownFolder>,
}

impl Location {
    #[must_use]
    pub fn lost(&self) -> Option<Watched> {
        if !self.path.exists() {
            return Some(Watched::Target);
        }
        self.lost_folder()
    }

    /// Finds which folder is lost, whatever became of a single file in it.
    #[must_use]
    pub fn lost_folder(&self) -> Option<Watched> {
        // Checked first, so that losing a disk that both are on always counts as losing the target.
        let has_lost_results = self
            .results
            .as_ref()
            .is_some_and(|results| !results.is_there());
        if !self.folder.is_there() {
            return Some(Watched::Target);
        }
        has_lost_results.then_some(Watched::Results)
    }

    #[must_use]
    pub fn folder_of(&self, watched: Watched) -> &Path {
        match (watched, &self.results) {
            (Watched::Results, Some(results)) => results.path(),
            _ => self.folder.path(),
        }
    }
}

fn unreadable(target: &Path, source: io::Error) -> ScanError {
    match source.kind() {
        ErrorKind::NotADirectory | ErrorKind::NotFound => ScanError::Missing(target.to_owned()),
        _ => ScanError::Unreadable {
            path: target.to_owned(),
            source,
        },
    }
}

/// Gives nothing if the file isn't an animated WebP.
pub fn animated_webp(path: &Path) -> io::Result<Option<AnimatedWebp>> {
    webp::read_animation(&mut BufReader::new(File::open(path)?))
}

/// Fails if a result written to any of these folders would end up in a closed folder.
pub fn check_results(folders: &BTreeSet<PathBuf>, home: Option<&Path>) -> Result<(), ScanError> {
    let closed_folders = ClosedFolders::new(home)?;
    for folder in folders {
        // A folder that doesn't exist yet is created inside the nearest one that does.
        let mut above = folder.ancestors();
        let Some(real) = above.find_map(|folder| fs::canonicalize(folder).ok()) else {
            continue;
        };
        if let Some(closed) = closed_folders.around(&real) {
            return Err(ScanError::ClosedResults {
                closed: closed.to_owned(),
                results: folder.clone(),
            });
        }
    }
    Ok(())
}

pub fn bmp_exif(path: &Path) -> io::Result<Result<Option<Vec<u8>>, BmpProblem>> {
    bmp::read_exif(&mut File::open(path)?)
}

/// Gives nothing if the file isn't an undamaged GIF.
pub fn gif_animation(path: &Path) -> io::Result<Option<Animation>> {
    gif::read_animation(&mut BufReader::new(File::open(path)?))
}

pub fn gif_metadata(path: &Path) -> io::Result<Vec<(MetadataKind, Vec<u8>)>> {
    gif::read_metadata(&mut BufReader::new(File::open(path)?))
}

/// Finds which kind of original a file could be the result of, by the format it starts as, or by its
/// extension if reading it would download it.
pub fn kind_of_result(path: &Path) -> io::Result<Option<Kind>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() == 0 || has_audio_extension(path) {
        return Ok(None);
    }
    if is_only_in_cloud(&metadata) {
        let extension = path.extension().unwrap_or_default();
        let is_image = is_among(extension, &["jxl", "webp"]);
        let is_video = is_among(extension, &["mkv", "mp4"]);
        return Ok(is_image
            .then_some(Kind::Image)
            .or(is_video.then_some(Kind::Video)));
    }
    Ok(match identify(path)? {
        Contents::Image(Image::JpegXl { .. } | Image::WebP { .. }) => Some(Kind::Image),
        Contents::Video(Container::Matroska) => Some(Kind::Video),
        Contents::Video(Container::Mp4) => {
            mp4::is_from_ffmpeg(&mut File::open(path)?)?.then_some(Kind::Video)
        }
        _ => None,
    })
}

fn read_start(file: &mut impl Read) -> io::Result<Vec<u8>> {
    // Room for all of it takes a single read.
    let mut start = Vec::with_capacity(container::HEADER_LENGTH);
    file.take(container::HEADER_LENGTH as u64)
        .read_to_end(&mut start)?;
    Ok(start)
}

/// Whether an earlier run could have converted a file as this kind, going only by its name.
#[must_use]
pub fn could_have_result_by_name(path: &Path, kind: Kind) -> bool {
    match Extension::of(path) {
        Extension::Common(named) => named == kind && !has_unsupported_extension(path),
        Extension::Missing => true,
        Extension::Unfamiliar => false,
    }
}

/// Reads a whole JPEG for anything besides its main picture and thumbnails, because its header
/// doesn't always say what comes after its end marker.
pub fn jpeg_extra(path: &Path) -> io::Result<Option<Extra>> {
    jpeg::read_extra(&mut BufReader::new(File::open(path)?))
}

/// Whether an exact repack holds a JPEG with bytes that are no part of its contents.
pub fn repacked_jpeg_has_spare_bytes(jxl: &Path) -> io::Result<bool> {
    jxl::has_spare_bytes_in_jpeg(&mut BufReader::new(File::open(jxl)?))
}

pub fn jpeg_has_every_scan(path: &Path) -> io::Result<bool> {
    jpeg::has_every_scan(&mut BufReader::new(File::open(path)?))
}

pub fn jpeg_reaches_end_marker(path: &Path) -> io::Result<bool> {
    jpeg::reaches_end_marker(&mut BufReader::new(File::open(path)?))
}

/// Reads a whole JPEG that has no profile, and adds that of Adobe RGB (1998).
pub fn jpeg_with_adobe_rgb(path: &Path) -> io::Result<Vec<u8>> {
    Ok(jpeg::with_profile(fs::read(path)?, &icc::adobe_rgb()))
}

pub fn jpeg_metadata(path: &Path) -> io::Result<MetadataWithIptc> {
    jpeg::read_metadata(&mut BufReader::new(File::open(path)?), Vec::new())
}

/// Reads the metadata of the JPEG that was restored from a JPEG XL, but the XMP of the JPEG XL itself.
pub fn repacked_jpeg_metadata(jpeg: &Path, jxl: &Path) -> io::Result<MetadataWithIptc> {
    let packets = jxl::read_xmp(&mut BufReader::new(File::open(jxl)?))?;
    jpeg::read_metadata(&mut BufReader::new(File::open(jpeg)?), packets)
}

/// Reads how a JPEG XL describes its colours. Gives nothing if converto doesn't know.
pub fn jxl_colours(path: &Path) -> io::Result<Option<JxlColours>> {
    jxl::read_colours(&mut BufReader::new(File::open(path)?))
}

/// Reads the metadata of a JPEG XL that was encoded without compressing it.
pub fn jxl_metadata(path: &Path) -> io::Result<Vec<(MetadataKind, Vec<u8>)>> {
    jxl::read_metadata(&mut BufReader::new(File::open(path)?))
}

/// Reads the XMP of a JPEG XL. Gives nothing if it's compressed.
pub fn jxl_plain_xmp(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let packets = jxl::read_xmp(&mut BufReader::new(File::open(path)?))?;
    Ok(packets.into_iter().next().flatten())
}

/// Reads a whole exact repack, and makes it restore the JPEG of another repack with the same pixels. Gives
/// nothing if either can't restore any.
pub fn jxl_restoring_jpeg_of(repack: &Path, other: &Path) -> io::Result<Option<Vec<u8>>> {
    jxl::with_restoration_of(fs::read(repack)?, &fs::read(other)?)
}

/// Reads an exact repack of a grey JPEG, and changes how macOS draws it, so that it gets no black edge.
/// Gives nothing if it isn't an exact repack.
pub fn repack_without_black_edge(repack: &Path) -> io::Result<Option<Vec<u8>>> {
    jxl::with_more_bits_named(fs::read(repack)?)
}

/// Reads a whole JPEG XL, and adds XMP to it. Gives nothing for one without a container.
pub fn jxl_with_xmp(path: &Path, xmp: &[u8]) -> io::Result<Option<Vec<u8>>> {
    Ok(jxl::with_xmp(fs::read(path)?, xmp))
}

/// Reads a whole JPEG XL, and marks it as the lossless result of a TIFF or BMP. Gives nothing if there's
/// no place for a mark in it.
pub fn jxl_with_mark(path: &Path) -> io::Result<Option<Vec<u8>>> {
    Ok(jxl::with_mark(fs::read(path)?))
}

pub fn png_metadata(path: &Path) -> io::Result<Result<PngMetadata, LostMetadata>> {
    let details = png::read_details(&mut BufReader::new(File::open(path)?))?;
    Ok(details.map(|details| details.metadata))
}

/// Changes every rotation in a WebP to say that the picture is upright.
pub fn reset_webp_orientation(path: &Path) -> io::Result<Result<(), UnclearRotation>> {
    webp::reset_orientation(&mut File::options().read(true).write(true).open(path)?)
}

/// Says that an animated WebP has transparency if its frames leave any of its canvas bare.
pub fn mark_bare_webp_canvas(path: &Path) -> io::Result<()> {
    webp::mark_bare_canvas(&mut File::options().read(true).write(true).open(path)?)
}

/// How many bytes hold metadata that every result keeps, in an original or in the PNG that a HEIC was
/// decoded to.
pub fn metadata_size(file: &mut (impl BufRead + Seek), original: &Image) -> io::Result<u64> {
    let total = |metadata: Vec<(MetadataKind, Vec<u8>)>| {
        let sizes = metadata.iter().map(|(_, contents)| contents.len() as u64);
        sizes.sum()
    };
    match original {
        Image::Bmp { .. } => {
            let exif = bmp::read_exif(file)?.ok().flatten();
            Ok(exif.map_or(0, |exif| exif.len() as u64))
        }
        Image::Gif { .. } => gif::read_metadata(file).map(total),
        Image::Heic { .. } | Image::Png { .. } => png::metadata_size(file),
        Image::Jpeg { .. } => jpeg::metadata_size(file),
        Image::JpegXl { .. } => jxl::metadata_size(file),
        Image::Tiff { .. } => tiff::metadata_size(file),
        Image::WebP { .. } => webp::read_metadata(file).map(total),
    }
}

/// Lists the kinds of chunk in a PNG, in order.
pub fn png_chunks(path: &Path) -> io::Result<Vec<[u8; 4]>> {
    png::read_kinds(&mut BufReader::new(File::open(path)?))
}

/// Reads a whole PNG, and adds a chunk that says its colours are sRGB.
pub fn png_marked_as_srgb(path: &Path) -> io::Result<Vec<u8>> {
    let mut png = fs::read(path)?;
    png::mark_as_srgb(&mut png);
    Ok(png)
}

/// Reads a whole PNG without its profile.
pub fn png_without_profile(path: &Path) -> io::Result<Vec<u8>> {
    Ok(png::without_chunks(&fs::read(path)?, &[png::PROFILE]))
}

/// Reads a whole PNG without the chunks that `cjxl` makes too much of, or gives nothing if it has none.
pub fn png_for_jxl(path: &Path, image: Image) -> io::Result<Option<Vec<u8>>> {
    /// It only says how many bits a picture had before it became a PNG, but `cjxl` cuts every channel to
    /// that many.
    const BITS: [u8; 4] = *b"sBIT";
    const COORDINATES: [u8; 4] = *b"cHRM";
    const GAMMA: [u8; 4] = *b"gAMA";
    const NUMBERS: [u8; 4] = *b"cICP";
    let mut unwanted = vec![BITS];
    if let Image::Png {
        has_needless_numbers,
        has_unused_profile,
        jxl_reading,
        ..
    } = image
    {
        if has_needless_numbers {
            unwanted.push(NUMBERS);
        }
        if has_unused_profile {
            unwanted.push(png::PROFILE);
        }
        // `cjxl` refuses some that macOS ignores, though they change nothing.
        if jxl_reading == JxlReading::NeedsRgb(ImageColours::Standard) {
            unwanted.extend([COORDINATES, GAMMA]);
        }
    }
    let chunks = png_chunks(path)?;
    if !unwanted.iter().any(|kind| chunks.contains(kind)) {
        return Ok(None);
    }
    Ok(Some(png::without_chunks(&fs::read(path)?, &unwanted)))
}

pub fn tiff_metadata(path: &Path) -> io::Result<Result<MetadataWithIptc, TiffProblem>> {
    tiff::read_metadata(&mut BufReader::new(File::open(path)?))
}

pub fn tiff_profile(path: &Path) -> io::Result<Result<Option<Vec<u8>>, TiffProblem>> {
    tiff::read_profile(&mut BufReader::new(File::open(path)?))
}

/// Whether a photo has the identifier that Apple gives to both halves of a Live Photo.
pub fn names_live_photo(photo: &Path) -> io::Result<bool> {
    Ok(exif::names_live_photo(&fs::read(photo)?))
}

/// Whether a `.MOV` holds everything that it should, with no detail of this name among it. `ffprobe`
/// doesn't mention what is missing, and misreads details that several programs have written.
pub fn mov_lacks(path: &Path, detail: &str) -> io::Result<bool> {
    mov::lacks(&mut File::open(path)?, detail.as_bytes())
}

/// Whether image viewers and encoders can use a colour profile beside RGB pixels. One for grey
/// pictures is ignored or refused.
#[must_use]
pub fn describes_rgb(profile: &[u8]) -> bool {
    colours_of(profile) == Some(b"RGB ")
}

/// Names the colours that a profile is for.
fn colours_of(profile: &[u8]) -> Option<&[u8]> {
    profile.get(16..20)
}

#[must_use]
pub fn grey_profile_as_rgb(profile: &[u8]) -> Option<Vec<u8>> {
    icc::grey_as_rgb(profile)
}

#[must_use]
pub fn profile_can_be_kept_in_jxl(profile: &[u8]) -> bool {
    icc::can_be_kept_in_jxl(profile)
}

#[must_use]
pub fn has_flat_start(profile: &[u8]) -> bool {
    icc::has_flat_start(profile)
}

#[must_use]
pub fn has_tables(profile: &[u8]) -> bool {
    icc::has_tables(profile)
}

#[must_use]
pub fn reading_of_profile(profile: &[u8], described: MisreadCurve) -> ProfileReading {
    icc::reading(profile, described)
}

pub fn webp_metadata(path: &Path) -> io::Result<Vec<(MetadataKind, Vec<u8>)>> {
    webp::read_metadata(&mut BufReader::new(File::open(path)?))
}

/// Fills in what `ffprobe` leaves out of a video, or doesn't warn about.
pub fn describe_video(video: &mut Video, path: &Path, container: Container) -> io::Result<()> {
    let file = &mut BufReader::new(File::open(path)?);
    match container {
        Container::Mp4 => mp4::describe_video(video, file),
        _ if joined::has_several_videos(&mut *file, container)? => {
            video.description = Description::SeveralVideos;
            Ok(())
        }
        Container::Matroska | Container::WebM => matroska::describe_video(video, file),
        _ => Ok(()),
    }
}

/// Whether an MP4 gives a date that `ffprobe` reads wrongly.
pub fn has_misread_date(path: &Path, container: Container) -> io::Result<bool> {
    match container {
        Container::Mp4 => mp4::has_misread_date(&mut BufReader::new(File::open(path)?)),
        _ => Ok(false),
    }
}

/// Finds when each of an MP4's tracks with edits plays, by the track's number.
pub fn read_edit_times(path: &Path, container: Container) -> io::Result<BTreeMap<u32, EditTimes>> {
    match container {
        Container::Mp4 => mp4::read_edit_times(&mut BufReader::new(File::open(path)?)),
        _ => Ok(BTreeMap::new()),
    }
}

pub fn video_is_cut_short(path: &Path, container: Container) -> io::Result<bool> {
    let file = &mut BufReader::new(File::open(path)?);
    match container {
        Container::Matroska | Container::WebM => matroska::is_cut_short(file),
        Container::Mp4 => mp4::is_cut_short(file),
        _ => Ok(false),
    }
}

pub fn read_file(path: PathBuf, metadata: &Metadata) -> io::Result<ScannedFile> {
    Ok(ScannedFile {
        contents: match Unread::of(metadata) {
            Some(unread) => Contents::Unread(unread),
            None => identify(&path)?,
        },
        extension: Extension::of(&path),
        identity: Identity::from(metadata),
        stamp: Stamp::of(metadata)?,
        path,
    })
}

pub fn identify(path: &Path) -> io::Result<Contents> {
    let mut reader = BufReader::new(File::open(path)?);
    let header = read_start(&mut reader)?;
    reader.rewind()?;

    let image = if bmp::is_signature(&header) {
        return bmp::read_header(&mut reader);
    } else if gif::is_signature(&header) {
        gif::read_header(&mut reader)?
    } else if header.starts_with(&jpeg::SIGNATURE) {
        jpeg::read_header(&mut reader)?
    } else if jxl::is_signature(&header) {
        jxl::read_header(&mut reader)?
    } else if header.starts_with(&png::SIGNATURE) {
        png::read_header(&mut reader)?
    } else if webp::is_signature(&header) {
        webp::read_header(&mut reader)?
    } else if tiff::is_signature(&header) {
        return tiff::read_header(&mut reader);
    } else if let Some(format) = unsupported::identify(&header) {
        return Ok(Contents::UnsupportedImage(format));
    } else if brands(&header).any(heic::is_brand) {
        return heic::read_header(&mut reader);
    } else {
        let video = container::identify(&header).filter(|_| !has_audio_extension(path));
        return Ok(video.map_or(Contents::Unsupported, Contents::Video));
    };
    Ok(image.map_or(Contents::Damaged, Contents::Image))
}

/// The brands in the box that starts a HEIC, an AVIF, or an MP4, without the version number
/// that's after the first.
fn brands(header: &[u8]) -> impl Iterator<Item = [u8; 4]> + Clone {
    let length = header
        .first_chunk()
        .filter(|_| header.get(4..8) == Some(b"ftyp"))
        .map_or(0, |length| u32::from_be_bytes(*length) as usize);
    let brands = header.get(8..length.min(header.len())).unwrap_or_default();
    let (brands, _) = brands.as_chunks();
    let compatible = brands.get(2..).unwrap_or_default();
    brands.first().into_iter().chain(compatible).copied()
}

/// Reads the length and kind of the next box in a HEIC, where a length of 0 means that it
/// runs to the end of the file.
fn read_box_header(reader: &mut impl Read) -> io::Result<Option<(u64, [u8; 4])>> {
    let Some([l1, l2, l3, l4, kind @ ..]) = read_array::<8>(reader)? else {
        return Ok(None);
    };
    let length = match u32::from_be_bytes([l1, l2, l3, l4]) {
        1 => read_array(reader)?.map_or(0, u64::from_be_bytes),
        length => length.into(),
    };
    Ok(Some((length, kind)))
}

/// Gives nothing where the file ends first.
fn read_array<const N: usize>(reader: &mut impl Read) -> io::Result<Option<[u8; N]>> {
    let mut bytes = [0; N];
    match reader.read_exact(&mut bytes) {
        Ok(()) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(error),
    }
}

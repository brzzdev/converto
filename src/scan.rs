use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, BufReader, ErrorKind, Read, Seek};
use std::ops::RangeInclusive;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use thiserror::Error;

mod closed;
mod exif;
mod jpeg;
mod png;
#[cfg_attr(target_os = "linux", path = "scan/linux.rs")]
#[cfg_attr(target_os = "macos", path = "scan/macos.rs")]
mod system;
mod unsupported;
mod walk;

use closed::ClosedFolders;
pub use walk::{RESULTS_SUFFIX, ScannedFolder, UnreadableFile, UnreadableFolder};

const IMAGE_EXTENSIONS: [&str; 16] = [
    "apng", "avif", "bmp", "gif", "heic", "heif", "hif", "jfif", "jpe", "jpeg", "jpg", "jxl",
    "png", "tif", "tiff", "webp",
];
const VIDEO_EXTENSIONS: [&str; 18] = [
    "3g2", "3gp", "asf", "avi", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpe", "mpeg", "mpg",
    "mts", "ts", "vob", "webm", "wmv",
];

#[derive(Debug, Error)]
pub enum ScanError {
    #[error("{} can't be the target, because the files in {} belong to an app, a disc, or a camcorder", target.display(), closed.display())]
    Closed { closed: PathBuf, target: PathBuf },
    #[error("{} holds the results of an earlier run, and its originals are still there", .0.display())]
    HoldsResults(PathBuf),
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
    pub path: PathBuf,
    pub stamp: Stamp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Contents {
    Damaged,
    Image(Image),
    Unread(Unread),
    Unsupported,
    /// A raw photo, TIFF, BMP, or AVIF.
    UnsupportedImage,
}

/// Why a file was left unopened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unread {
    /// Opening it would download it.
    OnlyInCloud,
    SeveralHardLinks,
}

impl Unread {
    fn of(metadata: &Metadata) -> Option<Self> {
        if metadata.nlink() > 1 {
            Some(Self::SeveralHardLinks)
        } else if system::is_only_in_cloud(metadata) {
            Some(Self::OnlyInCloud)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Image {
    Jpeg {
        dimensions: Dimensions,
        ink: Ink,
    },
    Png {
        dimensions: Dimensions,
        motion: Motion,
    },
}

impl Image {
    /// The size as displayed, after any rotation.
    #[must_use]
    pub const fn dimensions(&self) -> Dimensions {
        match self {
            Self::Jpeg { dimensions, .. } | Self::Png { dimensions, .. } => *dimensions,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ink {
    Cmyk,
    GreyOrColour,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Motion {
    Animated,
    Still,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Image,
    Video,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Extension {
    Common(Kind),
    Missing,
    Unfamiliar,
}

impl Extension {
    fn of(path: &Path) -> Self {
        let Some(extension) = path.extension() else {
            return Self::Missing;
        };
        let is_among = |extensions: &[&str]| {
            extensions
                .iter()
                .any(|common| extension.eq_ignore_ascii_case(OsStr::new(common)))
        };
        if is_among(&IMAGE_EXTENSIONS) {
            Self::Common(Kind::Image)
        } else if is_among(&VIDEO_EXTENSIONS) {
            Self::Common(Kind::Video)
        } else {
            Self::Unfamiliar
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Dimensions {
    pub height: u32,
    pub width: u32,
}

impl Dimensions {
    fn displayed(self, orientation: Option<u16>) -> Self {
        const ON_ITS_SIDE: RangeInclusive<u16> = 5..=8;

        match orientation {
            Some(orientation) if ON_ITS_SIDE.contains(&orientation) => Self {
                height: self.width,
                width: self.height,
            },
            _ => self,
        }
    }
}

/// What changes when a file is written to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Stamp {
    pub modified: SystemTime,
    pub size: u64,
}

impl Stamp {
    pub fn read(path: &Path) -> io::Result<Self> {
        Self::of(&fs::metadata(path)?)
    }

    fn of(metadata: &Metadata) -> io::Result<Self> {
        Ok(Self {
            modified: metadata.modified()?,
            size: metadata.len(),
        })
    }
}

/// Scans a target, given the user's home folder to tell which folders are closed.
pub fn scan(
    target: &Path,
    subfolders: Subfolders,
    home: Option<&Path>,
) -> Result<Scanned, ScanError> {
    let unreadable = |source: io::Error| match source.kind() {
        ErrorKind::NotADirectory | ErrorKind::NotFound => ScanError::Missing(target.to_owned()),
        _ => ScanError::Unreadable {
            path: target.to_owned(),
            source,
        },
    };

    let path = fs::canonicalize(target).map_err(unreadable)?;
    let metadata = fs::metadata(&path).map_err(unreadable)?;
    let closed_folders = ClosedFolders::new(home);
    let folder = if metadata.is_dir() {
        Some(path.as_path())
    } else {
        path.parent()
    };
    if let Some(closed) = folder.and_then(|folder| closed_folders.around(folder)) {
        return Err(ScanError::Closed {
            closed: closed.to_owned(),
            target: target.to_owned(),
        });
    }
    if metadata.is_dir() {
        if walk::holds_results(&path).map_err(unreadable)? {
            return Err(ScanError::HoldsResults(target.to_owned()));
        }
        return walk::walk(path, subfolders, &closed_folders)
            .map(Scanned::Folder)
            .map_err(unreadable);
    }
    if !metadata.is_file() {
        return Err(ScanError::NotAFileOrFolder(target.to_owned()));
    }
    read_file(path, &metadata)
        .map(Scanned::File)
        .map_err(unreadable)
}

/// Whether opening a file would download it.
pub fn is_only_in_cloud(path: &Path) -> io::Result<bool> {
    Ok(system::is_only_in_cloud(&fs::metadata(path)?))
}

pub fn jpeg_reaches_end_marker(path: &Path) -> io::Result<bool> {
    jpeg::reaches_end_marker(&mut BufReader::new(File::open(path)?))
}

fn read_file(path: PathBuf, metadata: &Metadata) -> io::Result<ScannedFile> {
    Ok(ScannedFile {
        contents: match Unread::of(metadata) {
            Some(unread) => Contents::Unread(unread),
            None => identify(&path)?,
        },
        extension: Extension::of(&path),
        stamp: Stamp::of(metadata)?,
        path,
    })
}

fn identify(path: &Path) -> io::Result<Contents> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut header = Vec::new();
    reader
        .by_ref()
        .take(unsupported::HEADER_LENGTH)
        .read_to_end(&mut header)?;
    reader.rewind()?;

    let image = if header.starts_with(&jpeg::SIGNATURE) {
        jpeg::read_header(&mut reader)?
    } else if header.starts_with(&png::SIGNATURE) {
        png::read_header(&mut reader)?
    } else if unsupported::is_image(&header) {
        return Ok(Contents::UnsupportedImage);
    } else {
        return Ok(Contents::Unsupported);
    };
    Ok(image.map_or(Contents::Damaged, Contents::Image))
}

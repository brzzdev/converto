use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, BufReader, ErrorKind, Read, Seek};
use std::path::{self, Path, PathBuf};
use std::time::SystemTime;

use thiserror::Error;

mod exif;
mod jpeg;
mod png;

const COMMON_EXTENSIONS: [&str; 34] = [
    "3g2", "3gp", "apng", "asf", "avi", "avif", "bmp", "flv", "gif", "heic", "heif", "hif", "jfif",
    "jpe", "jpeg", "jpg", "jxl", "m2ts", "m4v", "mkv", "mov", "mp4", "mpe", "mpeg", "mpg", "mts",
    "png", "tif", "tiff", "ts", "vob", "webm", "webp", "wmv",
];

#[derive(Debug, Error)]
pub enum ScanError {
    #[error("{} is a folder, and converting folders isn't built yet", .0.display())]
    Folder(PathBuf),
    #[error("{} doesn't exist", .0.display())]
    Missing(PathBuf),
    #[error("{} isn't an ordinary file", .0.display())]
    NotAFile(PathBuf),
    #[error("{} couldn't be read: {source}", path.display())]
    Unreadable { path: PathBuf, source: io::Error },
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
    Unsupported,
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
pub enum Extension {
    Common,
    Missing,
    Unfamiliar,
}

impl Extension {
    fn of(path: &Path) -> Self {
        let Some(extension) = path.extension() else {
            return Self::Missing;
        };
        let is_common = COMMON_EXTENSIONS
            .iter()
            .any(|common| extension.eq_ignore_ascii_case(OsStr::new(common)));
        if is_common {
            Self::Common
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
        match orientation {
            Some(5..=8) => Self {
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

pub fn scan(target: &Path) -> Result<ScannedFile, ScanError> {
    let unreadable = |source: io::Error| match source.kind() {
        ErrorKind::NotADirectory | ErrorKind::NotFound => ScanError::Missing(target.to_owned()),
        _ => ScanError::Unreadable {
            path: target.to_owned(),
            source,
        },
    };

    let path = follow(target).map_err(unreadable)?;
    let metadata = fs::metadata(&path).map_err(unreadable)?;
    if metadata.is_dir() {
        return Err(ScanError::Folder(target.to_owned()));
    }
    if !metadata.is_file() {
        return Err(ScanError::NotAFile(target.to_owned()));
    }

    Ok(ScannedFile {
        contents: identify(&path).map_err(unreadable)?,
        extension: Extension::of(&path),
        stamp: Stamp::of(&metadata).map_err(unreadable)?,
        path,
    })
}

pub fn jpeg_reaches_end_marker(path: &Path) -> io::Result<bool> {
    jpeg::reaches_end_marker(&mut BufReader::new(File::open(path)?))
}

fn follow(target: &Path) -> io::Result<PathBuf> {
    if fs::symlink_metadata(target)?.is_symlink() {
        return fs::canonicalize(target);
    }
    path::absolute(target)
}

fn identify(path: &Path) -> io::Result<Contents> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut signature = Vec::new();
    reader
        .by_ref()
        .take(png::SIGNATURE.len() as u64)
        .read_to_end(&mut signature)?;
    reader.rewind()?;

    let image = if signature.starts_with(&jpeg::SIGNATURE) {
        jpeg::read_header(&mut reader)?
    } else if signature == png::SIGNATURE {
        png::read_header(&mut reader)?
    } else {
        return Ok(Contents::Unsupported);
    };
    Ok(image.map_or(Contents::Damaged, Contents::Image))
}

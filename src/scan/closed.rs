use std::ffi::OsStr;
use std::path::Path;

use super::{ScanError, system, unreadable};
use crate::known_folder::Identity;

/// Listed because macOS recognises only some of these folders, and Linux none.
const EXTENSIONS: [&str; 28] = [
    "aplibrary",
    "app",
    "band",
    "cmproj",
    "cocatalog",
    "dvdmedia",
    "dvdproj",
    "fcarch",
    "fcpbundle",
    "fcpcache",
    "fcpxmld",
    "imovielibrary",
    "imovieproject",
    "logic",
    "logicx",
    "lrcat-data",
    "lrdata",
    "lrlibrary",
    "migratedaplibrary",
    "migratedphotolibrary",
    "musiclibrary",
    "photolibrary",
    "photoslibrary",
    "pvt",
    "rcproject",
    "screenflow",
    "theater",
    "tvlibrary",
];
const NAMES: [&str; 5] = [
    "AVCHD",
    "BDMV",
    "iPhoto Library",
    "Photo Booth Library",
    "VIDEO_TS",
];

/// Tells which folders belong to an app, a disc, or a camcorder.
pub struct ClosedFolders {
    /// Holds a folder for each account with Dropbox and similar.
    cloud_storage: Option<Identity>,
    library: Option<Identity>,
    /// Holds iCloud Drive.
    mobile_documents: Option<Identity>,
}

impl ClosedFolders {
    /// Fails if there's no telling which folder is the library.
    pub fn new(home: Option<&Path>) -> Result<Self, ScanError> {
        let library = home
            .filter(|_| cfg!(target_os = "macos"))
            .map(|home| home.join("Library"));
        let inside_library = |name| Identity::of(&library.as_ref()?.join(name)).ok();
        Ok(Self {
            cloud_storage: inside_library("CloudStorage"),
            library: match library.as_deref().map(|path| (path, Identity::of(path))) {
                Some((_, Ok(library))) => Some(library),
                Some((path, Err(source))) => match unreadable(path, source) {
                    ScanError::Missing(_) => None,
                    error => return Err(error),
                },
                None => None,
            },
            mobile_documents: inside_library("Mobile Documents"),
        })
    }

    pub fn include(&self, folder: &Path) -> bool {
        self.may_be_library(folder)
            || (has_closed_name(folder) || system::is_package(folder)) && !self.is_account(folder)
    }

    /// The closed folder that a folder is, or is inside.
    pub fn around<'a>(&self, folder: &'a Path) -> Option<&'a Path> {
        let is_in_cloud_folder = folder.ancestors().any(|ancestor| {
            is_same(self.cloud_storage, ancestor) || is_same(self.mobile_documents, ancestor)
        });
        folder.ancestors().find(|ancestor| {
            self.include(ancestor) && !(is_in_cloud_folder && is_same(self.library, ancestor))
        })
    }

    fn may_be_library(&self, folder: &Path) -> bool {
        self.library
            .is_some_and(|library| !Identity::of(folder).is_ok_and(|found| found != library))
    }

    /// Whether a folder is named after a cloud account, whose domain can look like an app's name.
    fn is_account(&self, folder: &Path) -> bool {
        folder
            .parent()
            .is_some_and(|parent| is_same(self.cloud_storage, parent))
    }
}

fn is_same(known: Option<Identity>, folder: &Path) -> bool {
    known.is_some_and(|known| Identity::of(folder).is_ok_and(|found| found == known))
}

fn has_closed_name(folder: &Path) -> bool {
    let is_among = |part: Option<&OsStr>, closed: &[&str]| {
        part.is_some_and(|part| closed.iter().any(|name| part.eq_ignore_ascii_case(name)))
    };
    is_among(folder.extension(), &EXTENSIONS) || is_among(folder.file_name(), &NAMES)
}

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::system;

/// Listed because macOS recognises only some of these folders, and Linux none.
const EXTENSIONS: [&str; 28] = [
    "app",
    "aplibrary",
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
    "Photo Booth Library",
    "VIDEO_TS",
    "iPhoto Library",
];

/// Tells which folders belong to an app, a disc, or a camcorder.
pub struct ClosedFolders {
    /// iCloud Drive and similar, which are inside the home `Library` but aren't closed.
    cloud_folders: Vec<Identity>,
    library: Option<Identity>,
}

impl ClosedFolders {
    pub fn new(home: Option<&Path>) -> Self {
        let library = home
            .filter(|_| cfg!(target_os = "macos"))
            .map(|home| home.join("Library"));
        Self {
            cloud_folders: library
                .iter()
                .flat_map(|library| ["CloudStorage", "Mobile Documents"].map(|n| library.join(n)))
                .filter_map(|folder| Identity::of(&folder))
                .collect(),
            library: library.as_deref().and_then(Identity::of),
        }
    }

    pub fn include(&self, folder: &Path) -> bool {
        has_closed_name(folder) || self.is_library(folder) || system::is_package(folder)
    }

    /// The closed folder that a folder is, or is inside.
    pub fn around<'a>(&self, folder: &'a Path) -> Option<&'a Path> {
        let is_in_cloud_folder = folder.ancestors().any(|ancestor| {
            Identity::of(ancestor).is_some_and(|identity| self.cloud_folders.contains(&identity))
        });
        folder.ancestors().find(|ancestor| {
            self.include(ancestor) && !(is_in_cloud_folder && self.is_library(ancestor))
        })
    }

    fn is_library(&self, folder: &Path) -> bool {
        self.library.is_some() && self.library == Identity::of(folder)
    }
}

/// Finds a folder whichever way its path is written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Identity {
    disk: u64,
    number: u64,
}

impl Identity {
    fn of(folder: &Path) -> Option<Self> {
        let metadata = fs::metadata(folder).ok()?;
        Some(Self {
            disk: metadata.dev(),
            number: metadata.ino(),
        })
    }
}

fn has_closed_name(folder: &Path) -> bool {
    let is_among = |part: Option<&OsStr>, closed: &[&str]| {
        part.is_some_and(|part| closed.iter().any(|name| part.eq_ignore_ascii_case(name)))
    };
    is_among(folder.extension(), &EXTENSIONS) || is_among(folder.file_name(), &NAMES)
}

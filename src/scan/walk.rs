use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{Extension, Kind, ScannedFile, Subfolders, read_file};

pub const RESULTS_SUFFIX: &str = " (converted)";
/// Stands in for the name of the disk at `/`, which has none.
const UNNAMED_DISK: &str = "Disk";

#[derive(Debug)]
pub struct ScannedFolder {
    pub files: Vec<ScannedFile>,
    pub path: PathBuf,
    /// Where the results go when originals are kept.
    pub results: PathBuf,
    pub unreadable_files: Vec<UnreadableFile>,
    pub unreadable_folders: Vec<UnreadableFolder>,
}

/// A file that has the extension of an image or video.
#[derive(Debug)]
pub struct UnreadableFile {
    pub error: io::Error,
    pub kind: Kind,
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct UnreadableFolder {
    pub error: io::Error,
    pub path: PathBuf,
}

/// Finds every ordinary file in a folder. Fails only if the folder itself can't be read.
pub fn walk(folder: PathBuf, subfolders: Subfolders) -> io::Result<ScannedFolder> {
    let disk = fs::metadata(&folder)?.dev();
    let mut scanned = ScannedFolder {
        files: Vec::new(),
        results: results_folder(&folder)?,
        path: folder,
        unreadable_files: Vec::new(),
        unreadable_folders: Vec::new(),
    };

    let entries = list(&scanned.path)?;
    let mut waiting = scanned.add(&entries);
    if subfolders == Subfolders::LeftOut {
        return Ok(scanned);
    }
    while let Some(path) = waiting.pop() {
        match enter(&path, disk) {
            Ok(entries) => waiting.extend(scanned.add(&entries)),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => scanned
                .unreadable_folders
                .push(UnreadableFolder { error, path }),
        }
    }
    scanned
        .unreadable_folders
        .sort_by(|one, other| one.path.cmp(&other.path));
    Ok(scanned)
}

impl ScannedFolder {
    fn add(&mut self, entries: &[DirEntry]) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        for entry in entries {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(kind) if kind.is_file() => self.add_file(entry),
                _ => {}
            }
        }
        folders
    }

    fn add_file(&mut self, entry: &DirEntry) {
        let path = entry.path();
        let read = entry
            .metadata()
            .and_then(|metadata| read_file(path.clone(), &metadata));
        match read {
            Ok(file) => self.files.push(file),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                if let Extension::Common(kind) = Extension::of(&path) {
                    self.unreadable_files
                        .push(UnreadableFile { error, kind, path });
                }
            }
        }
    }
}

/// Lists a subfolder, as empty if it's one that a run leaves out.
fn enter(folder: &Path, disk: u64) -> io::Result<Vec<DirEntry>> {
    if fs::symlink_metadata(folder)?.dev() != disk || holds_results(folder)? {
        return Ok(Vec::new());
    }
    list(folder)
}

fn list(folder: &Path) -> io::Result<Vec<DirEntry>> {
    fs::read_dir(folder)?.collect()
}

/// Whether a folder has the results of another that's still there.
pub fn holds_results(folder: &Path) -> io::Result<bool> {
    let Some(originals) = folder
        .file_name()
        .and_then(|name| name.as_bytes().strip_suffix(RESULTS_SUFFIX.as_bytes()))
        .filter(|name| !name.is_empty())
    else {
        return Ok(false);
    };
    if folder.with_file_name(OsStr::from_bytes(originals)).is_dir() {
        return Ok(true);
    }
    let Some(disk) = folder.parent() else {
        return Ok(false);
    };
    if !is_whole_disk(disk)? {
        return Ok(false);
    }
    // Compared as files, because a disk can store a name in another Unicode form.
    match fs::symlink_metadata(results_folder(disk)?) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        Ok(results) => {
            let folder = fs::symlink_metadata(folder)?;
            Ok((results.dev(), results.ino()) == (folder.dev(), folder.ino()))
        }
    }
}

fn results_folder(originals: &Path) -> io::Result<PathBuf> {
    let mut name = OsString::from(originals.file_name().unwrap_or(OsStr::new(UNNAMED_DISK)));
    name.push(RESULTS_SUFFIX);
    Ok(if is_whole_disk(originals)? {
        originals.join(name)
    } else {
        originals.with_file_name(name)
    })
}

fn is_whole_disk(folder: &Path) -> io::Result<bool> {
    let Some(parent) = folder.parent() else {
        return Ok(true);
    };
    Ok(fs::metadata(parent)?.dev() != fs::metadata(folder)?.dev())
}

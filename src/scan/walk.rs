use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::FileType;

use super::closed::ClosedFolders;
use super::{Contents, Extension, Kind, ScannedFile, Subfolders, Unread, read_file, system};
use crate::folder::{self, Entry};
use crate::threads::map_together;

/// More make macOS slower, because they wait for each other.
pub const READS_AT_ONCE: usize = 4;
pub const RESULTS_SUFFIX: &str = " (converted)";
/// Stands in for the name of the disk at `/`, which has none.
const UNNAMED_DISK: &str = "Disk";

#[derive(Debug)]
pub struct ScannedFolder {
    /// How many folders that belong to an app, a disc, or a camcorder were left alone.
    pub closed_folders: usize,
    pub files: Vec<ScannedFile>,
    /// The kind of each file that was left alone because it has several hard links, going by its
    /// extension.
    pub hard_linked: Vec<Kind>,
    pub path: PathBuf,
    /// How many Git repositories inside the folder were left alone.
    pub repositories: usize,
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

/// Finds every file in a folder that a run may touch. Fails only if the folder itself can't be
/// read.
pub fn walk(
    folder: PathBuf,
    subfolders: Subfolders,
    closed_folders: &ClosedFolders,
) -> io::Result<ScannedFolder> {
    let disk = fs::metadata(&folder)?.dev();
    let mut scanned = ScannedFolder {
        closed_folders: 0,
        files: Vec::new(),
        hard_linked: Vec::new(),
        repositories: 0,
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
        match enter(&path, disk, closed_folders) {
            Ok(Entered::Closed) => scanned.closed_folders += 1,
            Ok(Entered::LeftOut) => {}
            Ok(Entered::Listed(entries)) => waiting.extend(scanned.add(&entries)),
            Ok(Entered::Repository) => scanned.repositories += 1,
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
    fn add(&mut self, entries: &[Entry]) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        let found = map_together(entries.iter().collect(), READS_AT_ONCE, look_at);
        for found in found.into_iter().flatten() {
            match found {
                Found::File(path, file) => self.add_file(path, file),
                Found::Folder(path) => folders.push(path),
            }
        }
        folders
    }

    fn add_file(&mut self, path: PathBuf, file: io::Result<ScannedFile>) {
        match file {
            Ok(file) if file.contents == Contents::Unread(Unread::SeveralHardLinks) => {
                if let Extension::Common(kind) = Extension::of(&path)
                    && !file.has_unsupported_extension()
                {
                    self.hard_linked.push(kind);
                }
            }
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

enum Found {
    File(PathBuf, io::Result<ScannedFile>),
    Folder(PathBuf),
}

/// Reads it if it's a file. Gives nothing for whatever a run leaves alone.
fn look_at(entry: &Entry) -> Option<Found> {
    let metadata = entry.metadata();
    if is_hidden(&entry.name, metadata.as_ref().ok()) {
        return None;
    }
    let path = entry.path.clone();
    match entry.file_type() {
        Ok(FileType::Directory) => Some(Found::Folder(path)),
        Ok(FileType::RegularFile) => {
            let file = metadata.and_then(|metadata| read_file(path.clone(), &metadata));
            Some(Found::File(path, file))
        }
        _ => None,
    }
}

enum Entered {
    Closed,
    /// Another disk, or the results of an earlier run.
    LeftOut,
    Listed(Vec<Entry>),
    Repository,
}

fn enter(folder: &Path, disk: u64, closed_folders: &ClosedFolders) -> io::Result<Entered> {
    if fs::symlink_metadata(folder)?.dev() != disk || holds_results(folder)? {
        return Ok(Entered::LeftOut);
    }
    if closed_folders.include(folder) {
        return Ok(Entered::Closed);
    }
    let entries = list(folder)?;
    if entries.iter().any(|entry| entry.name == ".git") {
        return Ok(Entered::Repository);
    }
    Ok(Entered::Listed(entries))
}

fn is_hidden(name: &OsStr, metadata: Option<&Metadata>) -> bool {
    name.as_bytes().starts_with(b".") || metadata.is_some_and(system::is_hidden)
}

fn list(folder: &Path) -> io::Result<Vec<Entry>> {
    folder::list(folder)?.collect()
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

pub fn results_folder(originals: &Path) -> io::Result<PathBuf> {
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

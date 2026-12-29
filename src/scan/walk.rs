use std::ffi::{OsStr, OsString};
use std::fs::{self, DirEntry};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::closed::ClosedFolders;
use super::{Contents, Extension, Kind, ScannedFile, Subfolders, Unread, read_file, system};
use crate::threads::map_together;

/// More make macOS slower, because they wait for each other.
const READS_AT_ONCE: usize = 4;
pub const RESULTS_SUFFIX: &str = " (converted)";
/// Stands in for the name of the disk at `/`, which has none.
const UNNAMED_DISK: &str = "Disk";

#[derive(Debug)]
pub struct ScannedFolder {
    /// How many folders that belong to an app, a disc, or a camcorder were left alone.
    pub closed_folders: usize,
    pub files: Vec<ScannedFile>,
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
        repositories: 0,
        path: folder,
        unreadable_files: Vec::new(),
        unreadable_folders: Vec::new(),
    };

    let mut found = Found::default();
    found.add(&list(&scanned.path)?);
    if subfolders == Subfolders::LeftOut {
        found.folders.clear();
    }
    while let Some(path) = found.folders.pop() {
        match enter(&path, disk, closed_folders) {
            Ok(Entered::Closed) => scanned.closed_folders += 1,
            Ok(Entered::LeftOut) => {}
            Ok(Entered::Listed(entries)) => found.add(&entries),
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
    let read = map_together(found.files, READS_AT_ONCE, read);
    for (path, file) in read.into_iter().flatten() {
        scanned.add(path, file);
    }
    Ok(scanned)
}

/// What the folders that were entered hold, before any file is opened.
#[derive(Default)]
struct Found {
    files: Vec<PathBuf>,
    /// Those still to be entered.
    folders: Vec<PathBuf>,
}

impl Found {
    fn add(&mut self, entries: &[DirEntry]) {
        for entry in entries {
            if entry.file_name().as_bytes().starts_with(b".") {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if !entry
                        .metadata()
                        .is_ok_and(|folder| system::is_hidden(&folder))
                    {
                        self.folders.push(entry.path());
                    }
                }
                Ok(kind) if kind.is_file() => self.files.push(entry.path()),
                _ => {}
            }
        }
    }
}

/// Gives nothing if it's hidden, or no longer a file.
fn read(path: PathBuf) -> Option<(PathBuf, io::Result<ScannedFile>)> {
    // Only now, because it may have gone to the cloud since its folder was listed.
    let file = match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() || system::is_hidden(&metadata) => return None,
        metadata => metadata.and_then(|metadata| read_file(path.clone(), &metadata)),
    };
    Some((path, file))
}

impl ScannedFolder {
    fn add(&mut self, path: PathBuf, file: io::Result<ScannedFile>) {
        match file {
            Ok(file) if file.contents == Contents::Unread(Unread::SeveralHardLinks) => {}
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

enum Entered {
    Closed,
    /// Another disk, or the results of an earlier run.
    LeftOut,
    Listed(Vec<DirEntry>),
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
    if entries.iter().any(|entry| entry.file_name() == ".git") {
        return Ok(Entered::Repository);
    }
    Ok(Entered::Listed(entries))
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

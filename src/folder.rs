use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Dir, FileType, Mode, OFlags};

#[derive(Debug)]
pub struct Entry {
    /// `Unknown` on a disk that doesn't list it.
    listed_type: FileType,
    pub name: OsString,
    pub path: PathBuf,
}

impl Entry {
    pub fn file_type(&self) -> io::Result<FileType> {
        match self.listed_type {
            FileType::Unknown => {
                let found = rustix::fs::lstat(&self.path)?;
                Ok(FileType::from_raw_mode(found.st_mode))
            }
            listed => Ok(listed),
        }
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        fs::symlink_metadata(&self.path)
    }
}

/// Lists a folder without the panic of `fs::read_dir` if its disk disappears before it's closed.
pub fn list(folder: &Path) -> io::Result<impl Iterator<Item = io::Result<Entry>>> {
    let flags = OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::RDONLY;
    let opened = rustix::fs::open(folder, flags, Mode::empty())?;
    let entries = Dir::new(opened)?.map(move |entry| {
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes()).to_owned();
        Ok(Entry {
            listed_type: entry.file_type(),
            path: folder.join(&name),
            name,
        })
    });
    Ok(entries.filter(|entry| {
        !entry
            .as_ref()
            .is_ok_and(|entry| entry.name == "." || entry.name == "..")
    }))
}

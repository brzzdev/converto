use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::AtFlags;
use rustix::io::Errno;

/// Tells a file or folder from every other, whichever way its path is written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    disk: u64,
    number: u64,
}

impl Identity {
    pub fn of(folder: &Path) -> io::Result<Self> {
        Ok(Self::from(&fs::metadata(folder)?))
    }

    pub fn is_at(self, path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            found => Ok(Self::from(&found?) == self),
        }
    }
}

impl From<&Metadata> for Identity {
    fn from(metadata: &Metadata) -> Self {
        Self {
            disk: metadata.dev(),
            number: metadata.ino(),
        }
    }
}

/// Whether a path that led through no links when it was found does now, or is one itself.
#[must_use]
pub fn goes_through_link(path: &Path) -> bool {
    let is_link = |path| fs::symlink_metadata(path).is_ok_and(|found| found.is_symlink());
    path.ancestors().any(is_link)
}

/// A folder whose path can come to lead to another one. A disk that's gone can leave behind the
/// empty folder it was mounted on.
#[derive(Debug)]
pub struct KnownFolder {
    /// Nothing if it couldn't be looked up, and then it never counts as there.
    identity: Option<Identity>,
    /// Keeps its number the same, which Linux makes up again on some disks, such as FAT, whenever it
    /// has forgotten a folder that nothing has open.
    open: Option<File>,
    path: PathBuf,
}

impl KnownFolder {
    #[must_use]
    pub fn new(path: &Path) -> Self {
        let open = File::open(path).ok();
        let metadata = match &open {
            Some(folder) => folder.metadata(),
            None => fs::metadata(path),
        };
        Self {
            identity: metadata.ok().as_ref().map(Identity::from),
            open,
            path: path.to_owned(),
        }
    }

    /// Gives nothing if no folder is there yet.
    #[must_use]
    pub fn find(path: &Path) -> Option<Self> {
        path.is_dir().then(|| Self::new(path))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn is_there(&self) -> bool {
        // A disk that went and came back can give the folder the same number, but what was locked or
        // open on it no longer is.
        self.identity
            .is_some_and(|known| Identity::of(&self.path).is_ok_and(|found| found == known))
            && self
                .open
                .as_ref()
                .is_none_or(|open| open.metadata().is_ok())
    }

    /// Whether something is in the folder itself, even if its path leads to another one by now.
    pub fn has(&self, name: &str) -> io::Result<bool> {
        let open = self
            .open
            .as_ref()
            .ok_or_else(|| io::Error::other("its folder couldn't be opened"))?;
        match rustix::fs::statat(open, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Fails if the path doesn't lead to the folder any more.
    pub fn check(&self) -> io::Result<()> {
        if self.is_there() {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "{} disappeared",
            self.path.display()
        )))
    }
}

use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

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

/// A folder whose path can come to lead to another one. A disk that's gone can leave behind the
/// empty folder it was mounted on.
#[derive(Debug)]
pub struct KnownFolder {
    /// Nothing if it couldn't be looked up, and then it never counts as there.
    identity: Option<Identity>,
    /// Keeps its number the same, which Linux makes up again on some disks, such as FAT, whenever it
    /// has forgotten a folder that nothing has open.
    _open: Option<File>,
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
            _open: open,
            path: path.to_owned(),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn is_there(&self) -> bool {
        self.identity
            .is_some_and(|known| Identity::of(&self.path).is_ok_and(|found| found == known))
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

use std::fs::{self, Metadata};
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
    #[must_use]
    pub fn of(folder: &Path) -> Option<Self> {
        fs::metadata(folder)
            .ok()
            .map(|metadata| Self::from(&metadata))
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
    identity: Option<Identity>,
    path: PathBuf,
}

impl KnownFolder {
    #[must_use]
    pub fn new(path: &Path) -> Self {
        Self {
            identity: Identity::of(path),
            path: path.to_owned(),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn is_there(&self) -> bool {
        self.identity.is_some() && self.identity == Identity::of(&self.path)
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

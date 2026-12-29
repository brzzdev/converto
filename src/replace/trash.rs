use std::io;
use std::path::{Path, PathBuf};

use super::{Opened, rename_without_overwriting};

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod system;

pub use system::SystemTrash;

/// Finds a Trash, and changes nothing.
pub trait FindTrash {
    /// Whether [`Trash::is_available`] would find or create one.
    fn could_be_available(&self, folder: &Path) -> bool;
}

pub trait Trash: Sync {
    /// Whether the disk a folder is on has a Trash that this user's files can go to.
    fn is_available(&self, folder: &Path) -> bool;

    /// Moves a file to the Trash of the disk it's on, and gives where it went. Never copies it.
    /// Calls [`Opened::check_movable`] at the last moment, in case another program has changed it.
    fn put(&self, original: &Opened) -> io::Result<PathBuf>;

    /// Moves a file out of the Trash. Fails if anything has taken its place.
    fn put_back(&self, trashed: &Path, original: &Path) -> io::Result<()> {
        rename_without_overwriting(trashed, original)
    }
}

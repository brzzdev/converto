use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::{Opened, rename_without_overwriting};
use crate::known_folder::Identity;

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod system;

pub use system::SystemTrash;

/// On a Mac, a user's Trash. On Linux, a folder at the top of a disk that has a Trash for each user.
const TRASH: &str = ".Trash";
/// What macOS names the folder at the top of a disk that has a Trash for each user.
const TRASHES: &str = ".Trashes";
/// What comes before the user's number in the name of a Trash that Linux creates at the top of a
/// disk.
const USER_TRASH_PREFIX: &str = ".Trash-";
/// Where Linux has a user's Trash in their home folder, unless they chose another place.
const HOME_TRASH: &str = ".local/share/Trash";

/// Finds a Trash, and changes nothing.
pub trait FindTrash {
    /// The Trash that a folder is, or is inside. The folder's path can't go through a link.
    fn around<'a>(&self, folder: &'a Path) -> Option<&'a Path>;

    /// Whether [`Trash::is_available`] would find or create one.
    fn could_be_available(&self, folder: &Path) -> bool;
}

pub trait Trash: Sync {
    /// The same as [`FindTrash::around`].
    fn around<'a>(&self, _folder: &'a Path) -> Option<&'a Path> {
        None
    }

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

/// Finds the Trash that a folder is, or is inside. Goes by the names that only a Trash has, whoever's
/// it is, and by where the user's own files go, which can have any name.
fn find_around(folder: &Path, own: impl IntoIterator<Item = PathBuf>) -> Option<&Path> {
    let own = own.into_iter().filter_map(|own| Identity::of(&own).ok());
    let own: Vec<_> = own.collect();
    let is_own = |folder| Identity::of(folder).is_ok_and(|found| own.contains(&found));
    folder
        .ancestors()
        .find(|ancestor| has_trash_name(ancestor) || is_own(ancestor))
}

fn has_trash_name(folder: &Path) -> bool {
    let Some(name) = folder.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let user = name.strip_prefix(USER_TRASH_PREFIX);
    let is_users = user.is_some_and(|user| user.parse::<u32>().is_ok());
    is_users || [TRASH, TRASHES].contains(&name) || folder.ends_with(HOME_TRASH)
}

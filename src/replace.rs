#[cfg(target_os = "macos")]
mod acl;

use std::fs::{self, DirBuilder, File, FileTimes, Permissions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustix::fs::{Access, CWD, RenameFlags, access, renameat_with};
use rustix::io::Errno;
use thiserror::Error;

use crate::check::Checked;
#[cfg(target_os = "macos")]
use acl::Acl;

const WORK_FOLDER_NAME: &str = ".converto";
const LOCK_NAME: &str = "lock";
const PRIVATE_FILE: u32 = 0o600;
const PRIVATE_FOLDER: u32 = 0o700;

#[derive(Debug, Error)]
pub enum WorkFolderError {
    #[error("another run is using {}, so wait for it to end", .0.display())]
    InUse(PathBuf),
    #[error("{} couldn't be created: {source}", path.display())]
    ParentNotCreated { path: PathBuf, source: io::Error },
    #[error("{} couldn't be used as a work folder: {source}", path.display())]
    Unusable { path: PathBuf, source: io::Error },
}

/// The hidden folder where results are built, which only one run can use at a time. Dropping it
/// removes it if it's empty, and its parent too if that was created with it.
#[derive(Debug)]
pub struct WorkFolder {
    files_named: AtomicUsize,
    /// Locked for as long as it's open.
    _lock: File,
    parent_is_new: bool,
    path: PathBuf,
}

impl WorkFolder {
    /// Creates a work folder, and the folder it goes in if that isn't there, with the permissions
    /// of the folder the originals are in.
    pub fn open(parent: &Path, originals: &Path) -> Result<Self, WorkFolderError> {
        let parent_is_new = create_folder_like(originals, parent).map_err(|source| {
            WorkFolderError::ParentNotCreated {
                path: parent.to_owned(),
                source,
            }
        })?;
        let path = parent.join(WORK_FOLDER_NAME);
        match lock(parent, &path) {
            Ok(lock) => Ok(Self {
                files_named: AtomicUsize::new(0),
                _lock: lock,
                parent_is_new,
                path,
            }),
            Err(error) => {
                if parent_is_new {
                    remove_if_empty(&path);
                    remove_if_empty(parent);
                }
                Err(error)
            }
        }
    }

    /// Creates an empty file for a result to be written to, which only its owner can read.
    pub fn create_unfinished(&self) -> io::Result<Unfinished> {
        self.create("")
    }

    pub fn create_unfinished_png(&self) -> io::Result<Unfinished> {
        self.create(".png")
    }

    fn create(&self, extension: &str) -> io::Result<Unfinished> {
        loop {
            let number = self.files_named.fetch_add(1, Ordering::Relaxed);
            let path = self
                .path
                .join(format!("{}-{number}{extension}", process::id()));
            match create_private_file(&path) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
                Ok(()) => {
                    let unfinished = Unfinished { path };
                    #[cfg(target_os = "macos")]
                    Acl::clear(unfinished.path())?;
                    return Ok(unfinished);
                }
            }
        }
    }
}

impl Drop for WorkFolder {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path.join(LOCK_NAME));
        remove_if_empty(&self.path);
        if let Some(parent) = self.path.parent().filter(|_| self.parent_is_new) {
            remove_if_empty(parent);
        }
    }
}

/// A file in the work folder, whose name is never used again. Dropping it deletes it, unless it
/// has been put in place.
#[derive(Debug)]
pub struct Unfinished {
    path: PathBuf,
}

impl Unfinished {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Moves a result to its destination, creating the folders above it. Fails if anything is already
/// there.
#[cfg(not(target_os = "macos"))]
pub fn put_in_place(checked: &Checked, original: &Path, destination: &Path) -> io::Result<()> {
    create_folders_above(original, destination)?;
    rename_without_overwriting(checked.result(), destination)
}

/// Moves a result to its destination, creating the folders above it. Fails if anything is already
/// there.
///
/// The original's ACL is copied only after the move, because it can forbid moving or deleting.
#[cfg(target_os = "macos")]
pub fn put_in_place(checked: &Checked, original: &Path, destination: &Path) -> io::Result<()> {
    let acl = Acl::read(&File::open(original)?)?;
    create_folders_above(original, destination)?;
    rename_without_overwriting(checked.result(), destination)?;
    let Some(acl) = acl else {
        return Ok(());
    };
    acl.write(destination).inspect_err(|_| {
        let _ = fs::remove_file(destination);
    })
}

fn rename_without_overwriting(result: &Path, destination: &Path) -> io::Result<()> {
    match renameat_with(CWD, result, CWD, destination, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(error) if is_unsupported(error) => rename_over_placeholder(result, destination),
        Err(error) => Err(error.into()),
    }
}

/// Copies the group, permissions, dates, and extended attributes, with the creation date on macOS.
pub fn copy_attributes(original: &Path, result: &Path) -> io::Result<()> {
    let original = File::open(original)?;
    let result = File::options().write(true).open(result)?;
    let metadata = original.metadata()?;

    copy_extended_attributes(&original, &result)?;
    set_group_and_mode(&result, metadata.gid(), metadata.mode())?;
    let times = FileTimes::new().set_modified(metadata.modified()?);
    #[cfg(target_os = "macos")]
    let times = std::os::macos::fs::FileTimesExt::set_created(times, metadata.created()?);
    result.set_times(times)
}

fn check_writable(folder: &Path) -> io::Result<()> {
    Ok(access(folder, Access::WRITE_OK | Access::EXEC_OK)?)
}

/// Creates the folders above a result, each with the permissions of the one above its original.
fn create_folders_above(original: &Path, result: &Path) -> io::Result<()> {
    let (Some(originals), Some(results)) = (original.parent(), result.parent()) else {
        return Ok(());
    };
    if results.is_dir() {
        return Ok(());
    }
    create_folders_above(originals, results)?;
    create_folder_like(originals, results).map(|_| ())
}

/// Creates a folder that only its original's readers can read, and gives whether it wasn't there.
fn create_folder_like(original: &Path, folder: &Path) -> io::Result<bool> {
    if folder.is_dir() {
        return Ok(false);
    }
    let original = fs::metadata(original)?;
    match DirBuilder::new().mode(PRIVATE_FOLDER).create(folder) {
        // Another conversion or run got there first.
        Err(error) if error.kind() == ErrorKind::AlreadyExists && folder.is_dir() => {
            return Ok(false);
        }
        other => other?,
    }
    File::open(folder)
        .and_then(|created| {
            set_group_and_mode(&created, original.gid(), original.mode() | PRIVATE_FOLDER)
        })
        .inspect_err(|_| remove_if_empty(folder))?;
    Ok(true)
}

fn set_group_and_mode(result: &File, group: u32, mode: u32) -> io::Result<()> {
    let has_group = result.metadata()?.gid() == group || fchown(result, None, Some(group)).is_ok();
    let mode = if has_group {
        mode
    } else {
        mode_for_another_group(mode)
    };
    result.set_permissions(Permissions::from_mode(mode))
}

/// Lets a group that the original isn't in do no more than everyone can.
fn mode_for_another_group(mode: u32) -> u32 {
    const GROUP: u32 = 0o070;
    const SET_GROUP: u32 = 0o2000;

    let everyone_as_group = (mode & 0o007) << 3;
    mode & !(GROUP | SET_GROUP) | (mode & everyone_as_group)
}

fn lock(parent: &Path, work_folder: &Path) -> Result<File, WorkFolderError> {
    let in_use = || WorkFolderError::InUse(work_folder.to_owned());
    let unusable = |source| WorkFolderError::Unusable {
        path: work_folder.to_owned(),
        source,
    };

    check_writable(parent)
        .and_then(|()| create_folder(work_folder))
        .map_err(unusable)?;
    let path = work_folder.join(LOCK_NAME);
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| match error.kind() {
            // The run that was using the folder removed it as it ended.
            ErrorKind::NotFound => in_use(),
            _ => unusable(error),
        })?;
    let locked = lock.metadata().map_err(unusable)?;
    if locked.len() > 0 {
        let source = io::Error::other(format!("its file “{LOCK_NAME}” isn't converto's"));
        return Err(unusable(source));
    }
    lock.try_lock().map_err(|error| match error {
        TryLockError::Error(error) => {
            // This disk has no locks, so no other run can be using the folder.
            let _ = fs::remove_file(&path);
            remove_if_empty(work_folder);
            unusable(error)
        }
        TryLockError::WouldBlock => in_use(),
    })?;

    // A run deletes the lock as it ends, and holding a deleted one keeps nobody out.
    match fs::metadata(&path) {
        Ok(current) if (current.dev(), current.ino()) == (locked.dev(), locked.ino()) => Ok(lock),
        _ => Err(in_use()),
    }
}

fn remove_if_empty(folder: &Path) {
    let _ = fs::remove_dir(folder);
}

fn create_folder(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(PRIVATE_FOLDER).create(path) {
        Err(error)
            if error.kind() == ErrorKind::AlreadyExists && fs::symlink_metadata(path)?.is_dir() =>
        {
            check_writable(path)
        }
        other => other,
    }
}

fn create_private_file(path: &Path) -> io::Result<()> {
    File::options()
        .create_new(true)
        .mode(PRIVATE_FILE)
        .write(true)
        .open(path)
        .map(drop)
}

fn is_unsupported(error: Errno) -> bool {
    [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&error)
}

/// For disks that can't refuse to overwrite, such as exFAT: creating a file can, and claims the
/// name. Another program can still replace the empty file just before the move, and lose its own.
/// Copying into it instead would avoid that, but a crash would leave a partial result in place.
fn rename_over_placeholder(result: &Path, destination: &Path) -> io::Result<()> {
    File::create_new(destination)?;
    fs::rename(result, destination).inspect_err(|_| {
        if fs::metadata(destination).is_ok_and(|placeholder| placeholder.len() == 0) {
            let _ = fs::remove_file(destination);
        }
    })
}

#[cfg(target_os = "linux")]
fn copy_extended_attributes(original: &File, result: &File) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use xattr::FileExt;

    const ACL: &str = "system.posix_acl_access";

    let names: Vec<_> = match original.list_xattr() {
        Err(error) if error.kind() == ErrorKind::Unsupported => return Ok(()),
        other => other?.collect(),
    };
    // A folder can give new files an ACL that the original doesn't have.
    if !names.iter().any(|name| name == ACL) && result.list_xattr()?.any(|name| name == ACL) {
        result.remove_xattr(ACL)?;
    }
    for name in names {
        // The system labels files by where they are, and refuses most changes to a label.
        if name.as_bytes().starts_with(b"security.") {
            continue;
        }
        let value = original.get_xattr(&name)?;
        // Setting some system attributes is refused even when nothing would change.
        if result.get_xattr(&name)? == value {
            continue;
        }
        if let Some(value) = value {
            result.set_xattr(&name, &value)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn copy_extended_attributes(original: &File, result: &File) -> io::Result<()> {
    use rustix::fs::{CopyfileFlags, copyfile_state_alloc, copyfile_state_free, fcopyfile};

    let state = copyfile_state_alloc()?;
    // SAFETY: `state` was allocated above, and is freed once, after its only use.
    let (copied, freed) = unsafe {
        (
            fcopyfile(original, result, state, CopyfileFlags::XATTR),
            copyfile_state_free(state),
        )
    };
    copied.and(freed).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_group_can_do_no_more_than_everyone() {
        for (original, result) in [
            (0o640, 0o600),
            (0o644, 0o644),
            (0o775, 0o755),
            (0o2770, 0o700),
        ] {
            assert_eq!(mode_for_another_group(original), result, "{original:o}");
        }
    }
}

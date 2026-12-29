#[cfg(target_os = "macos")]
mod acl;

use std::fs::{self, DirBuilder, File, FileTimes};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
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
const PRIVATE_FILE: u32 = 0o600;
const PRIVATE_FOLDER: u32 = 0o700;

#[derive(Debug, Error)]
#[error("{} couldn't be used as a work folder: {source}", path.display())]
pub struct WorkFolderError {
    path: PathBuf,
    source: io::Error,
}

/// The hidden folder where results are built. Dropping it removes it if it's empty.
#[derive(Debug)]
pub struct WorkFolder {
    files_named: AtomicUsize,
    path: PathBuf,
}

impl WorkFolder {
    pub fn open(parent: &Path) -> Result<Self, WorkFolderError> {
        let path = parent.join(WORK_FOLDER_NAME);
        match check_writable(parent).and_then(|()| create_folder(&path)) {
            Ok(()) => Ok(Self {
                files_named: AtomicUsize::new(0),
                path,
            }),
            Err(source) => Err(WorkFolderError { path, source }),
        }
    }

    /// Creates an empty file for a result to be written to, which only its owner can read.
    pub fn create_unfinished(&self) -> io::Result<Unfinished> {
        loop {
            let number = self.files_named.fetch_add(1, Ordering::Relaxed);
            let path = self.path.join(format!("{}-{number}", process::id()));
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
        // This fails if the folder holds anything, which this run didn't put there.
        let _ = fs::remove_dir(&self.path);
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

/// Moves a result to its destination, and fails if anything is already there.
#[cfg(not(target_os = "macos"))]
pub fn put_in_place(checked: &Checked, _: &Path, destination: &Path) -> io::Result<()> {
    rename_without_overwriting(checked.result(), destination)
}

/// Moves a result to its destination, and fails if anything is already there.
///
/// The original's ACL is copied only after the move, because it can forbid moving or deleting.
#[cfg(target_os = "macos")]
pub fn put_in_place(checked: &Checked, original: &Path, destination: &Path) -> io::Result<()> {
    let Some(acl) = Acl::read(&File::open(original)?)? else {
        return rename_without_overwriting(checked.result(), destination);
    };
    rename_without_overwriting(checked.result(), destination)?;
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

/// Copies permissions, dates, and extended attributes, with the creation date on macOS.
pub fn copy_attributes(original: &Path, result: &Path) -> io::Result<()> {
    let original = File::open(original)?;
    let result = File::options().write(true).open(result)?;
    let metadata = original.metadata()?;

    copy_extended_attributes(&original, &result)?;
    result.set_permissions(metadata.permissions())?;
    let times = FileTimes::new().set_modified(metadata.modified()?);
    #[cfg(target_os = "macos")]
    let times = std::os::macos::fs::FileTimesExt::set_created(times, metadata.created()?);
    result.set_times(times)
}

fn check_writable(folder: &Path) -> io::Result<()> {
    Ok(access(folder, Access::WRITE_OK | Access::EXEC_OK)?)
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

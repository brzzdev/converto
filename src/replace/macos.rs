use std::ffi::{CStr, OsStr, OsString};
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSFileManager, NSFileWriteUnknownError, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL,
};
use rustix::fs::statfs;
use rustix::process::getuid;

use super::{FindTrash, Opened, TRASHES, Trash, find_around};
use crate::exec::{Exec, Installed};
use crate::replace::check_writable;

/// macOS sometimes can't find the Trash's folder while another file is being moved there.
const TRIES: usize = 5;
/// How long to wait for another run that's using the Trash.
const PATIENCE: Duration = Duration::from_secs(10);

pub struct SystemTrash {
    commands: Arc<Installed>,
    /// Files of one run wait here for as long as it takes, so that only another run can hold them up.
    queue: Mutex<()>,
}

impl SystemTrash {
    /// Waits for its turn no longer than until `commands` are interrupted.
    #[must_use]
    pub fn new(commands: Arc<Installed>, _: Option<&Path>, _: Option<OsString>) -> Self {
        Self {
            commands,
            queue: Mutex::new(()),
        }
    }
}

impl FindTrash for SystemTrash {
    fn around<'a>(&self, folder: &'a Path) -> Option<&'a Path> {
        find_around(folder, find_trash(folder, IfMissing::Leave))
    }

    fn could_be_available(&self, folder: &Path) -> bool {
        find_trash(folder, IfMissing::Leave).is_some()
            || trash_could_be_created(folder).unwrap_or(false)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum IfMissing {
    Create,
    Leave,
}

/// Finds the Trash for whatever is in a folder.
fn find_trash(folder: &Path, if_missing: IfMissing) -> Option<PathBuf> {
    autoreleasepool(|_| {
        NSFileManager::defaultManager()
            .URLForDirectory_inDomain_appropriateForURL_create_error(
                NSSearchPathDirectory::TrashDirectory,
                NSSearchPathDomainMask::UserDomainMask,
                Some(&*NSURL::from_directory_path(folder)?),
                if_missing == IfMissing::Create,
            )
            .ok()?
            .to_file_path()
    })
}

/// Whether macOS could create a Trash on the disk a folder is on, which it does only on disks that
/// are connected to this Mac.
fn trash_could_be_created(folder: &Path) -> io::Result<bool> {
    let disk = statfs(folder)?;
    let is_local = disk.f_flags & libc::MNT_LOCAL.cast_unsigned() != 0;
    // SAFETY: the system ends it with a null.
    let top = unsafe { CStr::from_ptr(disk.f_mntonname.as_ptr()) };
    let trashes = Path::new(OsStr::from_bytes(top.to_bytes())).join(TRASHES);
    let mut places = [
        trashes.join(getuid().as_raw().to_string()),
        trashes.clone(),
        trashes.with_file_name(""),
    ]
    .into_iter();
    let nearest = places.find(|place| place.symlink_metadata().is_ok());
    let is_possible = nearest.is_some_and(|place| place.is_dir() && check_writable(&place).is_ok());
    Ok(is_local && is_possible)
}

impl Trash for SystemTrash {
    fn around<'a>(&self, folder: &'a Path) -> Option<&'a Path> {
        FindTrash::around(self, folder)
    }

    fn is_available(&self, folder: &Path) -> bool {
        // Until a disk's Trash is created, macOS says that the disk has none.
        find_trash(folder, IfMissing::Create).is_some()
    }

    fn put(&self, original: &Opened) -> io::Result<PathBuf> {
        autoreleasepool(|_| {
            let url = NSURL::from_file_path(original.path()).ok_or(ErrorKind::InvalidFilename)?;
            let mut trashed = None;
            let take_turn = || {
                let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                let shared = File::open(private_folder()?)?;
                Ok((queue, wait_for_other_runs(shared, &self.commands)?))
            };
            put_in_turn(original, take_turn, || {
                NSFileManager::defaultManager()
                    .trashItemAtURL_resultingItemURL_error(&url, Some(&mut trashed))
                    .map_err(|error| {
                        let message = error.localizedDescription().to_string();
                        Refusal {
                            error: io::Error::other(message.trim_end_matches('.').to_owned()),
                            may_pass: error.code() == NSFileWriteUnknownError,
                        }
                    })
            })?;
            trashed
                .and_then(|trashed| trashed.to_file_path())
                .ok_or_else(|| io::Error::other("macOS didn't say where it went"))
        })
    }
}

struct Refusal {
    error: io::Error,
    may_pass: bool,
}

/// Never moves another file that takes the original's place in the meantime.
fn put_in_turn<T>(
    original: &Opened,
    take_turn: impl FnOnce() -> io::Result<T>,
    mut put: impl FnMut() -> Result<(), Refusal>,
) -> io::Result<()> {
    let _turn = take_turn()?;
    let mut tries_left = TRIES;
    loop {
        original.check_movable()?;
        tries_left -= 1;
        match put() {
            Err(refusal) if refusal.may_pass && tries_left > 0 => {}
            other => return other.map_err(|refusal| refusal.error),
        }
    }
}

/// Waits until no other run is using the Trash. macOS names a trashed file after the time, and
/// overwrites one that another process trashed under the same name in the same millisecond.
fn wait_for_other_runs(shared: File, commands: &Installed) -> io::Result<File> {
    const PAUSE: Duration = Duration::from_millis(1);

    let deadline = Instant::now() + PATIENCE;
    loop {
        if commands.interruption().is_some() {
            return Err(io::Error::other("the run was interrupted"));
        }
        match shared.try_lock() {
            Ok(()) => return Ok(shared),
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(PAUSE),
            Err(TryLockError::WouldBlock) => {
                let message = "another run is still moving a file there, and may be paused";
                return Err(io::Error::new(ErrorKind::TimedOut, message));
            }
        }
    }
}

/// Finds a folder that macOS keeps for each user, whatever their environment says.
fn private_folder() -> io::Result<PathBuf> {
    let mut path = [0; libc::PATH_MAX as usize];
    // SAFETY: `path` can be written to for the length given, which includes the final zero.
    let length = unsafe { libc::confstr(libc::_CS_DARWIN_USER_DIR, path.as_mut_ptr(), path.len()) };
    if length == 0 || length > path.len() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `confstr` ends what it writes with a zero.
    let path = unsafe { CStr::from_ptr(path.as_ptr()) };
    Ok(OsStr::from_bytes(path.to_bytes()).into())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;

    use super::*;
    use crate::exec::Interruption;

    #[test]
    fn an_interrupted_run_neither_waits_for_its_turn_nor_takes_it() {
        let folder = tempfile::tempdir().unwrap();
        let open = || File::open(folder.path()).unwrap();
        let commands = Installed::default();
        commands.interrupt(Interruption::CtrlC);
        let start = Instant::now();

        assert!(wait_for_other_runs(open(), &commands).is_err());

        let other_run = open();
        other_run.lock().unwrap();
        assert!(wait_for_other_runs(open(), &commands).is_err());
        assert!(start.elapsed() < PATIENCE);
    }

    #[test]
    fn a_version_saved_or_linked_to_while_waiting_or_between_tries_is_never_moved() {
        let folder = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(folder.path()).unwrap();
        let photo = folder.join("photo.png");
        let other = folder.join("other");
        let save_beside_a_backup = || {
            fs::rename(&photo, &other).unwrap();
            fs::write(&photo, "the original").unwrap();
        };
        let save_in_place = || fs::write(&photo, "an edit").unwrap();
        let link = || fs::hard_link(&photo, &other).unwrap();

        for meanwhile in [&save_beside_a_backup as &dyn Fn(), &save_in_place, &link] {
            for (is_while_waiting, expected_tries) in [(true, 0), (false, 1)] {
                fs::write(&photo, "the original").unwrap();
                let original = Opened::new(&photo).unwrap();
                let tries = Cell::new(0);

                let moved = put_in_turn(
                    &original,
                    || {
                        if is_while_waiting {
                            meanwhile();
                        }
                        Ok(())
                    },
                    || {
                        tries.set(tries.get() + 1);
                        if tries.get() == 1 {
                            meanwhile();
                        }
                        Err(Refusal {
                            error: ErrorKind::Other.into(),
                            may_pass: true,
                        })
                    },
                );

                assert!(moved.is_err());
                assert_eq!(tries.get(), expected_tries);
                fs::remove_file(&photo).unwrap();
                let _ = fs::remove_file(&other);
            }
        }
    }
}

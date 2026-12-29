use std::path::Path;
use std::process::Command;
use std::time::Duration;

use thiserror::Error;

use crate::exec::{Ending, Exec};

/// How long even the smallest file can take.
const SHORTEST_LIMIT: Duration = Duration::from_mins(5);
/// How many bytes of a file have to arrive in each second beyond that.
const SLOWEST: u64 = 100_000;

#[derive(Debug, Error)]
pub enum NotDownloaded {
    #[error("it couldn't be downloaded: {0}")]
    Failed(String),
    #[error("it took too long to download")]
    TooSlow,
}

/// Downloads a file that's only in the cloud, or fails once it's taking far too long.
pub fn download(exec: &impl Exec, file: &Path, size: u64) -> Result<(), NotDownloaded> {
    let limit = SHORTEST_LIMIT + Duration::from_secs(size / SLOWEST);
    download_within(limit, exec, file)
}

fn download_within(limit: Duration, exec: &impl Exec, file: &Path) -> Result<(), NotDownloaded> {
    // Reading a file downloads it, but a read of converto's own couldn't be interrupted.
    let mut command = Command::new("/bin/cat");
    command.arg(file);
    #[cfg(target_os = "macos")]
    policy::let_download(&mut command);

    match exec.run_within(limit, command) {
        Err(error) => Err(NotDownloaded::Failed(error.to_string())),
        Ok(Ending::Failed { errors }) => {
            // `cat` puts its own name and the file's before the reason.
            let reason = errors.rsplit(": ").next().unwrap_or(&errors);
            Err(NotDownloaded::Failed(reason.to_owned()))
        }
        Ok(Ending::Finished { .. }) => Ok(()),
        // An interruption does this too, but then the file counts as not reached.
        Ok(Ending::Stopped) => Err(NotDownloaded::TooSlow),
    }
}

#[cfg(target_os = "macos")]
mod policy {
    use std::ffi::c_int;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    // From `sys/resource.h`.
    const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: c_int = 3;
    const IOPOL_SCOPE_PROCESS: c_int = 0;
    const IOPOL_MATERIALIZE_DATALESS_FILES_ON: c_int = 2;

    unsafe extern "C" {
        fn setiopolicy_np(kind: c_int, scope: c_int, policy: c_int) -> c_int;
    }

    /// Lets a command download what it reads, even where whatever started converto turned that off.
    pub fn let_download(command: &mut Command) {
        let turn_on = || {
            // SAFETY: it takes only numbers.
            unsafe {
                setiopolicy_np(
                    IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                    IOPOL_SCOPE_PROCESS,
                    IOPOL_MATERIALIZE_DATALESS_FILES_ON,
                );
            }
            // If it's refused, reading the file gives a better reason.
            Ok(())
        };
        // SAFETY: a single system call is safe between a fork and what it runs.
        unsafe { command.pre_exec(turn_on) };
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;
    use std::{fs, thread};

    use rustix::fs::{CWD, Mode, mkfifoat};

    use super::*;
    use crate::exec::{Installed, Interruption};

    const LONG_ENOUGH: Duration = Duration::from_mins(1);

    #[test]
    fn a_download_ends_with_the_file_or_a_reason() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("beach: day 1.jpg");
        let exec = Installed::default();

        let missing = download_within(LONG_ENOUGH, &exec, &file).unwrap_err();
        assert_eq!(
            missing.to_string(),
            "it couldn't be downloaded: No such file or directory"
        );
        fs::write(&file, "a photo").unwrap();
        download_within(LONG_ENOUGH, &exec, &file).unwrap();
    }

    #[test]
    fn a_download_that_never_ends_is_given_up_on_or_interrupted() {
        let folder = tempfile::tempdir().unwrap();
        // Reading a pipe that nothing writes to waits for ever.
        let pipe = folder.path().join("pipe");
        mkfifoat(CWD, &pipe, Mode::RUSR | Mode::WUSR).unwrap();
        let exec = Installed::default();

        let ended = download_within(Duration::from_millis(50), &exec, &pipe);
        assert!(matches!(ended, Err(NotDownloaded::TooSlow)), "{ended:?}");

        let started = Instant::now();
        thread::scope(|scope| {
            let ended = scope.spawn(|| download_within(LONG_ENOUGH, &exec, &pipe));
            // Its other end opens only once something reads it.
            let _writer = fs::File::options().write(true).open(&pipe);
            exec.interrupt(Interruption::CtrlC);
            assert!(ended.join().unwrap().is_err());
        });
        assert!(started.elapsed() < LONG_ENOUGH);
    }
}

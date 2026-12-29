use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use rustix::process::{Pid, Signal, kill_process, kill_process_group};

/// Kills its whole group, itself included, once its input closes, which any end of converto does.
const WATCH: &str = "read _; kill -KILL 0";

/// The process group that every command runs in, led by a watcher that kills it if converto dies.
/// Dropping it kills everything in it.
pub struct Group {
    #[cfg(target_os = "macos")]
    keep_awake: Option<Child>,
    /// Waited for only once the group is dropped, so that no other process can be given its ID.
    watcher: Child,
}

impl Group {
    pub fn start() -> io::Result<Self> {
        let watcher = Command::new("/bin/sh")
            .args(["-c", WATCH])
            // Bash would otherwise take options from it, and could then end without killing.
            .env_clear()
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            #[cfg(target_os = "macos")]
            keep_awake: None,
            watcher,
        })
    }

    pub fn spawn(&self, command: &mut Command) -> io::Result<Child> {
        command
            .process_group(self.id().as_raw_nonzero().get())
            .stdin(Stdio::null())
            .spawn()
    }

    pub fn kill(&self) {
        // Fails only if everything in it has already ended.
        let _ = kill_process_group(self.id(), Signal::KILL);
    }

    /// Pauses everything but the watcher, which could otherwise miss that converto has died.
    pub fn pause(&self) {
        let _ = kill_process_group(self.id(), Signal::STOP);
        let _ = kill_process(self.id(), Signal::CONT);
    }

    pub fn resume(&self) {
        let _ = kill_process_group(self.id(), Signal::CONT);
    }

    /// Keeps the Mac from sleeping through inactivity until `let_sleep`, or until converto ends.
    #[cfg(target_os = "macos")]
    pub fn keep_awake(&mut self) {
        if self.keep_awake.is_some() {
            return;
        }
        let mut command = Command::new("/usr/bin/caffeinate");
        command
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        self.keep_awake = self.spawn(&mut command).ok();
    }

    #[cfg(target_os = "macos")]
    pub fn let_sleep(&mut self) {
        if let Some(mut keep_awake) = self.keep_awake.take() {
            let _ = keep_awake.kill();
            let _ = keep_awake.wait();
        }
    }

    fn id(&self) -> Pid {
        Pid::from_child(&self.watcher)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
        #[cfg(target_os = "macos")]
        self.let_sleep();
        let _ = self.watcher.wait();
    }
}

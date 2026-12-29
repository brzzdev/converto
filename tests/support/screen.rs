use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{ioctl_tiocsctty, setsid};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize};

const LONGEST_WAIT: Duration = Duration::from_secs(60);

pub const DOWN: &str = "\x1b[B";
pub const ENTER: &str = "\r";
pub const LEFT: &str = "\x1b[D";
pub const CTRL_C: &str = "\x03";

/// A program running on a terminal of its own, killed if a test ends before it does.
pub struct Screen {
    child: Child,
    /// The program's end, held open so that nothing it wrote is lost when it ends.
    _inside: File,
    outside: File,
    parser: Arc<Mutex<vt100::Parser>>,
    reader: Option<JoinHandle<()>>,
}

impl Screen {
    pub fn start(mut command: Command, columns: u16) -> Self {
        const ROWS: u16 = 40;

        let outside = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        // Or the program would hold its own terminal open.
        fcntl_setfd(&outside, FdFlags::CLOEXEC).unwrap();
        grantpt(&outside).unwrap();
        unlockpt(&outside).unwrap();
        let name = ptsname(&outside, Vec::new()).unwrap();
        let inside = File::options()
            .read(true)
            .write(true)
            .open(Path::new(name.to_str().unwrap()))
            .unwrap();
        let size = Winsize {
            ws_col: columns,
            ws_row: ROWS,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&inside, size).unwrap();

        let stream = || OwnedFd::from(inside.try_clone().unwrap());
        command.stdin(stream()).stdout(stream()).stderr(stream());
        command.env("TERM", "xterm-256color").env_remove("NO_COLOR");
        // SAFETY: both only make system calls, which are allowed between a fork and an exec.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                Ok(ioctl_tiocsctty(std::io::stdin())?)
            });
        }
        let child = command.spawn().unwrap();
        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            ROWS.try_into().unwrap(),
            columns.try_into().unwrap(),
            0,
        )));
        let outside = File::from(outside);
        let reader = thread::spawn({
            let parser = Arc::clone(&parser);
            let mut output = outside.try_clone().unwrap();
            move || {
                let mut bytes = [0; 4096];
                while let Ok(length @ 1..) = output.read(&mut bytes) {
                    parser.lock().unwrap().process(&bytes[..length]);
                }
            }
        });
        Self {
            child,
            _inside: inside,
            outside,
            parser,
            reader: Some(reader),
        }
    }

    /// Everything on the screen, without the spaces at the end of each line.
    pub fn text(&self) -> String {
        self.parser.lock().unwrap().screen().contents()
    }

    pub fn wait_for(&self, text: &str) {
        let start = Instant::now();
        while !self.text().contains(text) {
            assert!(
                start.elapsed() < LONGEST_WAIT,
                "waited too long for {text:?} on:\n{}",
                self.text()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn press(&mut self, keys: &str) {
        self.outside.write_all(keys.as_bytes()).unwrap();
    }

    /// Whether typing is shown and goes through a line at a time, as shells expect.
    pub fn has_its_own_modes(&self) -> bool {
        let modes = tcgetattr(&self.outside).unwrap().local_modes;
        modes.contains(LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN)
    }

    pub fn end(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                start.elapsed() < LONGEST_WAIT,
                "it's still running, with this on its screen:\n{}",
                self.text()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        drop(self.reader.take());
    }
}

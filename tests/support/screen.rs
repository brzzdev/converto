use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Condvar, Mutex};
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
pub const UP: &str = "\x1b[A";
pub const CTRL_C: &str = "\x03";

/// A program running on a terminal of its own, killed if a test ends before it does.
pub struct Screen {
    child: Child,
    /// The program's end, held open until the program ends so that nothing it wrote is lost.
    inside: Option<File>,
    output: Arc<Output>,
    outside: File,
    reader: Option<JoinHandle<()>>,
}

struct Output {
    has_changed: Condvar,
    shown: Mutex<Shown>,
}

struct Shown {
    is_complete: bool,
    parser: vt100::Parser,
}

impl Screen {
    pub fn start(command: Command, columns: u16) -> Self {
        Self::start_in_window(command, columns, 40)
    }

    pub fn start_in_window(mut command: Command, columns: u16, rows: u16) -> Self {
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
            ws_row: rows,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&inside, size).unwrap();

        let stream = || OwnedFd::from(inside.try_clone().unwrap());
        command.stdin(stream()).stdout(stream()).stderr(stream());
        command.env("TERM", "xterm-256color").env_remove("NO_COLOR");
        // A shell script that starts the tests with `&` makes them ignore Ctrl+C.
        // SAFETY: these only make system calls, which are allowed between a fork and an exec.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                setsid()?;
                Ok(ioctl_tiocsctty(std::io::stdin())?)
            });
        }
        let child = command.spawn().unwrap();
        let output = Arc::new(Output {
            has_changed: Condvar::new(),
            shown: Mutex::new(Shown {
                is_complete: false,
                parser: vt100::Parser::new(
                    rows.try_into().unwrap(),
                    columns.try_into().unwrap(),
                    0,
                ),
            }),
        });
        let outside = File::from(outside);
        let reader = thread::spawn({
            let output = Arc::clone(&output);
            let mut outside = outside.try_clone().unwrap();
            move || {
                let mut bytes = [0; 4096];
                while let Ok(length @ 1..) = outside.read(&mut bytes) {
                    let mut shown = output.shown.lock().unwrap();
                    shown.parser.process(&bytes[..length]);
                    output.has_changed.notify_all();
                }
                output.shown.lock().unwrap().is_complete = true;
                output.has_changed.notify_all();
            }
        });
        Self {
            child,
            inside: Some(inside),
            output,
            outside,
            reader: Some(reader),
        }
    }

    /// Everything on the screen, without the spaces at the end of each line.
    pub fn text(&self) -> String {
        self.output.shown.lock().unwrap().text()
    }

    pub fn wait_for(&self, text: &str) {
        self.wait_until(text, |shown| shown.text().contains(text));
    }

    fn wait_until(&self, event: &str, has_happened: impl Fn(&Shown) -> bool) {
        let Output { has_changed, shown } = &*self.output;
        let shown = shown.lock().unwrap();
        let (shown, timeout) = has_changed
            .wait_timeout_while(shown, LONGEST_WAIT, |shown| !has_happened(shown))
            .unwrap();
        let shown = shown.text();
        assert!(
            !timeout.timed_out(),
            "waited too long for {event:?} on:\n{shown}"
        );
    }

    pub fn press(&mut self, keys: &str) {
        self.outside.write_all(keys.as_bytes()).unwrap();
    }

    /// Whether typing is shown and goes through a line at a time, as shells expect.
    pub fn has_its_own_modes(&self) -> bool {
        let modes = tcgetattr(&self.outside).unwrap().local_modes;
        modes.contains(LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN)
    }

    /// Waits for the program to end, and for everything it wrote to be on the screen.
    pub fn end(&mut self) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                drop(self.inside.take());
                self.wait_until("the last output", |shown| shown.is_complete);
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

impl Shown {
    fn text(&self) -> String {
        self.parser.screen().contents()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        drop(self.reader.take());
    }
}

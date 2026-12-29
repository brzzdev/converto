use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::num::NonZeroU16;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;

use rustix::fs::{OFlags, fcntl_setfl};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

const COLUMNS: NonZeroU16 = NonZeroU16::new(100).unwrap();
const ROWS: NonZeroU16 = NonZeroU16::new(30).unwrap();

#[derive(Default)]
struct Bells(usize);

impl vt100::Callbacks for Bells {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.0 += 1;
    }
}

/// A pseudo-terminal that shows what's written to it only once it's read.
pub struct Terminal {
    controller: File,
    /// Kept open, or the last output would be lost once a program ends.
    user: File,
    parser: vt100::Parser<Bells>,
}

impl Terminal {
    pub fn new() -> Self {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&controller).unwrap();
        unlockpt(&controller).unwrap();
        let name = ptsname(&controller, Vec::new()).unwrap();
        let open = |flags: OFlags| {
            File::options()
                .read(true)
                .write(true)
                .custom_flags((flags | OFlags::NOCTTY).bits().cast_signed())
                .open(OsStr::from_bytes(name.to_bytes()))
                .unwrap()
        };
        let user = open(OFlags::empty());
        let size = Winsize {
            ws_col: COLUMNS.get(),
            ws_row: ROWS.get(),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&user, size).unwrap();
        fcntl_setfl(&controller, OFlags::NONBLOCK).unwrap();
        Self {
            controller: controller.into(),
            parser: vt100::Parser::new_with_callbacks(ROWS, COLUMNS, 0, Bells::default()),
            user,
        }
    }

    pub fn user(&self) -> File {
        self.user.try_clone().unwrap()
    }

    /// Writes until nothing more fits, so that anything else that writes has to wait.
    pub fn fill(&self) {
        fcntl_setfl(&self.user, OFlags::NONBLOCK).unwrap();
        while (&self.user).write(b" ").is_ok() {}
        fcntl_setfl(&self.user, OFlags::empty()).unwrap();
    }

    /// Reads what has arrived.
    pub fn read(&mut self) {
        let mut bytes = [0; 4096];
        loop {
            match self.controller.read(&mut bytes) {
                Ok(0) => return,
                Ok(length) => self.parser.process(&bytes[..length]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) => panic!("{error}"),
            }
        }
    }

    pub fn screen(&mut self) -> String {
        self.read();
        self.parser.screen().contents()
    }

    pub fn bells(&self) -> usize {
        self.parser.callbacks().0
    }
}

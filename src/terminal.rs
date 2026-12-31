use std::ffi::OsStr;
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rustix::termios::tcgetwinsize;

mod clock;
mod keyboard;
pub mod text;

pub use clock::Clock;
pub use keyboard::{Key, Keyboard, Press, pauses, release, release_around, release_on_panic};

/// How long a terminal can take to show something before converto ends without it.
pub const LONGEST_WAIT: Duration = Duration::from_secs(1);

/// Whether lines on a stream can be drawn over, given the environment's `TERM`.
#[must_use]
pub fn can_draw_on(stream: &impl IsTerminal, term: Option<&OsStr>) -> bool {
    stream.is_terminal() && term.is_none_or(|term| term != "dumb")
}

/// Standard error, but gives up on a terminal that has stopped taking any output. What it was given
/// still shows if the terminal takes it before converto ends.
#[derive(Debug)]
pub struct ImpatientStderr;

impl Write for ImpatientStderr {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let length = bytes.len();
        let bytes = bytes.to_owned();
        let (written, is_written) = mpsc::channel();
        thread::spawn(move || {
            let _ = io::stderr().write_all(&bytes);
            let _ = written.send(());
        });
        let _ = is_written.recv_timeout(LONGEST_WAIT);
        Ok(length)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn say(line: &str) {
    let _ = ImpatientStderr.write_all(format!("{line}\n").as_bytes());
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    pub columns: usize,
    pub rows: usize,
}

impl Size {
    const UNKNOWN: Self = Self {
        columns: 80,
        rows: 24,
    };

    #[must_use]
    pub fn of(terminal: impl AsFd) -> Self {
        match tcgetwinsize(terminal) {
            Ok(size) if size.ws_col > 0 && size.ws_row > 0 => Self {
                columns: size.ws_col.into(),
                rows: size.ws_row.into(),
            },
            _ => Self::UNKNOWN,
        }
    }
}

/// Lines at the bottom of a terminal that are drawn again as they change. The cursor waits on an
/// empty line below them.
#[derive(Debug, Default)]
pub struct Region {
    pauses: usize,
    /// How wide each line is that's there now.
    widths: Vec<usize>,
}

impl Region {
    /// Draws lines over the ones that are there, without those at the top if not all of them fit.
    pub fn draw(
        &mut self,
        terminal: &mut impl Write,
        lines: &[String],
        size: Size,
    ) -> io::Result<()> {
        self.draw_around(terminal, lines, lines.len(), size)
    }

    /// As [`Self::draw`], but goes no further down than a line that has to stay in sight.
    pub fn draw_around(
        &mut self,
        terminal: &mut impl Write,
        lines: &[String],
        line: usize,
        size: Size,
    ) -> io::Result<()> {
        let most = size.rows.saturating_sub(1).max(1);
        let rows: Vec<_> = lines
            .iter()
            .map(|text| rows_for(text::width(text), size))
            .collect();
        let start = (lines.len() - count_fitting(rows.iter().rev(), most)).min(line);
        let count = count_fitting(rows[start..].iter(), most);
        self.write(terminal, &lines[start..start + count], size)
    }

    /// Draws every line over the ones that are there, and leaves them in the terminal's history.
    pub fn finish(
        &mut self,
        terminal: &mut impl Write,
        lines: &[String],
        size: Size,
    ) -> io::Result<()> {
        self.write(terminal, lines, size)?;
        self.leave();
        Ok(())
    }

    pub fn erase(&mut self, terminal: &mut impl Write, size: Size) -> io::Result<()> {
        if self.widths.is_empty() {
            return Ok(());
        }
        self.write(terminal, &[], size)
    }

    /// Leaves the lines as they are, so that the next ones go below them.
    pub fn leave(&mut self) {
        self.widths.clear();
    }

    /// Writes everything at once, so that nothing else can land partway.
    fn write(&mut self, terminal: &mut impl Write, lines: &[String], size: Size) -> io::Result<()> {
        // A shell has written below them since.
        if self.pauses != pauses() {
            self.pauses = pauses();
            self.leave();
        }
        let mut drawing = match self.rows(size) {
            0 => "\r".to_owned(),
            above => format!("\r\x1b[{above}A"),
        };
        for line in lines {
            // Clearing after a line that fills the last column would erase its last character.
            drawing += "\x1b[2K";
            drawing += line;
            drawing += "\x1b[0m\r\n";
        }
        drawing += "\x1b[J";
        self.widths = lines.iter().map(|line| text::width(line)).collect();
        terminal.write_all(drawing.as_bytes())?;
        terminal.flush()
    }

    /// How many rows the lines take up now. Terminals wrap them again as they get narrower.
    fn rows(&self, size: Size) -> usize {
        self.widths.iter().map(|&width| rows_for(width, size)).sum()
    }
}

/// Terminals wrap a line that's too wide.
fn rows_for(width: usize, size: Size) -> usize {
    width.div_ceil(size.columns).max(1)
}

/// How many lines, from the first, fit in some rows, given how many rows each takes up.
fn count_fitting<'a>(rows: impl Iterator<Item = &'a usize>, most: usize) -> usize {
    let taken = rows.scan(0, |taken, rows| {
        *taken += rows;
        Some(*taken)
    });
    taken.take_while(|taken| *taken <= most).count()
}

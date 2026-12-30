use std::io::{self, Stderr, Write};
use std::path::{Path, PathBuf};
use std::{fs, mem};

use super::asking::{Asking, Ended};
use super::command::command;
use super::page::Page;
use super::{Choices, Flags};
use crate::offer::{Choose, Offer};
use crate::replace::{LeftBehind, Repair, WaitingRepair};
use crate::report::{
    describe_found, describe_left_behind, describe_low_space, describe_repair, download_command,
};
use crate::run::RunError;
use crate::terminal::text::{Paint, Style};
use crate::terminal::{Region, Size};

/// Asks for whatever the flags leave open, one question at a time down the left of the terminal.
pub struct Conversation {
    flags: Flags,
    has_repairs: bool,
    has_started: bool,
    home: Option<PathBuf>,
    paint: Paint,
    /// What to print once no more repairs are being made. A terminal can stop taking output, and
    /// nothing can end converto partway through a repair.
    repairs: Vec<String>,
    screen: Stderr,
    /// Decides which images are tried for the estimates.
    seed: u64,
    target: PathBuf,
    /// Says what takes a while, until something else is printed.
    waiting: Region,
}

impl Choose for Conversation {
    fn flags(&self) -> Flags {
        self.flags
    }

    fn show_repairing(&mut self) {
        self.wait("Checking what an earlier run left unfinished");
    }

    fn show_searching(&mut self) {
        self.wait("Looking for images and videos");
    }

    fn show_repair(&mut self, repair: &Repair) {
        self.has_repairs = true;
        self.add_about_repairs(&describe_repair(repair), repair.waiting());
    }

    fn show_left_behind(&mut self, left: &LeftBehind) {
        self.add_about_repairs(&describe_left_behind(left), left.waiting());
    }

    fn choose(&mut self, offer: &Offer) -> Result<Option<Choices>, RunError> {
        self.print_repairs();
        let page = self.start();
        let mark = self.paint.paint(Style::Green, "◇");
        let found = if offer.found.is_empty() {
            "Found nothing to convert".to_owned()
        } else {
            describe_found(&offer.found)
        };
        let mut lines = page.node(&mark, &found, None);
        lines.push(page.rail());
        if let Some(low) = &offer.low_space {
            let mark = self.paint.paint(Style::Yellow, "▲");
            lines.extend(page.node(&mark, &describe_low_space(low), Some(Style::Yellow)));
            lines.push(page.rail());
        }
        self.print(&lines);

        offer.exec.leave_interruptions_to_run();
        let last_lines = |page: &Page, ended: &Result<Ended, RunError>| {
            let end = match ended {
                Ok(Ended::Answered {
                    was_asked: false, ..
                }) => return Vec::new(),
                Ok(Ended::Answered { .. }) | Err(_) => "",
                Ok(Ended::Interrupted) if self.has_repairs => "Nothing else was changed",
                Ok(Ended::Interrupted) => "Nothing was changed",
            };
            vec![page.end(end)]
        };
        let asking = Asking::new(offer, self.paint, self.seed).map_err(RunError::Terminal)?;
        let ended = asking.ask_all(self.flags, last_lines)?;
        let Ended::Answered { flags, was_asked } = ended else {
            return Ok(None);
        };
        if was_asked {
            let command = command(&self.target, flags, &offer.found);
            // It's one line however long it is, so that all of it can be copied.
            self.print(&[self.paint.paint(Style::Grey, &command), String::new()]);
        }
        Ok(Some(flags.settle()))
    }
}

impl Conversation {
    #[must_use]
    pub fn new(
        target: PathBuf,
        flags: Flags,
        home: Option<PathBuf>,
        paint: Paint,
        seed: u64,
    ) -> Self {
        Self {
            flags,
            has_repairs: false,
            has_started: false,
            home,
            paint,
            repairs: Vec::new(),
            screen: io::stderr(),
            seed,
            target,
            waiting: Region::default(),
        }
    }

    /// Prints the header if nothing has been printed yet.
    fn start(&mut self) -> Page {
        let page = Page::new(Size::of(&self.screen), self.paint);
        if !self.has_started {
            self.has_started = true;
            self.print(&self.header(page));
        }
        page
    }

    fn header(&self, page: Page) -> Vec<String> {
        // A target that a crash displaced is shown as it was given.
        let target = fs::canonicalize(&self.target);
        let target = target.as_ref().unwrap_or(&self.target);
        page.header(&in_home(target, self.home.as_deref()))
    }

    fn add_about_repairs(&mut self, text: &str, waiting: Option<&WaitingRepair>) {
        let page = Page::new(Size::of(&self.screen), self.paint);
        let mark = self.paint.paint(Style::Yellow, "◇");
        self.repairs.extend(page.node(&mark, text, None));
        self.repairs.push(page.rail());
        // On a line of its own, it can be copied whole.
        if let Some(command) = waiting.and_then(download_command) {
            let command = self.paint.paint(Style::Grey, &command);
            self.repairs.extend([command, page.rail()]);
        }
    }

    fn print_repairs(&mut self) {
        if self.repairs.is_empty() {
            return;
        }
        let repairs = mem::take(&mut self.repairs);
        self.start();
        self.print(&repairs);
    }

    fn wait(&mut self, text: &str) {
        self.print_repairs();
        let size = Size::of(&self.screen);
        let page = Page::new(size, self.paint);
        let mut lines = if self.has_started {
            Vec::new()
        } else {
            self.header(page)
        };
        lines.extend(page.wait(text));
        let _ = self.waiting.draw(&mut self.screen, &lines, size);
    }

    fn stop_waiting(&mut self) {
        let size = Size::of(&self.screen);
        let _ = self.waiting.erase(&mut self.screen, size);
    }

    fn print(&mut self, lines: &[String]) {
        self.stop_waiting();
        let text: String = lines.iter().flat_map(|line| [line, "\n"]).collect();
        // If the terminal is gone, reading a key says so.
        let _ = self.screen.write_all(text.as_bytes());
    }
}

impl Drop for Conversation {
    fn drop(&mut self) {
        self.print_repairs();
        self.stop_waiting();
    }
}

/// Shortens a path in the user's home folder.
fn in_home(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(inside) => Path::new("~").join(inside).display().to_string(),
        None => path.display().to_string(),
    }
}

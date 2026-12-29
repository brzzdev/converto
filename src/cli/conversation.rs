use std::fs;
use std::io::{self, Stderr, Write};
use std::path::{Path, PathBuf};

use super::asking::{Asking, Ended};
use super::command::command;
use super::page::Page;
use super::{Choices, Flags};
use crate::offer::{Choose, Offer};
use crate::replace::Repair;
use crate::report::{describe_found, describe_low_space, describe_repair};
use crate::run::RunError;
use crate::terminal::Size;
use crate::terminal::text::{Paint, Style};

/// Asks for whatever the flags leave open, one question at a time down the left of the terminal.
pub struct Conversation {
    flags: Flags,
    has_repairs: bool,
    has_started: bool,
    home: Option<PathBuf>,
    paint: Paint,
    screen: Stderr,
    target: PathBuf,
}

impl Choose for Conversation {
    fn flags(&self) -> Flags {
        self.flags
    }

    fn show_repairing(&mut self) {
        let page = self.start();
        let mark = self.paint.paint(Style::Grey, "◇");
        let text = "Checking what an earlier run left unfinished";
        let mut lines = page.node(&mark, text, Some(Style::Grey));
        lines.push(page.rail());
        self.print(&lines);
    }

    fn show_repair(&mut self, repair: &Repair) {
        let page = self.start();
        self.has_repairs = true;
        let mark = self.paint.paint(Style::Yellow, "◇");
        let mut lines = page.node(&mark, &describe_repair(repair), None);
        lines.push(page.rail());
        self.print(&lines);
    }

    fn choose(&mut self, offer: &Offer) -> Result<Option<Choices>, RunError> {
        let page = self.start();
        let mark = self.paint.paint(Style::Green, "◇");
        let mut lines = page.node(&mark, &describe_found(&offer.found), None);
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
        let asking = Asking::new(offer, self.paint).map_err(RunError::Terminal)?;
        let ended = asking.ask_all(self.flags, last_lines)?;
        let Ended::Answered { flags, was_asked } = ended else {
            return Ok(None);
        };
        if was_asked {
            let command = command(&self.target, flags);
            // It's one line however long it is, so that all of it can be copied.
            self.print(&[self.paint.paint(Style::Grey, &command), String::new()]);
        }
        Ok(Some(flags.settle()))
    }
}

impl Conversation {
    #[must_use]
    pub fn new(target: PathBuf, flags: Flags, home: Option<PathBuf>, paint: Paint) -> Self {
        Self {
            flags,
            has_repairs: false,
            has_started: false,
            home,
            paint,
            screen: io::stderr(),
            target,
        }
    }

    /// Prints the header if nothing has been printed yet.
    fn start(&mut self) -> Page {
        let page = Page::new(Size::of(&self.screen), self.paint);
        if !self.has_started {
            self.has_started = true;
            // A target that a crash displaced is shown as it was given.
            let target = fs::canonicalize(&self.target);
            let target = target.as_ref().unwrap_or(&self.target);
            let lines = page.header(&in_home(target, self.home.as_deref()));
            self.print(&lines);
        }
        page
    }

    fn print(&mut self, lines: &[String]) {
        let text: String = lines.iter().flat_map(|line| [line, "\n"]).collect();
        // If the terminal is gone, reading a key says so.
        let _ = self.screen.write_all(text.as_bytes());
    }
}

/// Shortens a path in the user's home folder.
fn in_home(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(inside) => Path::new("~").join(inside).display().to_string(),
        None => path.display().to_string(),
    }
}

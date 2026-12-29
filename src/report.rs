use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::Receiver;

use crate::convert::Outcome;
use crate::run::Event;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Totals {
    pub failed: usize,
}

/// Writes the summary of a run from its events.
pub fn summarise(events: Receiver<Event>, output: &mut impl Write) -> io::Result<Totals> {
    let mut totals = Totals::default();
    for Event::Ended { outcome, path } in events {
        if matches!(outcome, Outcome::Failed(_)) {
            totals.failed += 1;
        }
        writeln!(output, "{}", describe(&path, &outcome))?;
    }
    Ok(totals)
}

fn describe(path: &Path, outcome: &Outcome) -> String {
    let name = file_name(path);
    match outcome {
        Outcome::Converted {
            original_size,
            result,
            result_size,
        } => {
            let saved = original_size - result_size;
            format!(
                "{name} became “{}” beside it, which is {} smaller ({}%).\n\
                 The original is still there, so nothing is freed yet.",
                file_name(result),
                bytes(saved),
                u128::from(saved) * 100 / u128::from(*original_size),
            )
        }
        Outcome::Dropped => format!(
            "{name} was left as it was, because the result wasn't enough smaller.\nNothing saved."
        ),
        Outcome::Failed(failure) => {
            format!("{name} failed, and was left as it was: {failure}.\nNothing saved.")
        }
        Outcome::Skipped(reason) => format!("{name} was skipped: {reason}.\nNothing saved."),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Writes a size to three figures in decimal units, as Finder does.
fn bytes(size: u64) -> String {
    const UNITS: [(u64, &str); 4] = [
        (1_000_000_000_000, "TB"),
        (1_000_000_000, "GB"),
        (1_000_000, "MB"),
        (1_000, "kB"),
    ];
    let Some((unit, name)) = UNITS.into_iter().find(|&(unit, _)| size >= unit) else {
        return format!("{size} bytes");
    };
    let whole = size / unit;
    let tenth = size % unit * 10 / unit;
    if whole >= 100 {
        return format!("{whole} {name}");
    }
    format!("{whole}.{tenth} {name}")
}

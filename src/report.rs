use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use crate::convert::{Failure, OriginalPlace, Outcome, SideEffects};
use crate::exec::Interruption;
use crate::plan::SkipReason;
use crate::replace::{Displaced, ReplaceError};
use crate::run::{Event, FoundFolder};
use crate::scan::{Kind, UnreadableFolder};

const HIDDEN_DATA: &str = "a hidden data track, such as motion data";
const MKV: &str = "MKV, which QuickTime can't open";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Totals {
    pub failed: usize,
}

pub fn summarise(events: Receiver<Event>, output: &mut impl Write) -> io::Result<Totals> {
    let mut folder = None;
    let mut ended = Vec::new();
    let mut interruption = None;
    for event in events {
        match event {
            Event::Ended { outcome, path } => ended.push((path, outcome)),
            Event::FolderScanned(found) => folder = Some(found),
            Event::Interrupted(cause) => interruption = Some(cause),
        }
    }

    let totals = Totals {
        failed: ended
            .iter()
            .filter(|(_, outcome)| matches!(outcome, Outcome::Failed(_)))
            .count(),
    };
    if let Some(folder) = folder {
        let summary = FolderSummary::new(&folder, ended);
        summary.write(output)?;
        if summary.not_reached > 0 {
            writeln!(output, "{}", running_again(interruption, "folder"))?;
        }
        return Ok(totals);
    }
    for (path, outcome) in ended {
        writeln!(output, "{}", describe(&path, &outcome))?;
        if matches!(outcome, Outcome::NotReached) {
            writeln!(output, "{}", running_again(interruption, "file"))?;
        }
    }
    Ok(totals)
}

struct FolderSummary<'a> {
    became_mkv: usize,
    converted: usize,
    displaced: Vec<(PathBuf, Displaced)>,
    dropped: Vec<(u64, PathBuf)>,
    failed: Vec<(PathBuf, Failure)>,
    folder: &'a FoundFolder,
    lost_hidden_data: usize,
    not_reached: usize,
    original_size: u64,
    result_size: u64,
    skipped: BTreeMap<SkipReason, usize>,
    trashed_size: u64,
}

impl<'a> FolderSummary<'a> {
    fn new(folder: &'a FoundFolder, ended: Vec<(PathBuf, Outcome)>) -> Self {
        let mut summary = Self {
            became_mkv: 0,
            converted: 0,
            displaced: Vec::new(),
            dropped: Vec::new(),
            failed: Vec::new(),
            folder,
            lost_hidden_data: 0,
            not_reached: 0,
            original_size: 0,
            result_size: 0,
            skipped: BTreeMap::new(),
            trashed_size: 0,
        };
        for (path, outcome) in ended {
            match outcome {
                Outcome::Converted {
                    original_place,
                    original_size,
                    result_size,
                    side_effects,
                    ..
                } => {
                    summary.became_mkv += usize::from(side_effects.became_mkv);
                    if original_place == OriginalPlace::Trash {
                        summary.trashed_size += original_size;
                    }
                    summary.converted += 1;
                    summary.lost_hidden_data += usize::from(side_effects.lost_hidden_data);
                    summary.original_size += original_size;
                    summary.result_size += result_size;
                }
                Outcome::Dropped { original_size } => summary.dropped.push((original_size, path)),
                Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(displaced))) => {
                    summary.displaced.push((path, displaced));
                }
                Outcome::Failed(failure) => summary.failed.push((path, failure)),
                Outcome::NotReached => summary.not_reached += 1,
                Outcome::Skipped(reason) => *summary.skipped.entry(reason).or_default() += 1,
            }
        }
        summary
            .displaced
            .sort_by(|(one, _), (other, _)| one.cmp(other));
        summary.dropped.sort();
        summary
            .failed
            .sort_by(|(one, _), (other, _)| one.cmp(other));
        summary
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.dropped.is_empty() {
            writeln!(
                output,
                "Left as they were, because the results weren't enough smaller:"
            )?;
            for (size, path) in &self.dropped {
                writeln!(output, "  {} ({})", self.name(path), bytes(*size))?;
            }
            writeln!(output)?;
        }
        if !self.failed.is_empty() {
            writeln!(output, "Failed, and left as they were:")?;
            for (path, failure) in &self.failed {
                writeln!(output, "  {}: {failure}", self.name(path))?;
            }
            writeln!(output)?;
        }
        if !self.displaced.is_empty() {
            writeln!(output, "Failed, and no longer where they were:")?;
            for (path, displaced) in &self.displaced {
                writeln!(output, "  {}: {displaced}", self.name(path))?;
            }
            writeln!(output)?;
        }
        if !self.skipped.is_empty() {
            writeln!(output, "Skipped:")?;
            for (reason, count) in &self.skipped {
                writeln!(output, "  {count} because {reason}")?;
            }
            writeln!(output)?;
        }
        self.write_not_opened(output)?;
        if !self.folder.unreadable_folders.is_empty() {
            for UnreadableFolder { error, path } in &self.folder.unreadable_folders {
                writeln!(
                    output,
                    "The folder {} couldn't be read: {error}",
                    self.name(path)
                )?;
            }
            writeln!(output)?;
        }
        self.write_totals(output)
    }

    fn write_not_opened(&self, output: &mut impl Write) -> io::Result<()> {
        let FoundFolder {
            closed_folders,
            repositories,
            ..
        } = self.folder;
        if closed_folders + repositories == 0 {
            return Ok(());
        }
        writeln!(output, "Not opened:")?;
        match closed_folders {
            0 => {}
            1 => writeln!(
                output,
                "  1 folder that belongs to an app, a disc, or a camcorder"
            )?,
            count => writeln!(
                output,
                "  {count} folders that belong to an app, a disc, or a camcorder"
            )?,
        }
        match repositories {
            0 => {}
            1 => writeln!(output, "  1 Git repository")?,
            count => writeln!(output, "  {count} Git repositories")?,
        }
        writeln!(output)
    }

    fn write_totals(&self, output: &mut impl Write) -> io::Result<()> {
        let skipped: usize = self.skipped.values().sum();
        let failed = self.displaced.len() + self.failed.len();
        let tried = self.converted + self.dropped.len() + failed + self.not_reached;
        if tried + skipped == 0 {
            return writeln!(output, "No {} here.", self.kinds());
        }
        if tried == 0 {
            return writeln!(output, "There was nothing to convert. Nothing saved.");
        }

        if self.converted == 0 {
            writeln!(output, "Nothing saved.")?;
        } else if self.trashed_size > 0 {
            let advice = if self.displaced.is_empty() {
                emptying_frees(self.trashed_size)
            } else {
                format!(
                    "Before you empty the Trash to free {}, take out any originals of the files \
                     that failed.",
                    bytes(self.trashed_size)
                )
            };
            writeln!(
                output,
                "The results are {}.\n{advice}",
                smaller(self.original_size, self.result_size),
            )?;
        } else {
            writeln!(
                output,
                "The results are {}, in “{}”.\nThe originals are still there, so nothing is freed yet.",
                smaller(self.original_size, self.result_size),
                file_name(&self.folder.results),
            )?;
        }
        if self.lost_hidden_data > 0 {
            let videos = videos(self.lost_hidden_data);
            writeln!(output, "{videos} lost {HIDDEN_DATA}.")?;
        }
        if self.became_mkv > 0 {
            let videos = videos(self.became_mkv);
            writeln!(output, "{videos} became {MKV}.")?;
        }
        write!(
            output,
            "{} converted, {} left as they were, {failed} failed, {skipped} skipped",
            self.converted,
            self.dropped.len(),
        )?;
        if self.not_reached > 0 {
            write!(output, ", {} not reached", self.not_reached)?;
        }
        writeln!(output, ".")
    }

    fn kinds(&self) -> &'static str {
        let choices = self.folder.choices;
        match (choices.include(Kind::Image), choices.include(Kind::Video)) {
            (true, false) => "images",
            (false, true) => "videos",
            _ => "images or videos",
        }
    }

    fn name<'p>(&self, path: &'p Path) -> std::path::Display<'p> {
        path.strip_prefix(&self.folder.path)
            .unwrap_or(path)
            .display()
    }
}

/// Says how to finish an interrupted run, and what ended it if that wasn't Ctrl+C.
fn running_again(interruption: Option<Interruption>, target: &str) -> String {
    let again = format!("Run converto on this {target} again to do the rest.");
    let cause = match interruption {
        Some(Interruption::AskedToQuit) => "converto was asked to quit",
        Some(Interruption::TerminalClosed) => "the terminal was closed",
        Some(Interruption::CtrlC) | None => return again,
    };
    format!("Stopped early, because {cause}. {again}")
}

fn videos(count: usize) -> String {
    match count {
        1 => "1 video".to_owned(),
        _ => format!("{count} videos"),
    }
}

fn emptying_frees(trashed_size: u64) -> String {
    format!("Empty the Trash to free {}.", bytes(trashed_size))
}

fn smaller(original_size: u64, result_size: u64) -> String {
    let saved = original_size - result_size;
    format!(
        "{} smaller ({}%)",
        bytes(saved),
        u128::from(saved) * 100 / u128::from(original_size)
    )
}

fn describe(path: &Path, outcome: &Outcome) -> String {
    let name = file_name(path);
    match outcome {
        Outcome::Converted {
            original_place,
            original_size,
            result,
            result_size,
            side_effects:
                SideEffects {
                    became_mkv,
                    lost_hidden_data,
                },
        } => {
            let (beside, advice) = match original_place {
                OriginalPlace::Kept => (
                    " beside it",
                    "The original is still there, so nothing is freed yet.".to_owned(),
                ),
                OriginalPlace::Trash => ("", emptying_frees(*original_size)),
            };
            let mut lines = vec![format!(
                "{name} became “{}”{beside}, which is {}.",
                file_name(result),
                smaller(*original_size, *result_size),
            )];
            if *lost_hidden_data {
                lines.push(format!("It lost {HIDDEN_DATA}."));
            }
            if *became_mkv {
                lines.push(format!("It became {MKV}."));
            }
            lines.push(advice);
            lines.join("\n")
        }
        Outcome::Dropped { .. } => format!(
            "{name} was left as it was, because the result wasn't enough smaller.\nNothing saved."
        ),
        Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(displaced))) => {
            format!("{name} failed: {displaced}.\nNothing saved.")
        }
        Outcome::Failed(failure) => {
            format!("{name} failed, and was left as it was: {failure}.\nNothing saved.")
        }
        Outcome::NotReached => format!("{name} wasn't reached, and was left as it was."),
        Outcome::Skipped(reason) => format!("{name} was skipped: {reason}.\nNothing saved."),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Writes a size in decimal units, as Finder does.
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

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::sync::mpsc;

    use super::*;
    use crate::cli::{Choices, ImageFormat, Mode, Originals};
    use crate::scan::Subfolders;

    #[test]
    fn the_summary_of_a_folder_has_its_lists_first_and_its_totals_last() {
        let ended = |name: &str, outcome| Event::Ended {
            outcome,
            path: Path::new("/Holiday").join(name),
        };
        let converted = |original_size, result_size| Outcome::Converted {
            original_place: OriginalPlace::Kept,
            original_size,
            result: "/Holiday (converted)/a.jxl".into(),
            result_size,
            side_effects: SideEffects::default(),
        };
        let (events, received) = mpsc::channel();
        for event in [
            Event::FolderScanned(FoundFolder {
                choices: Choices {
                    images: Some(ImageFormat::Jxl),
                    mode: Mode::Fast,
                    originals: Originals::Keep,
                    subfolders: Subfolders::Included,
                    videos: None,
                },
                closed_folders: 1,
                path: "/Holiday".into(),
                repositories: 2,
                results: "/Holiday (converted)".into(),
                unreadable_folders: vec![UnreadableFolder {
                    error: ErrorKind::PermissionDenied.into(),
                    path: "/Holiday/private".into(),
                }],
            }),
            ended("a.png", converted(3000, 1000)),
            ended(
                "large.png",
                Outcome::Dropped {
                    original_size: 9000,
                },
            ),
            ended("b.png", Outcome::Skipped(SkipReason::Damaged)),
            ended(
                "broken.png",
                Outcome::Failed(Failure::File(ErrorKind::StorageFull.into())),
            ),
            ended("c.png", Outcome::Skipped(SkipReason::AlreadyConverted)),
            ended("June/small.png", Outcome::Dropped { original_size: 80 }),
            ended("d.png", Outcome::Skipped(SkipReason::AlreadyConverted)),
            ended("e.png", converted(5000, 1000)),
        ] {
            events.send(event).unwrap();
        }
        drop(events);

        let mut output = Vec::new();
        let totals = summarise(received, &mut output).unwrap();

        assert_eq!(totals.failed, 1);
        assert_eq!(
            str::from_utf8(&output).unwrap(),
            "\
Left as they were, because the results weren't enough smaller:
  June/small.png (80 bytes)
  large.png (9.0 kB)

Failed, and left as they were:
  broken.png: a file couldn't be read or written: no storage space

Skipped:
  2 because it's already converted
  1 because it's damaged

Not opened:
  1 folder that belongs to an app, a disc, or a camcorder
  2 Git repositories

The folder private couldn't be read: permission denied

The results are 6.0 kB smaller (75%), in “Holiday (converted)”.
The originals are still there, so nothing is freed yet.
2 converted, 2 left as they were, 1 failed, 3 skipped.
"
        );
    }
}

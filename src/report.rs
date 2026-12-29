use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use crate::cli::Choices;
use crate::convert::{Failure, OriginalPlace, Outcome, SideEffects};
use crate::exec::Interruption;
use crate::offer::{Found, LowSpace};
use crate::plan::SkipReason;
use crate::replace::{Displaced, LeftBehind, Repair, ReplaceError};
use crate::run::{Event, FoundFolder};
use crate::scan::{Kind, UnreadableFolder};
use crate::terminal::text::printable;

mod drawing;
mod listing;
mod progress;

pub use drawing::Canvas;
use drawing::Drawing;
pub use listing::{conclude, describe_notice, list};

const HIDDEN_DATA: &str = "a hidden data track, such as motion data";
const LOST_AT_THE_END: &str = "Its disk may have been disconnected just after that. Once it's back, check that nothing is missing.";
const MKV: &str = "MKV, which QuickTime can't open";
pub const REPAIRING: &str = "Checking what an earlier run left unfinished";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Totals {
    /// Includes any file that couldn't be repaired after a crash.
    pub failed: usize,
}

/// Writes each repair and warning to `notices` as it comes, then the summary of the run to
/// `output`. Shows how far the run has got on a canvas, or writes each failure to `notices` if
/// there's none.
pub fn summarise(
    events: &Receiver<Event>,
    output: &mut impl Write,
    notices: &mut impl Write,
    canvas: Option<Canvas>,
) -> io::Result<Totals> {
    let mut drawing = canvas.map(Drawing::new);
    let mut folder: Option<FoundFolder> = None;
    let mut ended = Vec::new();
    let mut interruption = None;
    let mut is_target_lost = false;
    let mut not_repaired = 0;
    let mut trash_need = TrashNeed::NotNeeded;
    let mut notice = |text: &str| {
        // Losing it is better than losing the summary.
        let _ = writeln!(notices, "{text}");
    };
    while let Some(event) = match &mut drawing {
        Some(drawing) => drawing.wait_for_event(events),
        None => events.recv().ok(),
    } {
        if let Some(drawing) = &mut drawing {
            drawing.follow(&event);
        }
        match event {
            Event::Ended { outcome, path } => {
                if let (None, Outcome::Failed(failure)) = (&drawing, &outcome) {
                    let folder = folder.as_ref().map(|folder| folder.path.as_path());
                    notice(&describe_failure(&path, folder, failure));
                }
                ended.push((path, outcome));
            }
            Event::FolderScanned(found) => folder = Some(found),
            Event::Interrupted {
                cause,
                is_target_lost: is_lost,
            } => {
                interruption = Some(cause);
                is_target_lost = is_lost;
            }
            Event::Planned { .. } | Event::Progressed { .. } | Event::Started { .. } => {}
            Event::Repaired(repair) => {
                not_repaired += usize::from(!repair.is_made());
                if repair.may_need_trash() {
                    trash_need = TrashNeed::ForFailedFiles;
                }
                notice(&describe_repair(&repair));
            }
            Event::Found(found) => notice(&format!("{}.", describe_found(&found))),
            Event::Repairing => notice(&format!("{REPAIRING}.")),
            Event::SpaceIsLow(low) => notice(&describe_low_space(&low)),
        }
    }

    if let Some(drawing) = &mut drawing {
        drawing.finish();
    }

    let totals = Totals {
        failed: ended
            .iter()
            .filter(|(_, outcome)| matches!(outcome, Outcome::Failed(_)))
            .count()
            + not_repaired,
    };
    if is_target_lost {
        trash_need = TrashNeed::UntilDiskIsBack;
    }
    if let Some(folder) = folder {
        let summary = FolderSummary::new(&folder, ended, trash_need);
        summary.write(output)?;
        if summary.has_nothing_left() && is_target_lost {
            writeln!(output, "{LOST_AT_THE_END}")?;
        } else if summary.not_reached > 0 || is_target_lost {
            writeln!(output, "{}", running_again(interruption, "folder"))?;
        }
        return Ok(totals);
    }
    for (path, outcome) in ended {
        writeln!(output, "{}", describe(&path, &outcome, trash_need))?;
        if matches!(outcome, Outcome::Converted { .. }) && is_target_lost {
            writeln!(output, "{LOST_AT_THE_END}")?;
        } else if matches!(outcome, Outcome::NotReached) || is_target_lost {
            writeln!(output, "{}", running_again(interruption, "file"))?;
        }
    }
    Ok(totals)
}

/// Whether the Trash may have the only good copy of an original.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum TrashNeed {
    NotNeeded,
    ForFailedFiles,
    /// The results can't be reached to see that they're all there.
    UntilDiskIsBack,
}

struct FolderSummary<'a> {
    became_mkv: usize,
    converted: usize,
    displaced: Vec<(PathBuf, Displaced)>,
    dropped: Vec<(u64, PathBuf)>,
    failed: Vec<(PathBuf, Failure)>,
    folder: &'a FoundFolder,
    lost_hidden_data: usize,
    no_room: Vec<PathBuf>,
    not_reached: usize,
    original_place: Option<OriginalPlace>,
    original_size: u64,
    result_size: u64,
    skipped: BTreeMap<SkipReason, usize>,
    trash_need: TrashNeed,
}

impl<'a> FolderSummary<'a> {
    fn new(folder: &'a FoundFolder, ended: Vec<(PathBuf, Outcome)>, trash_need: TrashNeed) -> Self {
        let mut summary = Self {
            became_mkv: 0,
            converted: 0,
            displaced: Vec::new(),
            dropped: Vec::new(),
            failed: Vec::new(),
            folder,
            lost_hidden_data: 0,
            no_room: Vec::new(),
            not_reached: 0,
            original_place: None,
            original_size: 0,
            result_size: 0,
            skipped: BTreeMap::new(),
            trash_need,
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
                    summary.original_place = Some(original_place);
                    summary.converted += 1;
                    summary.lost_hidden_data += usize::from(side_effects.lost_hidden_data);
                    summary.original_size += original_size;
                    summary.result_size += result_size;
                }
                Outcome::Dropped { original_size } => summary.dropped.push((original_size, path)),
                Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(displaced))) => {
                    summary.trash_need = summary.trash_need.max(TrashNeed::ForFailedFiles);
                    summary.displaced.push((path, displaced));
                }
                Outcome::Failed(failure) => summary.failed.push((path, failure)),
                Outcome::NotReached => summary.not_reached += 1,
                Outcome::Skipped(SkipReason::NoRoom) => summary.no_room.push(path),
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
        summary.no_room.sort();
        summary
    }

    fn has_nothing_left(&self) -> bool {
        self.not_reached == 0 && self.displaced.is_empty() && self.failed.is_empty()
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
            writeln!(output, "Failed, and need sorting out:")?;
            for (path, displaced) in &self.displaced {
                writeln!(output, "  {}: {displaced}", self.name(path))?;
            }
            writeln!(output)?;
        }
        if !self.no_room.is_empty() {
            writeln!(output, "Skipped, because there wasn't enough free space:")?;
            for path in &self.no_room {
                writeln!(output, "  {}", self.name(path))?;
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
        write_not_opened(self.folder, output)?;
        write_unreadable_folders(self.folder, output)?;
        self.write_totals(output)
    }

    fn write_totals(&self, output: &mut impl Write) -> io::Result<()> {
        let skipped = self.no_room.len() + self.skipped.values().sum::<usize>();
        let failed = self.displaced.len() + self.failed.len();
        let tried = self.converted + self.dropped.len() + failed + self.not_reached;
        if tried + skipped == 0 {
            return writeln!(output, "No {} here.", kinds(self.folder.choices));
        }
        if tried + self.no_room.len() == 0 {
            return writeln!(output, "There was nothing to convert. Nothing saved.");
        }

        let smaller = || smaller(self.original_size, self.result_size);
        match self.original_place {
            None => writeln!(output, "Nothing saved.")?,
            Some(OriginalPlace::Deleted) => {
                writeln!(output, "The results are {}.\n{DELETED}", smaller())?;
            }
            Some(OriginalPlace::Kept) => writeln!(
                output,
                "The results are {}, in “{}”.\nThe originals are still there, so nothing is freed yet.",
                smaller(),
                file_name(&self.folder.results),
            )?,
            Some(OriginalPlace::Trash) => writeln!(
                output,
                "The results are {}.\n{}",
                smaller(),
                emptying_frees(self.original_size, self.trash_need),
            )?,
        }
        if self.lost_hidden_data > 0 {
            let videos = files(self.lost_hidden_data, "video");
            writeln!(output, "{videos} lost {HIDDEN_DATA}.")?;
        }
        if self.became_mkv > 0 {
            let videos = files(self.became_mkv, "video");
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

    fn name<'p>(&self, path: &'p Path) -> std::path::Display<'p> {
        name_in(&self.folder.path, path)
    }
}

/// Counts what a run left alone on purpose.
fn write_not_opened(folder: &FoundFolder, output: &mut impl Write) -> io::Result<()> {
    let FoundFolder {
        closed_folders,
        repositories,
        ..
    } = folder;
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

fn write_unreadable_folders(folder: &FoundFolder, output: &mut impl Write) -> io::Result<()> {
    if folder.unreadable_folders.is_empty() {
        return Ok(());
    }
    for UnreadableFolder { error, path } in &folder.unreadable_folders {
        let name = printable(&name_in(&folder.path, path).to_string());
        writeln!(output, "The folder {name} couldn't be read: {error}")?;
    }
    writeln!(output)
}

fn kinds(choices: Choices) -> &'static str {
    match (choices.include(Kind::Image), choices.include(Kind::Video)) {
        (true, false) => "images",
        (false, true) => "videos",
        _ => "images or videos",
    }
}

fn name_in<'p>(folder: &Path, path: &'p Path) -> std::path::Display<'p> {
    path.strip_prefix(folder).unwrap_or(path).display()
}

fn describe_failure(path: &Path, folder: Option<&Path>, failure: &Failure) -> String {
    let name = match folder {
        Some(folder) => name_in(folder, path).to_string(),
        None => file_name(path),
    };
    printable(&format!("{name} failed: {failure}"))
}

const DELETED: &str = "That space is free now.";

/// Says how to finish an interrupted run, and what ended it if that wasn't Ctrl+C.
fn running_again(interruption: Option<Interruption>, target: &str) -> String {
    let again = format!("Run converto on this {target} again to do the rest.");
    let cause = match interruption {
        Some(Interruption::AskedToQuit) => "converto was asked to quit",
        Some(Interruption::TargetLost) => {
            &format!("the {target} disappeared. If its disk was disconnected, connect it")
        }
        Some(Interruption::TerminalClosed) => "the terminal was closed",
        Some(Interruption::CtrlC) | None => return again,
    };
    format!("Stopped early, because {cause}. {again}")
}

fn emptying_frees(trashed_size: u64, trash_need: TrashNeed) -> String {
    let size = bytes(trashed_size);
    match trash_need {
        TrashNeed::NotNeeded => format!("Empty the Trash to free {size}."),
        TrashNeed::ForFailedFiles => format!(
            "Before you empty the Trash to free {size}, take out any originals of the files that \
             failed or couldn't be repaired."
        ),
        TrashNeed::UntilDiskIsBack => format!(
            "Don't empty the Trash until the disk is back and every result is there. Before you \
             empty it to free {size}, take out any originals of the files that failed or couldn't \
             be repaired."
        ),
    }
}

fn smaller(original_size: u64, result_size: u64) -> String {
    let saved = original_size - result_size;
    format!(
        "{} smaller ({}%)",
        bytes(saved),
        u128::from(saved) * 100 / u128::from(original_size)
    )
}

fn describe(path: &Path, outcome: &Outcome, trash_need: TrashNeed) -> String {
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
                OriginalPlace::Deleted => ("", DELETED.to_owned()),
                OriginalPlace::Kept => (
                    " beside it",
                    "The original is still there, so nothing is freed yet.".to_owned(),
                ),
                OriginalPlace::Trash => ("", emptying_frees(*original_size, trash_need)),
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

const fn looking_in_trash(may_be_in_trash: bool) -> &'static str {
    if may_be_in_trash {
        " The original may be in the Trash if its disk has one, so look there before you empty it."
    } else {
        ""
    }
}

/// Says what a run would repair first.
#[must_use]
pub fn describe_left_behind(left: &LeftBehind) -> String {
    printable(&match left {
        LeftBehind::Original {
            can_be_repaired: true,
            path,
        } => format!(
            "An earlier run ended while replacing {}. A real run would try to repair that before \
             anything else, which could change what it finds.",
            path.display()
        ),
        LeftBehind::Original {
            can_be_repaired: false,
            path,
        } => format!(
            "An earlier run ended while replacing {}, and a real run may not be able to repair \
             that.",
            path.display()
        ),
        LeftBehind::UnusableWorkFolder(work_folder) => format!(
            "An earlier run left something in {}, and a real run couldn't repair that.",
            work_folder.display()
        ),
        LeftBehind::WorkFolder(work_folder) => format!(
            "An earlier run left something in {}. A real run would clear what it can of that \
             before anything else.",
            work_folder.display()
        ),
    })
}

pub fn describe_repair(repair: &Repair) -> String {
    match repair {
        Repair::Cleared { work_folder } => format!(
            "Cleared unfinished results that an earlier run left in {}.",
            work_folder.display()
        ),
        Repair::ListedTwice {
            may_be_in_trash,
            original,
            places: [waiting, place],
        } => format!(
            "An earlier run ended while replacing {}, which couldn't be repaired: its disk lists \
             one file as both {} and {}, so deleting either could damage the other. Check the disk \
             for errors before you delete either of them.{}",
            original.display(),
            waiting.display(),
            place.display(),
            looking_in_trash(*may_be_in_trash)
        ),
        Repair::NotMade {
            kept,
            may_be_in_trash,
            original,
            reason,
            result,
        } => {
            let kept: Vec<_> = kept.iter().map(|path| path.display().to_string()).collect();
            let kept = kept.join(" and ");
            let result = result.as_ref().map_or_else(String::new, |result| {
                format!(
                    " Its result may already be in place, as {}.",
                    result.display()
                )
            });
            let problem = original.as_ref().map_or_else(
                || "What an earlier run left".to_owned(),
                |original| {
                    format!(
                        "An earlier run ended while replacing {}, which",
                        original.display()
                    )
                },
            );
            format!(
                "{problem} couldn't be repaired: {reason}. What's left is still {kept}.{result} \
                 Move out what you need of that, then delete the rest from the work folder.{}",
                looking_in_trash(*may_be_in_trash)
            )
        }
        Repair::OriginalDeleted { original, result } => format!(
            "Repaired {}: its result is in place as “{}”, so the original was deleted.",
            original.display(),
            file_name(result)
        ),
        Repair::OriginalPutBack { original } => {
            format!(
                "Repaired {}: the original was put back.",
                original.display()
            )
        }
        Repair::ResultDiscarded { original } => format!(
            "Repaired {}: the original is in place, so its unused result was deleted.",
            original.display()
        ),
        Repair::ResultPutInPlace { original, result } => format!(
            "Repaired {}: its result was put in place as “{}”.",
            original.display(),
            file_name(result)
        ),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Says what was found, by the kinds that there are any of.
#[must_use]
pub fn describe_found(found: &Found) -> String {
    let kinds = [(found.images, "image"), (found.videos, "video")];
    let described: Vec<_> = kinds
        .into_iter()
        .filter(|(tally, _)| tally.files > 0)
        .map(|(tally, name)| format!("{} ({})", files(tally.files, name), bytes(tally.bytes)))
        .collect();
    format!("Found {}", described.join(" and "))
}

#[must_use]
pub fn describe_low_space(low: &LowSpace) -> String {
    format!(
        "Space is low: the originals take up {}, but only {} is free. Any that don't fit will be \
         skipped.",
        bytes(low.originals),
        bytes(low.free),
    )
}

/// Counts some files, such as `12,480 images`.
#[must_use]
pub fn files(count: usize, name: &str) -> String {
    let digits = count.to_string();
    let first = digits.len() % 3;
    let mut grouped = digits[..first].to_owned();
    for start in (first..digits.len()).step_by(3) {
        if start > 0 {
            grouped += ",";
        }
        grouped += &digits[start..start + 3];
    }
    let plural = if count == 1 { "" } else { "s" };
    format!("{grouped} {name}{plural}")
}

/// Writes a size in decimal units, as Finder does.
#[must_use]
pub fn bytes(size: u64) -> String {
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
            ended("huge.png", Outcome::Skipped(SkipReason::NoRoom)),
            ended("e.png", converted(5000, 1000)),
        ] {
            events.send(event).unwrap();
        }
        drop(events);

        let mut output = Vec::new();
        let totals = summarise(&received, &mut output, &mut Vec::new(), None).unwrap();

        assert_eq!(totals.failed, 1);
        assert_eq!(
            str::from_utf8(&output).unwrap(),
            "\
Left as they were, because the results weren't enough smaller:
  June/small.png (80 bytes)
  large.png (9.0 kB)

Failed, and left as they were:
  broken.png: a file couldn't be read or written: no storage space

Skipped, because there wasn't enough free space:
  huge.png

Skipped:
  2 because it's already converted
  1 because it's damaged

Not opened:
  1 folder that belongs to an app, a disc, or a camcorder
  2 Git repositories

The folder private couldn't be read: permission denied

The results are 6.0 kB smaller (75%), in “Holiday (converted)”.
The originals are still there, so nothing is freed yet.
2 converted, 2 left as they were, 1 failed, 4 skipped.
"
        );
    }

    #[test]
    fn the_trash_is_not_to_be_emptied_while_the_results_are_out_of_reach() {
        let (events, received) = mpsc::channel();
        for event in [
            Event::Ended {
                outcome: Outcome::Converted {
                    original_place: OriginalPlace::Trash,
                    original_size: 3000,
                    result: "/Holiday/a.jxl".into(),
                    result_size: 1000,
                    side_effects: SideEffects::default(),
                },
                path: "/Holiday/a.png".into(),
            },
            Event::Interrupted {
                cause: Interruption::CtrlC,
                is_target_lost: true,
            },
        ] {
            events.send(event).unwrap();
        }
        drop(events);

        let mut output = Vec::new();
        summarise(&received, &mut output, &mut Vec::new(), None).unwrap();

        let output = str::from_utf8(&output).unwrap();
        assert!(
            output.contains("Don't empty the Trash until the disk is back"),
            "{output}"
        );
    }
}

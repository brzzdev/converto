use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use crate::cli::Choices;
use crate::convert::{Failure, Outcome};
use crate::exec::Interruption;
use crate::offer::{Found, LowSpace};
use crate::replace::{LeftBehind, Repair};
use crate::run::{Event, FoundFolder};
use crate::scan::{Kind, UnreadableFolder};
use crate::terminal::Clock;
use crate::terminal::text::printable;

mod drawing;
mod listing;
mod page;
mod progress;
mod summary;

pub use drawing::Canvas;
use drawing::Drawing;
pub use listing::{conclude, describe_notice, list};
pub use page::Look;
use summary::FinishedRun;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Totals {
    /// Includes any file that couldn't be repaired after a crash.
    pub failed: usize,
}

/// Writes each repair and warning to `notices` as it comes, then the summary of the run to
/// `output`. Shows how far the run has got on a canvas, or writes each failure to `notices` if
/// there's none. The summary's look is chosen once the run is over, because a terminal may change
/// its size.
pub fn summarise(
    events: &Receiver<Event>,
    output: &mut impl Write,
    notices: &mut impl Write,
    canvas: Option<Canvas>,
    look: impl FnOnce() -> Look,
) -> io::Result<Totals> {
    let mut drawing = canvas.map(Drawing::new);
    let mut folder: Option<FoundFolder> = None;
    let mut ended = Vec::new();
    let mut interruption = None;
    let mut is_target_lost = false;
    let mut not_repaired = 0;
    let mut is_trash_needed = false;
    let mut clock = None;
    let mut notice = |text: &str| {
        // Losing it is better than losing the summary.
        let _ = notices.write_all(format!("{text}\n").as_bytes());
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
            Event::Interrupted(cause) => interruption = Some(cause),
            Event::Planned { .. } => clock = Some(Clock::start()),
            Event::Progressed { .. } | Event::Started { .. } => {}
            Event::Repaired(repair) => {
                not_repaired += usize::from(!repair.is_made());
                if repair.may_need_trash() {
                    trash_need = TrashNeed::ForFailedFiles;
                }
                notice(&describe_repair(&repair));
            }
            Event::Found(found) => notice(&format!("{}.", describe_found(&found))),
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
    let target_folder = match &folder {
        Some(folder) => Some(folder.path.as_path()),
        None => ended.first().and_then(|(path, _)| path.parent()),
    };
    // It may have disappeared after another interruption, or too late for the run to notice.
    let is_lost = |folder: &&Path| {
        interruption == Some(Interruption::TargetLost) || matches!(folder.try_exists(), Ok(false))
    };
    let lost_folder = target_folder.filter(is_lost).map(Path::to_owned);
    let run = FinishedRun {
        ended,
        folder,
        interruption,
        is_trash_needed,
        lost_folder,
        time_taken: clock.map(|clock| clock.elapsed()),
    };
    for line in run.summary(look()) {
        writeln!(output, "{line}")?;
    }
    Ok(totals)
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

/// Writes a number with a comma between its thousands.
fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// Writes a length of time in its one or two largest units.
fn length_of_time(time: Duration) -> String {
    let seconds = time.as_secs();
    let minutes = (seconds + 30) / 60;
    let hours = (minutes + 30) / 60;
    if seconds < 60 {
        format!("{} s", seconds.max(1))
    } else if minutes < 60 {
        format!("{minutes} min")
    } else if minutes < 24 * 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        let days = hours / 24;
        let unit = if days == 1 { "day" } else { "days" };
        format!("{days} {unit} {} h", hours % 24)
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

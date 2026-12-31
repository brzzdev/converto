use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use crate::cli::{Choices, VideoFormat, quoted};
use crate::convert::{Failure, Outcome};
use crate::exec::{Interruption, Watched};
use crate::memory::LowMemory;
use crate::offer::{Found, LowSpace, Tally};
use crate::replace::{InTrash, LeftBehind, Repair, WaitingRepair, WaitsFor};
use crate::run::{Event, FoundFolder, NameKept};
use crate::scan::{Format, Kind, Location};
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
use summary::{FinishedRun, TrashRisk};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Totals {
    /// Includes any file that couldn't be repaired after a crash, or renamed because of an error.
    pub failed: usize,
    /// Whether the target or the folder for its results is gone, even if every file had ended by then.
    pub has_lost_folder: bool,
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
    let mut location: Option<Location> = None;
    let mut misnamed = BTreeMap::new();
    let mut not_repaired = 0;
    let mut renames = BTreeMap::new();
    let mut trash_risk = TrashRisk::default();
    let mut clock = None;
    let mut notice = |text: &str| {
        // Losing it is better than losing the summary.
        let _ = notices.write_all(format!("{}\n", printable(text)).as_bytes());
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
            Event::Finished(known) => location = Some(known),
            Event::FolderScanned(found) => folder = Some(found),
            Event::Interrupted(cause) => interruption = Some(cause),
            Event::Misnamed(file) => {
                misnamed.extend(file.misnamed_format().map(|format| (file.path, format)));
            }
            Event::Planned { .. } => clock = Some(Clock::start()),
            Event::Progressed { .. } | Event::Started { .. } => {}
            Event::Renamed { path, renamed } => drop(renames.insert(path, renamed)),
            Event::Repaired(repair) => {
                not_repaired += usize::from(!repair.is_made());
                match repair.in_trash() {
                    InTrash::Nothing => {}
                    InTrash::OnlyGoodCopy => trash_risk.may_have_only_copy = true,
                    InTrash::SameFile => trash_risk.may_share_original = true,
                }
                notice(&on_one_line(describe_repair(&repair), repair.waiting()));
            }
            Event::Found(found) => notice(&format!("{}.", describe_found(&found))),
            Event::MemoryIsLow(low) => notice(&describe_low_memory(&low)),
            Event::SpaceIsLow(low) => notice(&describe_low_space(&low)),
        }
    }

    // Read first, because clearing the progress can wait for a stuck terminal.
    let time_taken = clock.map(|clock| clock.elapsed());
    if let Some(drawing) = &mut drawing {
        drawing.finish();
    }

    let failed = ended
        .iter()
        .filter(|(_, outcome)| matches!(outcome, Outcome::Failed(_)))
        .count()
        + renames
            .values()
            .filter(|renamed| matches!(renamed, Err(NameKept::NotRenamed(_))))
            .count()
        + not_repaired;
    let has_results = ended
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Converted { .. }));
    // Checked last, because it may have disappeared while a stuck terminal was waited for.
    let lost_folder = location.and_then(|location| {
        let lost = match interruption {
            Some(Interruption::Lost(lost)) => Some(lost),
            // The run removes a folder that it created for results if there are none.
            _ => location
                .lost_folder()
                .filter(|&lost| lost == Watched::Target || has_results),
        };
        lost.map(|lost| location.folder_of(lost).to_owned())
    });
    let totals = Totals {
        failed,
        has_lost_folder: lost_folder.is_some(),
    };
    let run = FinishedRun {
        ended,
        folder,
        interruption,
        lost_folder,
        misnamed,
        renames,
        time_taken,
        trash_risk,
    };
    for line in run.summary(look()) {
        writeln!(output, "{line}")?;
    }
    Ok(totals)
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
    format!("{name} failed: {failure}")
}

const fn before_emptying_trash(in_trash: InTrash) -> &'static str {
    match in_trash {
        InTrash::Nothing => "",
        InTrash::OnlyGoodCopy => {
            " The original may be in the Trash if its disk has one, so look there before you empty \
             it."
        }
        InTrash::SameFile => {
            " If the original is in the Trash too, its disk may have given one file both names, so \
             copy it to another folder, and keep that copy, before you empty the Trash."
        }
    }
}

/// Says what a run would repair first. What [`download_command`] gives belongs after it.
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
        LeftBehind::Waiting(waiting) => describe_waiting(waiting),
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
            in_trash,
            is_certain,
            original,
            places: [waiting, place],
        } => format!(
            "An earlier run ended while replacing {}, which couldn't be repaired: its disk {} \
             one file as both {} and {}, so deleting either could damage the other. Check the disk \
             for errors before you delete either of them.{}",
            original.display(),
            if *is_certain { "lists" } else { "may list" },
            waiting.display(),
            place.display(),
            before_emptying_trash(*in_trash)
        ),
        Repair::MayShareTrash { original } => format!(
            "Repaired {}: the original is in place.{}",
            original.display(),
            before_emptying_trash(repair.in_trash())
        ),
        Repair::NotMade {
            in_trash,
            kept,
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
                before_emptying_trash(*in_trash)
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
        Repair::Waiting(waiting) => describe_waiting(waiting),
    }
}

/// Writes a command that downloads the files a repair waits for, from whatever service has them.
/// Gives nothing if it waits for something else.
#[must_use]
pub fn download_command(waiting: &WaitingRepair) -> Option<String> {
    let WaitsFor::Download(files) = &waiting.waits_for else {
        return None;
    };
    let files: Vec<_> = files.iter().map(|file| quoted(file.as_os_str())).collect();
    Some(format!("cat {} > /dev/null", files.join(" ")))
}

fn on_one_line(text: String, waiting: Option<&WaitingRepair>) -> String {
    match waiting.and_then(download_command) {
        Some(command) => format!("{text} {command}"),
        None => text,
    }
}

fn describe_waiting(waiting: &WaitingRepair) -> String {
    let problem = waiting.original().map_or_else(
        || "An earlier run left something that".to_owned(),
        |original| {
            format!(
                "An earlier run ended while replacing {}, which",
                original.display()
            )
        },
    );
    let (reason, then_downloads) = match &waiting.waits_for {
        WaitsFor::Download(files) => {
            let (are, them) = match files.len() {
                1 => ("is", "it"),
                _ => ("are", "them"),
            };
            let files = files.iter().map(|file| file.display().to_string());
            let files = files.collect::<Vec<_>>().join(" and ");
            // Only its record says which files in place it needs.
            let then_more = if waiting.places.is_none() {
                " There may be more to download after that."
            } else {
                ""
            };
            let reason = format!(
                "{files} {are} only in the cloud. Download {them}, then run converto \
                 again.{then_more}"
            );
            (reason, format!(" This downloads {them}:"))
        }
        WaitsFor::Move(file) => {
            let reason = format!(
                "a file that converto doesn't recognise is now at {}. Move or rename that file, \
                 but keep it, then run converto again.",
                file.display()
            );
            (reason, String::new())
        }
    };
    let and_trash = match waiting.in_trash {
        InTrash::Nothing => "",
        InTrash::OnlyGoodCopy | InTrash::SameFile => ", and don't empty the Trash",
    };
    format!(
        "{problem} can't be repaired yet, because {reason} Until then, leave the work folder as it \
         is{and_trash}.{then_downloads}"
    )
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
    let kinds = [(found.tally(Kind::Image), "image"), (found.videos, "video")];
    let described: Vec<_> = kinds
        .into_iter()
        .filter(|(tally, _)| tally.files > 0)
        .map(|(tally, name)| format!("{} ({})", files(tally.files, name), bytes(tally.bytes)))
        .collect();
    let cloud = found.in_cloud();
    match (described.join(" and "), cloud.files) {
        (here, 0) => format!("Found {here}"),
        (here, _) if here.is_empty() => format!("Found {}, only in the cloud", sized_files(cloud)),
        (here, _) => format!("Found {here}, and {} only in the cloud", sized_files(cloud)),
    }
}

/// Says how many files there are only in the cloud, up to the verb.
#[must_use]
pub fn describe_in_cloud(cloud: Tally) -> String {
    let verb = if cloud.files == 1 { "is" } else { "are" };
    format!("{} {verb}", sized_files(cloud))
}

fn sized_files(tally: Tally) -> String {
    format!("{} ({})", files(tally.files, "file"), bytes(tally.bytes))
}

/// Writes memory in binary units, as computers are sold.
#[must_use]
pub fn describe_low_memory(low: &LowMemory) -> String {
    const GB: u64 = 1 << 30;
    let LowMemory {
        format,
        installed,
        needed,
        needed_by_av1,
    } = low;
    let suggestion = needed_by_av1.map(|needed| {
        let av1 = VideoFormat::Av1.name();
        format!(" {av1} needs about {} GB.", needed.div_ceil(GB))
    });
    format!(
        "Memory is low: the largest video needs about {} GB for {}, and this computer has {} GB in \
         all. It may be very slow.{}",
        needed.div_ceil(GB),
        format.name(),
        // The system can keep a little of it out of sight.
        installed.saturating_add(GB / 2) / GB,
        suggestion.unwrap_or_default(),
    )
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

/// Completes a sentence that starts with how many files are really something else.
fn describe_format(format: Format, count: usize) -> String {
    if let Some(extension) = format.usual_extension() {
        return format!(".{extension}");
    }
    let (one, many) = match format {
        Format::Asf => ("a WMV or another ASF", "WMVs or other ASFs"),
        Format::Heif => ("a HEIC or another HEIF", "HEICs or other HEIFs"),
        Format::Mp4 => ("an MP4, MOV, or 3GP", "MP4s, MOVs, or 3GPs"),
        Format::MpegTs => ("an MPEG transport stream", "MPEG transport streams"),
        Format::RawOrTiff => ("a TIFF or raw photo", "TIFFs or raw photos"),
        _ => ("a raw photo", "raw photos"),
    };
    if count == 1 { one } else { many }.to_owned()
}

/// Counts some files, such as `12,480 images`.
#[must_use]
pub fn files(count: usize, name: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{} {name}{plural}", grouped(count))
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
}

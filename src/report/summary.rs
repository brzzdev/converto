use std::cmp::{Ordering, Reverse};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::page::{Look, Mark, NARROWEST_FOR_TWO_SIDES, Page};
use super::{bytes, file_name, grouped, kinds, length_of_time, name_in};
use crate::convert::{Failure, OriginalPlace, Outcome};
use crate::exec::Interruption;
use crate::plan::SkipReason;
use crate::replace::{Displaced, ReplaceError};
use crate::run::FoundFolder;
use crate::scan::UnreadableFolder;
use crate::terminal::text::{Style, printable, width};

const COUNT_COLUMNS: usize = 6;
/// What a mark and a count take up, with the spaces between and after them.
const BESIDE_COUNT: usize = 1 + 1 + COUNT_COLUMNS + 2;
const NOTHING_SAVED: &str = "Nothing saved";

const LIST: Mark = (Style::Grey, "◇");
const NOTHING: Mark = (Style::Yellow, "◆");
const SAVED: Mark = (Style::BoldGreen, "◆");
const STOPPED: Mark = (Style::Yellow, "■");

/// What the events of a run add up to.
pub struct FinishedRun {
    pub ended: Vec<(PathBuf, Outcome)>,
    /// Nothing if the target is a file.
    pub folder: Option<FoundFolder>,
    pub interruption: Option<Interruption>,
    /// Nothing if it didn't get as far as converting.
    pub time_taken: Option<Duration>,
}

impl FinishedRun {
    pub fn summary(self, look: Look) -> Vec<String> {
        let mut page = Page::new(look);
        if let Some(folder) = &self.folder {
            let summary = FolderSummary::new(folder, self.ended);
            summary.write(&mut page, self.interruption, self.time_taken);
        } else if let Some((path, outcome)) = self.ended.first() {
            write_file(&mut page, path, outcome, self.interruption, self.time_taken);
        }
        page.lines
    }
}

struct FolderSummary<'a> {
    converted: Converted,
    displaced: Vec<(PathBuf, Displaced)>,
    dropped: Vec<DroppedFile>,
    failed: Vec<(PathBuf, Failure)>,
    folder: &'a FoundFolder,
    no_room: Vec<PathBuf>,
    not_reached: usize,
    /// Includes those there was no room for.
    skipped: BTreeMap<SkipReason, usize>,
}

#[derive(Default)]
struct Converted {
    files: usize,
    original_place: Option<OriginalPlace>,
    original_size: u64,
    result_size: u64,
}

struct DroppedFile {
    original_size: u64,
    path: PathBuf,
    result_size: Option<u64>,
}

impl<'a> FolderSummary<'a> {
    fn new(folder: &'a FoundFolder, ended: Vec<(PathBuf, Outcome)>) -> Self {
        let mut summary = Self {
            converted: Converted::default(),
            displaced: Vec::new(),
            dropped: Vec::new(),
            failed: Vec::new(),
            folder,
            no_room: Vec::new(),
            not_reached: 0,
            skipped: BTreeMap::new(),
        };
        for (path, outcome) in ended {
            match outcome {
                Outcome::Converted {
                    original_place,
                    original_size,
                    result_size,
                    ..
                } => {
                    summary.converted.files += 1;
                    summary.converted.original_place = Some(original_place);
                    summary.converted.original_size += original_size;
                    summary.converted.result_size += result_size;
                }
                Outcome::Dropped {
                    original_size,
                    result_size,
                } => summary.dropped.push(DroppedFile {
                    original_size,
                    path,
                    result_size,
                }),
                Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(displaced))) => {
                    summary.displaced.push((path, displaced));
                }
                Outcome::Failed(failure) => summary.failed.push((path, failure)),
                Outcome::NotReached => summary.not_reached += 1,
                Outcome::Skipped(reason) => {
                    *summary.skipped.entry(reason).or_default() += 1;
                    if reason == SkipReason::NoRoom {
                        summary.no_room.push(path);
                    }
                }
            }
        }
        let by_path = |one: &Path, other: &Path| one.cmp(other);
        summary
            .displaced
            .sort_by(|(one, _), (other, _)| by_path(one, other));
        summary.dropped.sort_by(|one, other| {
            let by_size = one.original_size.cmp(&other.original_size);
            by_size.then_with(|| by_path(&one.path, &other.path))
        });
        summary
            .failed
            .sort_by(|(one, _), (other, _)| by_path(one, other));
        summary.no_room.sort();
        summary
    }

    /// Writes the lists first and the totals last.
    fn write(
        &self,
        page: &mut Page,
        interruption: Option<Interruption>,
        time_taken: Option<Duration>,
    ) {
        self.write_lists(page);
        let was_cut_short = self.not_reached > 0 || interruption == Some(Interruption::TargetLost);
        if was_cut_short {
            write_stopped(page, interruption, &self.folder.path);
        }
        self.write_saving(page, time_taken);
        self.write_counts(page);
        if was_cut_short {
            page.leave_a_line();
            let again = running_again(interruption, "this folder again to do the rest");
            page.say_wrapped(0, Some(Style::Yellow), &again);
        }
        page.end_rail();
    }

    fn write_lists(&self, page: &mut Page) {
        let title = match self.dropped.len() {
            1 => "Left as it was, because the result wasn't enough smaller",
            _ => "Left as they were, because the results weren't enough smaller",
        };
        let rows = self.dropped.iter().map(|file| {
            let detail = compare(file.original_size, file.result_size);
            (self.name(&file.path), detail)
        });
        write_list(page, None, title, rows);

        let title = match self.failed.len() {
            1 => "Failed, and left as it was",
            _ => "Failed, and left as they were",
        };
        let rows = self.failed.iter();
        let rows = rows.map(|(path, failure)| (self.name(path), failure.to_string()));
        write_list(page, Some(Style::Red), title, rows);

        let title = match self.displaced.len() {
            1 => "Failed, and no longer where it was",
            _ => "Failed, and no longer where they were",
        };
        let rows = self.displaced.iter();
        let rows = rows.map(|(path, displaced)| (self.name(path), displaced.to_string()));
        write_list(page, Some(Style::Red), title, rows);

        let rows = self.no_room.iter();
        let rows = rows.map(|path| (self.name(path), String::new()));
        let title = "Skipped, because there wasn't enough free space";
        write_list(page, Some(Style::Yellow), title, rows);

        let rows = self.folder.unreadable_folders.iter();
        let rows =
            rows.map(|UnreadableFolder { error, path }| (self.name(path), error.to_string()));
        let title = match self.folder.unreadable_folders.len() {
            1 => "Not opened, because it couldn't be read",
            _ => "Not opened, because they couldn't be read",
        };
        write_list(page, Some(Style::Yellow), title, rows);
    }

    fn write_saving(&self, page: &mut Page, time_taken: Option<Duration>) {
        let Converted {
            files,
            original_place,
            original_size,
            result_size,
        } = self.converted;
        let Some(original_place) = original_place else {
            if self.considered() == 0 {
                let nothing = format!("No {} here", kinds(self.folder.choices));
                page.say_at(NOTHING, Some(Style::Bold), &nothing);
                return;
            }
            page.say_at(NOTHING, Some(Style::Bold), NOTHING_SAVED);
            if self.tried() + self.no_room.len() == 0 {
                page.say_wrapped(0, None, "There was nothing to convert.");
            }
            return;
        };

        let is_one = files == 1;
        let sizes = (original_size, result_size);
        write_saved(page, original_place, sizes, is_one, time_taken);
        let place = format!("in “{}”", file_name(&self.folder.results));
        let sizes = match original_place {
            OriginalPlace::Deleted | OriginalPlace::Trash => {
                format!("{} is now {}.", bytes(original_size), bytes(result_size))
            }
            OriginalPlace::Kept if is_one => {
                format!("It takes up {}, {place}.", bytes(result_size))
            }
            OriginalPlace::Kept => format!("They take up {}, {place}.", bytes(result_size)),
        };
        let space = describe_space(original_place, original_size, is_one);
        page.say_wrapped(0, None, &format!("{sizes} {space}"));
    }

    fn write_counts(&self, page: &mut Page) {
        let not_opened = self.folder.closed_folders
            + self.folder.repositories
            + self.folder.unreadable_folders.len();
        if self.considered() + not_opened == 0 {
            return;
        }
        page.leave_a_line();
        write_count(page, (Style::Green, "✓"), self.converted.files, "converted");
        let left = match self.dropped.len() {
            1 => "left as it was, listed above",
            _ => "left as they were, listed above",
        };
        write_count(page, (Style::Yellow, "−"), self.dropped.len(), left);
        let failed = self.displaced.len() + self.failed.len();
        write_count(page, (Style::Red, "✗"), failed, "failed, listed above");
        write_count(page, (Style::Yellow, "■"), self.not_reached, "not reached");

        let skipped = self.skipped.values().sum();
        write_count(page, (Style::Grey, "○"), skipped, "skipped");
        let mut reasons: Vec<_> = self.skipped.iter().collect();
        reasons.sort_by_key(|&(reason, count)| (Reverse(count), reason));
        for (&reason, &count) in reasons {
            write_detail(page, count, describe_skipped(reason));
        }

        let folders = match not_opened {
            1 => "folder not opened",
            _ => "folders not opened",
        };
        write_count(page, (Style::Grey, "○"), not_opened, folders);
        let closed = match self.folder.closed_folders {
            1 => "belongs to an app, a disc, or a camcorder",
            _ => "belong to an app, a disc, or a camcorder",
        };
        write_detail(page, self.folder.closed_folders, closed);
        let repositories = match self.folder.repositories {
            1 => "Git repository",
            _ => "Git repositories",
        };
        write_detail(page, self.folder.repositories, repositories);
        let unreadable = self.folder.unreadable_folders.len();
        write_detail(page, unreadable, "couldn't be read, listed above");
    }

    fn considered(&self) -> usize {
        self.tried() + self.skipped.values().sum::<usize>()
    }

    fn tried(&self) -> usize {
        self.converted.files
            + self.displaced.len()
            + self.dropped.len()
            + self.failed.len()
            + self.not_reached
    }

    fn name(&self, path: &Path) -> String {
        name_in(&self.folder.path, path).to_string()
    }
}

/// Writes how the only file of a run ended.
fn write_file(
    page: &mut Page,
    path: &Path,
    outcome: &Outcome,
    interruption: Option<Interruption>,
    time_taken: Option<Duration>,
) {
    let name = file_name(path);
    let is_lost = interruption == Some(Interruption::TargetLost);
    if is_lost || matches!(outcome, Outcome::NotReached) {
        write_stopped(page, interruption, path);
    }
    let again = running_again(interruption, "this file again");
    let reason = match outcome {
        Outcome::Converted {
            original_place,
            original_size,
            result,
            result_size,
        } => {
            let sizes = (*original_size, *result_size);
            write_saved(page, *original_place, sizes, true, time_taken);
            let result = file_name(result);
            let space = describe_space(*original_place, *original_size, true);
            let result_size = bytes(*result_size);
            let became = format!("{name} became “{result}”, which takes up {result_size}. {space}");
            page.say_wrapped(0, None, &became);
            page.end_rail();
            return;
        }
        Outcome::NotReached => {
            let left = format!("{NOTHING_SAVED}, and {name} was left as it was. {again}");
            page.say_wrapped(0, None, &left);
            page.end_rail();
            return;
        }
        Outcome::Dropped {
            result_size: None, ..
        } => format!(
            "{name} was left as it was, because its result wouldn't have been enough smaller."
        ),
        Outcome::Dropped {
            original_size,
            result_size,
        } => format!(
            "{name} was left as it was, because its result was {}.",
            compare(*original_size, *result_size)
        ),
        Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(displaced))) => {
            format!("{name} failed: {displaced}.")
        }
        Outcome::Failed(failure) => {
            format!("{name} failed, and was left as it was: {failure}.")
        }
        Outcome::Skipped(reason) => format!("{name} was skipped, because {reason}."),
    };
    page.say_at(NOTHING, Some(Style::Bold), NOTHING_SAVED);
    page.say_wrapped(0, None, &reason);
    if is_lost {
        page.say_wrapped(0, Some(Style::Yellow), &again);
    }
    page.end_rail();
}

fn write_stopped(page: &mut Page, interruption: Option<Interruption>, target: &Path) {
    let cause = match interruption {
        Some(Interruption::AskedToQuit) => ", because converto was asked to quit".to_owned(),
        Some(Interruption::CtrlC) | None => String::new(),
        Some(Interruption::TargetLost) => format!(", because {} disappeared", target.display()),
        Some(Interruption::TerminalClosed) => ", because the terminal was closed".to_owned(),
    };
    page.say_at(STOPPED, Some(Style::Bold), &format!("Stopped early{cause}"));
}

fn running_again(interruption: Option<Interruption>, on: &str) -> String {
    if interruption == Some(Interruption::TargetLost) {
        return format!("If its disk was disconnected, connect it. Then run converto on {on}.");
    }
    format!("Run converto on {on}.")
}

/// Writes how much smaller the results are, given the sizes of the originals and then of theirs.
fn write_saved(
    page: &mut Page,
    original_place: OriginalPlace,
    (original_size, result_size): (u64, u64),
    is_one: bool,
    time_taken: Option<Duration>,
) {
    let saved = original_size - result_size;
    let share = u128::from(saved) * 100 / u128::from(original_size);
    let time = time_taken.map_or_else(String::new, |time| format!(" in {}", length_of_time(time)));
    let details = format!("({share}%){time}");
    let (before, after) = match original_place {
        OriginalPlace::Deleted | OriginalPlace::Trash => ("Saved", ""),
        OriginalPlace::Kept if is_one => ("The result is", " smaller"),
        OriginalPlace::Kept => ("The results are", " smaller"),
    };
    let saved = bytes(saved) + after;
    page.say_pieces_at(
        SAVED,
        &[
            (Style::Bold, before),
            (Style::BoldGreen, &saved),
            (Style::Grey, &details),
        ],
    );
}

/// Says what became of the space that the converted originals took up.
fn describe_space(original_place: OriginalPlace, original_size: u64, is_one: bool) -> String {
    match (original_place, is_one) {
        (OriginalPlace::Deleted, true) => {
            "The original was deleted, so that space is free now.".to_owned()
        }
        (OriginalPlace::Deleted, false) => {
            "The originals were deleted, so that space is free now.".to_owned()
        }
        (OriginalPlace::Kept, true) => {
            "The original is still there, so nothing is freed yet.".to_owned()
        }
        (OriginalPlace::Kept, false) => {
            "The originals are still there, so nothing is freed yet.".to_owned()
        }
        (OriginalPlace::Trash, _) => format!("Empty the Trash to free {}.", bytes(original_size)),
    }
}

/// Compares a result that wasn't kept with its original.
fn compare(original_size: u64, result_size: Option<u64>) -> String {
    let Some(result_size) = result_size else {
        return "given up on early".to_owned();
    };
    let share = |difference: u64| {
        let share = u128::from(difference) * 100 / u128::from(original_size.max(1));
        match share {
            0 => "less than 1%".to_owned(),
            _ => format!("{share}%"),
        }
    };
    match result_size.cmp(&original_size) {
        Ordering::Equal => "the same size".to_owned(),
        Ordering::Greater => format!("{} larger", share(result_size - original_size)),
        Ordering::Less => format!("only {} smaller", share(original_size - result_size)),
    }
}

/// Completes a sentence that starts with how many files there are.
const fn describe_skipped(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::AlreadyConverted => "already converted",
        SkipReason::Animated => "animated, which would be lost",
        SkipReason::Cmyk => "in CMYK, which cjxl can't read",
        SkipReason::Damaged => "damaged",
        SkipReason::ImagesLeftOut => "left out of this run, which only converts videos",
        SkipReason::MissingExtension => "with no extension",
        SkipReason::NamesTaken => "with no free name for a result",
        SkipReason::NoRoom => "too large for the free space, listed above",
        SkipReason::OnlyInCloud => "only in the cloud",
        SkipReason::ResultDiffers => "with a result already there that has another date",
        SkipReason::SeveralHardLinks => "with several hard links, so no space would be freed",
        SkipReason::UnfamiliarExtension => "with an unfamiliar extension",
        SkipReason::Unsupported => "in an unsupported format",
    }
}

fn write_list(
    page: &mut Page,
    style: Option<Style>,
    title: &str,
    rows: impl ExactSizeIterator<Item = (String, String)>,
) {
    if rows.len() == 0 {
        return;
    }
    page.say_at(LIST, style, title);
    for (name, detail) in rows {
        write_row(page, &name, &detail);
    }
    page.leave_a_line();
}

fn write_row(page: &mut Page, name: &str, detail: &str) {
    const GAP: usize = 2;

    if detail.is_empty() {
        page.say_wrapped(0, None, name);
        return;
    }
    if page.look == Look::Plain {
        page.say_wrapped(0, None, &format!("{name}: {detail}"));
        return;
    }
    let (name, detail) = (printable(name), printable(detail));
    let names = page.columns / 2;
    let is_on_one_line = page.columns >= NARROWEST_FOR_TWO_SIDES
        && width(&name) <= names
        && names + GAP + width(&detail) <= page.columns;
    if is_on_one_line {
        let between = " ".repeat(names + GAP - width(&name));
        let detail = page.paint.paint(Style::Grey, &detail);
        page.say(&format!("{name}{between}{detail}"));
        return;
    }
    page.say_wrapped(0, None, &name);
    page.say_wrapped(GAP, Some(Style::Grey), &detail);
}

fn write_count(page: &mut Page, (style, mark): Mark, count: usize, what: &str) {
    if count == 0 {
        return;
    }
    let mark = page.paint.paint(style, mark);
    let count = format!("{:>COUNT_COLUMNS$}", grouped(count));
    let count = page.paint.paint(Style::Bold, &count);
    let mut beside = format!("{mark} {count}  ");
    for line in page.wrapped(BESIDE_COUNT, None, what) {
        page.say(&(beside + &line));
        beside = " ".repeat(BESIDE_COUNT);
    }
}

fn write_detail(page: &mut Page, count: usize, what: &str) {
    if count > 0 {
        let detail = format!("{} {what}", grouped(count));
        page.say_wrapped(BESIDE_COUNT, Some(Style::Grey), &detail);
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;
    use crate::cli::{Choices, ImageFormat, Originals};
    use crate::scan::Subfolders;
    use crate::terminal::text::Paint;

    const fn terminal(columns: usize) -> Look {
        Look::Terminal {
            columns,
            paint: Paint::Plain,
        }
    }

    fn converted(original_place: OriginalPlace, original_size: u64, result_size: u64) -> Outcome {
        Outcome::Converted {
            original_place,
            original_size,
            result: "/Holiday (converted)/beach.jxl".into(),
            result_size,
        }
    }

    fn dropped(original_size: u64, result_size: u64) -> Outcome {
        Outcome::Dropped {
            original_size,
            result_size: Some(result_size),
        }
    }

    fn folder_run<const N: usize>(ended: [(&str, Outcome); N]) -> FinishedRun {
        let ended = ended.into_iter();
        FinishedRun {
            ended: ended
                .map(|(name, outcome)| (Path::new("/Holiday").join(name), outcome))
                .collect(),
            folder: Some(FoundFolder {
                choices: Choices {
                    images: Some(ImageFormat::Jxl),
                    originals: Originals::Trash,
                    subfolders: Subfolders::Included,
                    videos: None,
                },
                closed_folders: 0,
                path: "/Holiday".into(),
                repositories: 0,
                results: "/Holiday (converted)".into(),
                unreadable_folders: Vec::new(),
            }),
            interruption: None,
            time_taken: Some(Duration::from_mins(123)),
        }
    }

    fn mixed_run() -> FinishedRun {
        let displaced = Displaced::NotInTrash {
            result: "/Holiday/.converto/3.jxl".into(),
            result_error: ErrorKind::AlreadyExists.into(),
        };
        let mut run = folder_run([
            (
                "beach.png",
                converted(OriginalPlace::Trash, 3_000_000, 1_000_000),
            ),
            ("large.png", dropped(9000, 8200)),
            ("damaged.png", Outcome::Skipped(SkipReason::Damaged)),
            (
                "broken.png",
                Outcome::Failed(Failure::File(ErrorKind::StorageFull.into())),
            ),
            ("June/1.png", Outcome::Skipped(SkipReason::OnlyInCloud)),
            ("June/a photo of the harbour.png", dropped(80, 80)),
            (
                "lost.png",
                Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(displaced))),
            ),
            ("June/2.png", Outcome::Skipped(SkipReason::OnlyInCloud)),
            ("huge.png", Outcome::Skipped(SkipReason::NoRoom)),
            (
                "pier.png",
                converted(OriginalPlace::Trash, 5_000_000, 1_000_000),
            ),
        ]);
        let folder = run.folder.as_mut().unwrap();
        folder.closed_folders = 1;
        folder.repositories = 2;
        folder.unreadable_folders.push(UnreadableFolder {
            error: ErrorKind::PermissionDenied.into(),
            path: "/Holiday/private".into(),
        });
        run
    }

    #[test]
    fn a_folder_has_its_lists_first_and_its_totals_last_however_wide_the_terminal_is() {
        assert_eq!(
            mixed_run().summary(terminal(200)).join("\n"),
            "\
◇  Left as they were, because the results weren't enough smaller
│  June/a photo of the harbour.png                 the same size
│  large.png                                       only 8% smaller
│
◇  Failed, and left as it was
│  broken.png
│    a file couldn't be read or written: no storage space
│
◇  Failed, and no longer where it was
│  lost.png
│    the result couldn't be put in place (entity already exists), and then the original wasn't
│    in the Trash any more. The result is /Holiday/.converto/3.jxl
│
◇  Skipped, because there wasn't enough free space
│  huge.png
│
◇  Not opened, because it couldn't be read
│  private                                         permission denied
│
◆  Saved 6.0 MB (75%) in 2 h 3 min
│  8.0 MB is now 2.0 MB. Empty the Trash to free 8.0 MB.
│
│  ✓      2  converted
│  −      2  left as they were, listed above
│  ✗      2  failed, listed above
│  ○      4  skipped
│            2 only in the cloud
│            1 damaged
│            1 too large for the free space, listed above
│  ○      4  folders not opened
│            1 belongs to an app, a disc, or a camcorder
│            2 Git repositories
│            1 couldn't be read, listed above
└"
        );
        assert_eq!(
            mixed_run().summary(terminal(36)).join("\n"),
            "\
◇  Left as they were, because the
│  results weren't enough smaller
│  June/a photo of the harbour.png
│    the same size
│  large.png
│    only 8% smaller
│
◇  Failed, and left as it was
│  broken.png
│    a file couldn't be read or
│    written: no storage space
│
◇  Failed, and no longer where it
│  was
│  lost.png
│    the result couldn't be put in
│    place (entity already exists),
│    and then the original wasn't in
│    the Trash any more. The result
│    is /Holiday/.converto/3.jxl
│
◇  Skipped, because there wasn't
│  enough free space
│  huge.png
│
◇  Not opened, because it couldn't
│  be read
│  private
│    permission denied
│
◆  Saved 6.0 MB (75%) in 2 h 3 min
│  8.0 MB is now 2.0 MB. Empty the
│  Trash to free 8.0 MB.
│
│  ✓      2  converted
│  −      2  left as they were,
│            listed above
│  ✗      2  failed, listed above
│  ○      4  skipped
│            2 only in the cloud
│            1 damaged
│            1 too large for the
│            free space, listed
│            above
│  ○      4  folders not opened
│            1 belongs to an app, a
│            disc, or a camcorder
│            2 Git repositories
│            1 couldn't be read,
│            listed above
└"
        );
    }

    #[test]
    fn a_lost_folder_is_named_as_the_reason_and_what_is_left_is_counted() {
        let mut run = folder_run([
            ("beach.png", converted(OriginalPlace::Kept, 3000, 1000)),
            ("pier.png", converted(OriginalPlace::Kept, 5000, 1000)),
            ("1.png", Outcome::NotReached),
            ("2.png", Outcome::NotReached),
        ]);
        run.interruption = Some(Interruption::TargetLost);

        assert_eq!(
            run.summary(Look::Plain).join("\n"),
            "\
Stopped early, because /Holiday disappeared
The results are 6.0 kB smaller (75%) in 2 h 3 min
  They take up 2.0 kB, in “Holiday (converted)”. The originals are still there, so nothing is freed yet.

  ✓      2  converted
  ■      2  not reached

  If its disk was disconnected, connect it. Then run converto on this folder again to do the rest."
        );
    }

    #[test]
    fn a_single_file_gets_a_line_or_two() {
        for (outcome, interruption, summary) in [
            (
                converted(OriginalPlace::Trash, 3000, 1000),
                None,
                "\
Saved 2.0 kB (66%) in 12 s
  beach.png became “beach.jxl”, which takes up 1.0 kB. Empty the Trash to free 3.0 kB.",
            ),
            (
                dropped(1000, 1030),
                None,
                "\
Nothing saved
  beach.png was left as it was, because its result was 3% larger.",
            ),
            (
                Outcome::NotReached,
                Some(Interruption::TerminalClosed),
                "\
Stopped early, because the terminal was closed
  Nothing saved, and beach.png was left as it was. Run converto on this file again.",
            ),
        ] {
            let run = FinishedRun {
                ended: vec![("/Holiday/beach.png".into(), outcome)],
                folder: None,
                interruption,
                time_taken: Some(Duration::from_secs(12)),
            };
            assert_eq!(run.summary(Look::Plain).join("\n"), summary);
        }
    }
}

use std::cmp::{Ordering, Reverse};
use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::page::{Look, Mark, NARROWEST_FOR_TWO_SIDES, Page};
use super::{bytes, describe_format, file_name, files, grouped, kinds, length_of_time, name_in};
use crate::convert::{Failure, OriginalPlace, Outcome};
use crate::exec::Interruption;
use crate::plan::{BmpReason, SkipReason, TiffReason};
use crate::replace::{Displaced, ReplaceError};
use crate::run::{FoundFolder, NameKept};
use crate::scan::{Format, UnreadableFolder};
use crate::terminal::text::{Style, printable, width};

const COUNT_COLUMNS: usize = 6;
/// What a mark and a count take up, with the spaces between and after them.
const BESIDE_COUNT: usize = 1 + 1 + COUNT_COLUMNS + 2;
const HIDDEN_DATA: &str = "a hidden data track, such as motion data";
pub const LOSSLESS_BY_DEFAULT: &str =
    "JPEG XL lossless, which keeps every pixel, because `--tiffs-and-bmps` wasn't given";
const MKV: &str = "MKV, which QuickTime can't open";
const NOTHING_SAVED: &str = "Nothing saved";

const LIST: Mark = (Style::Grey, "◇");
pub const NOTHING: Mark = (Style::Yellow, "◆");
const SAVED: Mark = (Style::BoldGreen, "◆");
const STOPPED: Mark = (Style::Yellow, "■");

/// What the events of a run add up to.
pub struct FinishedRun {
    pub ended: Vec<(PathBuf, Outcome)>,
    /// Nothing if the target is a file.
    pub folder: Option<FoundFolder>,
    pub interruption: Option<Interruption>,
    /// The target's folder, if that or the target had disappeared by the end, or else the one for
    /// results if that had.
    pub lost_folder: Option<PathBuf>,
    /// What each file with the wrong extension really was, whatever became of it.
    pub misnamed: BTreeMap<PathBuf, Format>,
    /// The new name of each of those that wasn't converted, or why it kept its own. Empty if they
    /// were to be left as they were.
    pub renames: BTreeMap<PathBuf, Result<PathBuf, NameKept>>,
    /// Nothing if it didn't get as far as converting.
    pub time_taken: Option<Duration>,
    pub trash_risk: TrashRisk,
}

/// What emptying the Trash could do to originals, apart from those of the run's results.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrashRisk {
    /// Whether the Trash may have the only good copy of an original.
    pub may_have_only_copy: bool,
    /// Whether an original that's in its place may share its contents with a file in the Trash.
    pub may_share_original: bool,
}

impl TrashRisk {
    /// Says what to do before emptying the Trash, if that's more than to check the results.
    fn precaution(self, results: &str) -> Option<String> {
        const COPY: &str = "copy any originals that are back in their places to another folder";
        const TAKE_OUT: &str =
            "take out any originals of the files that failed or couldn't be repaired";

        match (self.may_have_only_copy, self.may_share_original) {
            (false, false) => None,
            (true, false) => Some(format!("check the {results}, and {TAKE_OUT}")),
            (false, true) => Some(format!("check the {results}, and {COPY}")),
            (true, true) => Some(format!("check the {results}, {COPY}, and {TAKE_OUT}")),
        }
    }
}

impl FinishedRun {
    pub fn summary(self, look: Look) -> Vec<String> {
        let mut page = Page::new(look);
        if let Some(folder) = &self.folder {
            let summary = FolderSummary::new(
                folder,
                self.ended,
                self.trash_risk,
                self.lost_folder.as_deref(),
                &self.misnamed,
                self.renames,
            );
            summary.write(&mut page, self.interruption, self.time_taken);
        } else if let Some((path, outcome)) = self.ended.first() {
            self.write_file(&mut page, path, outcome);
        } else {
            return Vec::new();
        }
        page.end_rail();
        page.lines
    }

    fn write_file(&self, page: &mut Page, path: &Path, outcome: &Outcome) {
        const AGAIN: &str = "this file again";

        let name = file_name(path);
        let is_renamed = matches!(self.renames.get(path), Some(Ok(_)));
        let as_before = as_before(1, is_renamed);
        let is_unfinished = matches!(
            outcome,
            Outcome::NotReached | Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(_)))
        ) || matches!(self.renames.get(path), Some(Err(NameKept::NotReached)));
        let reason = match outcome {
            Outcome::Converted {
                original_place,
                original_size,
                result,
                result_size,
                side_effects,
            } => {
                let converted = Converted {
                    files: 1,
                    original_place: *original_place,
                    original_size: *original_size,
                    result_size: *result_size,
                };
                converted.write_saving(page, self.time_taken);
                let place = match original_place {
                    OriginalPlace::Deleted | OriginalPlace::Trash => "",
                    OriginalPlace::Kept => " beside it",
                };
                let mut sentences = vec![format!(
                    "{name} became “{}”{place}, which takes up {}.",
                    file_name(result),
                    bytes(*result_size),
                )];
                if side_effects.lossless_by_default {
                    sentences.push(format!("It's {LOSSLESS_BY_DEFAULT}."));
                }
                if side_effects.lost_hidden_data {
                    sentences.push(format!("It lost {HIDDEN_DATA}."));
                }
                if side_effects.became_mkv {
                    sentences.push(format!("It's now {MKV}."));
                }
                let lost_folder = self.lost_folder.as_deref();
                sentences.extend(next_steps(None, lost_folder, AGAIN));
                sentences.push(converted.describe_space(self.trash_risk, lost_folder));
                page.say_wrapped(0, None, &sentences.join(" "));
                return;
            }
            Outcome::NotReached => format!("{name} wasn't converted."),
            Outcome::Dropped {
                result_size: None, ..
            } => format!(
                "{name} was left {as_before}. It was given up on early, because it wasn't \
                 shrinking enough."
            ),
            Outcome::Dropped {
                original_size,
                result_size,
            } => format!(
                "{name} was left {as_before}, because its result was {}.",
                compare(*original_size, *result_size)
            ),
            Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(displaced))) => {
                format!("{name} failed: {displaced}.")
            }
            Outcome::Failed(failure) => {
                let failure = failure.to_string();
                let failure = failure.trim_end_matches('.');
                format!("{name} failed, and was left {as_before}: {failure}.")
            }
            Outcome::Skipped(reason) => format!("{name} was skipped, because {reason}."),
        };
        let cut_short = self.interruption.filter(|_| is_unfinished);
        let mut sentences = vec![reason];
        if outcome.reports_misnamed()
            && let Some(format) = self.misnamed.get(path)
        {
            let format = describe_format(*format, 1);
            sentences.push(match self.renames.get(path) {
                None => format!("Despite its name, it's really {format}."),
                Some(Ok(renamed)) => format!(
                    "Despite its name, it was really {format}, so it's now called “{}”.",
                    file_name(renamed)
                ),
                Some(Err(reason)) => format!(
                    "Despite its name, it's really {format}. It wasn't renamed, because {reason}."
                ),
            });
        }
        if let Some(cause) = cut_short {
            write_stopped(page, cause, path);
            sentences.insert(0, format!("{NOTHING_SAVED}."));
        } else {
            page.say_at(NOTHING, Some(Style::Bold), NOTHING_SAVED);
        }
        sentences.extend(next_steps(cut_short, self.lost_folder.as_deref(), AGAIN));
        page.say_wrapped(0, None, &sentences.join(" "));
    }
}

struct FolderSummary<'a> {
    became_mkv: usize,
    /// Nothing if no file was.
    converted: Option<Converted>,
    displaced: Vec<(PathBuf, Displaced)>,
    dropped: Vec<DroppedFile>,
    failed: Vec<(PathBuf, Failure)>,
    folder: &'a FoundFolder,
    /// Those whose reason to be skipped is one that the user can do something about.
    listed: BTreeMap<SkipReason, Vec<PathBuf>>,
    lossless_by_default: usize,
    lost_folder: Option<&'a Path>,
    lost_hidden_data: usize,
    /// How many of the files left as they were have each extension that's wrong for what they really
    /// are.
    misnamed: BTreeMap<(String, Format), usize>,
    names_kept: Vec<(PathBuf, NameKept)>,
    not_reached: usize,
    /// The files with a new name, each with that name.
    renamed: BTreeMap<PathBuf, PathBuf>,
    /// Includes those that are listed.
    skipped: BTreeMap<SkipReason, usize>,
    trash_risk: TrashRisk,
}

struct Converted {
    files: usize,
    original_place: OriginalPlace,
    original_size: u64,
    result_size: u64,
}

struct DroppedFile {
    original_size: u64,
    path: PathBuf,
    result_size: Option<u64>,
}

impl<'a> FolderSummary<'a> {
    fn new(
        folder: &'a FoundFolder,
        mut ended: Vec<(PathBuf, Outcome)>,
        trash_risk: TrashRisk,
        lost_folder: Option<&'a Path>,
        misnamed: &BTreeMap<PathBuf, Format>,
        mut renames: BTreeMap<PathBuf, Result<PathBuf, NameKept>>,
    ) -> Self {
        ended.sort_by(|(one, _), (other, _)| one.cmp(other));
        let mut summary = Self {
            became_mkv: 0,
            converted: None,
            displaced: Vec::new(),
            dropped: Vec::new(),
            failed: Vec::new(),
            folder,
            listed: BTreeMap::new(),
            lossless_by_default: 0,
            lost_folder,
            lost_hidden_data: 0,
            misnamed: BTreeMap::new(),
            names_kept: Vec::new(),
            not_reached: 0,
            renamed: BTreeMap::new(),
            skipped: BTreeMap::new(),
            trash_risk,
        };
        for (path, outcome) in ended {
            if outcome.reports_misnamed()
                && let Some(&format) = misnamed.get(&path)
            {
                let name = renames.remove(&path);
                if let Some(Ok(name)) = name {
                    summary.renamed.insert(path.clone(), name);
                } else {
                    let count = summary.misnamed.entry((extension_of(&path), format));
                    *count.or_default() += 1;
                    if let Some(Err(reason)) = name {
                        summary.names_kept.push((path.clone(), reason));
                    }
                }
            }
            match outcome {
                Outcome::Converted {
                    original_place,
                    original_size,
                    result_size,
                    side_effects,
                    ..
                } => {
                    summary.became_mkv += usize::from(side_effects.became_mkv);
                    summary.lossless_by_default += usize::from(side_effects.lossless_by_default);
                    summary.lost_hidden_data += usize::from(side_effects.lost_hidden_data);
                    let converted = summary.converted.get_or_insert(Converted {
                        files: 0,
                        original_place,
                        original_size: 0,
                        result_size: 0,
                    });
                    converted.files += 1;
                    converted.original_size += original_size;
                    converted.result_size += result_size;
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
                    summary.trash_risk.may_have_only_copy = true;
                    summary.displaced.push((path, displaced));
                }
                Outcome::Failed(failure) => summary.failed.push((path, failure)),
                Outcome::NotReached => summary.not_reached += 1,
                Outcome::Skipped(reason) => {
                    *summary.skipped.entry(reason).or_default() += 1;
                    if title_of_skipped(reason, 1).is_some() {
                        summary.listed.entry(reason).or_default().push(path);
                    }
                }
            }
        }
        // Files of the same size stay in the order of their paths.
        summary.dropped.sort_by_key(|file| file.original_size);
        summary
    }

    fn write(
        &self,
        page: &mut Page,
        interruption: Option<Interruption>,
        time_taken: Option<Duration>,
    ) {
        self.write_lists(page);
        let mut names_kept = self.names_kept.iter();
        let is_unfinished = self.not_reached + self.displaced.len() > 0
            || names_kept.any(|(_, reason)| matches!(reason, NameKept::NotReached));
        let cut_short = interruption.filter(|_| is_unfinished);
        if let Some(cause) = cut_short {
            write_stopped(page, cause, self.lost_folder.unwrap_or(&self.folder.path));
        }
        self.write_saving(page, time_taken);
        self.write_counts(page);
        self.write_renamed(page);
        self.write_misnamed(page);
        // “This folder” would mean the last one named, which can be the one for results.
        let folder = match self.lost_folder {
            Some(lost) if lost != self.folder.path => {
                format!("“{}”", file_name(&self.folder.path))
            }
            _ => "this folder".to_owned(),
        };
        let again = format!("{folder} again to do the rest");
        let next = next_steps(cut_short, self.lost_folder, &again);
        if !next.is_empty() {
            page.leave_a_line();
            page.say_wrapped(0, Some(Style::Yellow), &next.join(" "));
        }
    }

    fn write_lists(&self, page: &mut Page) {
        let because = one_or_many(
            self.dropped.len(),
            "because the result wasn't enough smaller",
            "because the results weren't enough smaller",
        );
        let title = format!("Left {}, {because}", self.dropped_as_before());
        let rows = self.dropped.iter().map(|file| {
            let detail = compare(file.original_size, file.result_size);
            (self.name(&file.path), detail)
        });
        write_list(page, None, &title, rows);

        let as_before = self.as_before(self.failed.iter().map(|(path, _)| path));
        let title = format!("Failed, and left {as_before}");
        write_list(page, Some(Style::Red), &title, self.explain(&self.failed));

        let title = one_or_many(
            self.displaced.len(),
            "Failed, and needs sorting out",
            "Failed, and need sorting out",
        );
        write_list(page, Some(Style::Red), title, self.explain(&self.displaced));

        for (&reason, paths) in &self.listed {
            let rows = paths.iter().map(|path| (self.name(path), String::new()));
            let title = title_of_skipped(reason, paths.len()).unwrap_or_default();
            write_list(page, Some(Style::Yellow), title, rows);
        }

        let title = "Not renamed, though the extension is wrong";
        let rows = self.explain(&self.names_kept);
        write_list(page, Some(Style::Yellow), title, rows);

        write_unreadable_folders(page, self.folder);
    }

    fn write_saving(&self, page: &mut Page, time_taken: Option<Duration>) {
        if let Some(converted) = &self.converted {
            converted.write_saving(page, time_taken);
            let sizes = converted.describe_sizes(&self.folder.results);
            let space = converted.describe_space(self.trash_risk, self.lost_folder);
            page.say_wrapped(0, None, &format!("{sizes} {space}"));
            return;
        }
        if self.considered() == 0 {
            let nothing = nothing_found(self.folder);
            page.say_at(NOTHING, Some(Style::Bold), &nothing);
            return;
        }
        page.say_at(NOTHING, Some(Style::Bold), NOTHING_SAVED);
        if self.tried() == 0 && !self.skipped.contains_key(&SkipReason::NoRoom) {
            page.say_wrapped(0, None, "There was nothing to convert.");
        }
    }

    fn write_counts(&self, page: &mut Page) {
        if self.considered() + not_opened(self.folder) == 0 {
            return;
        }
        page.leave_a_line();
        write_count(page, (Style::Green, "✓"), self.converted(), "converted");
        let pictures = one_or_many(self.lossless_by_default, "TIFF or BMP", "TIFFs and BMPs");
        let became = format!("{pictures} became {LOSSLESS_BY_DEFAULT}");
        write_detail(page, self.lossless_by_default, &became);
        let videos = one_or_many(self.lost_hidden_data, "video", "videos");
        let lost = format!("{videos} lost {HIDDEN_DATA}");
        write_detail(page, self.lost_hidden_data, &lost);
        let videos = one_or_many(self.became_mkv, "video", "videos");
        let became = format!("{videos} became {MKV}");
        write_detail(page, self.became_mkv, &became);
        let left = format!("left {}, listed above", self.dropped_as_before());
        write_count(page, (Style::Yellow, "−"), self.dropped.len(), &left);
        let failed = self.displaced.len() + self.failed.len();
        write_count(page, (Style::Red, "✗"), failed, "failed, listed above");
        write_count(page, STOPPED, self.not_reached, "not reached");

        let skipped = self.skipped.values().sum();
        write_count(page, (Style::Grey, "○"), skipped, "skipped");
        let mut reasons: Vec<_> = self.skipped.iter().collect();
        reasons.sort_by_key(|&(_, count)| Reverse(count));
        for (&reason, &count) in reasons {
            write_detail(page, count, describe_skipped(reason));
        }

        write_not_opened(page, self.folder);
    }

    fn write_renamed(&self, page: &mut Page) {
        let mut changes: BTreeMap<_, usize> = BTreeMap::new();
        for (old, new) in &self.renamed {
            let change = format!("from .{} to .{}", extension_of(old), extension_of(new));
            *changes.entry(change).or_default() += 1;
        }
        let changes: Vec<_> = changes.into_iter().collect();
        let what = match changes.as_slice() {
            [] => return,
            [(change, _)] => format!(" {change}"),
            _ => {
                let changes = changes.iter();
                let changes: Vec<_> = changes
                    .map(|(change, count)| format!("{} {change}", grouped(*count)))
                    .collect();
                format!(": {}", changes.join(", "))
            }
        };
        let renamed = self.renamed.len();
        let were = one_or_many(renamed, "was", "were");
        page.leave_a_line();
        let line = format!("{} {were} renamed{what}.", files(renamed, "file"));
        page.say_wrapped(0, None, &line);
    }

    fn write_misnamed(&self, page: &mut Page) {
        if self.misnamed.is_empty() {
            return;
        }
        page.leave_a_line();
        for ((extension, format), &count) in &self.misnamed {
            let files = files(count, "file");
            let are = one_or_many(count, "is", "are");
            let format = describe_format(*format, count);
            let line = format!("{files} named .{extension} {are} really {format}.");
            page.say_wrapped(0, None, &line);
        }
    }

    fn explain(
        &self,
        failed: &[(PathBuf, impl Display)],
    ) -> impl ExactSizeIterator<Item = (String, String)> {
        let failed = failed.iter();
        failed.map(|(path, error)| (self.name(path), error.to_string()))
    }

    fn dropped_as_before(&self) -> &'static str {
        self.as_before(self.dropped.iter().map(|file| &file.path))
    }

    fn as_before<'p>(&self, mut paths: impl ExactSizeIterator<Item = &'p PathBuf>) -> &'static str {
        let files = paths.len();
        let has_renamed = paths.any(|path| self.renamed.contains_key(path));
        as_before(files, has_renamed)
    }

    fn considered(&self) -> usize {
        self.tried() + self.skipped.values().sum::<usize>()
    }

    fn converted(&self) -> usize {
        self.converted
            .as_ref()
            .map_or(0, |converted| converted.files)
    }

    fn tried(&self) -> usize {
        self.converted()
            + self.displaced.len()
            + self.dropped.len()
            + self.failed.len()
            + self.not_reached
    }

    fn name(&self, path: &Path) -> String {
        let name = name_in(&self.folder.path, path);
        match self.renamed.get(path) {
            Some(renamed) => format!("{name} (now “{}”)", file_name(renamed)),
            None => name.to_string(),
        }
    }
}

impl Converted {
    fn write_saving(&self, page: &mut Page, time_taken: Option<Duration>) {
        let saved = self.original_size - self.result_size;
        let share = u128::from(saved) * 100 / u128::from(self.original_size);
        let time = time_taken.map(|time| format!(" in {}", length_of_time(time)));
        let details = format!("({share}%){}", time.unwrap_or_default());
        let (before, after) = match (self.original_place, self.files) {
            (OriginalPlace::Deleted | OriginalPlace::Trash, _) => ("Saved", ""),
            (OriginalPlace::Kept, 1) => ("The result is", " smaller"),
            (OriginalPlace::Kept, _) => ("The results are", " smaller"),
        };
        let pieces = [
            (Style::Bold, before),
            (Style::BoldGreen, &(bytes(saved) + after)),
            (Style::Grey, &details),
        ];
        page.say_pieces_at(SAVED, &pieces);
    }

    fn describe_sizes(&self, results: &Path) -> String {
        let result_size = bytes(self.result_size);
        let subject = match (self.original_place, self.files) {
            (OriginalPlace::Deleted | OriginalPlace::Trash, _) => {
                return format!("{} is now {result_size}.", bytes(self.original_size));
            }
            (OriginalPlace::Kept, 1) => "It takes",
            (OriginalPlace::Kept, _) => "They take",
        };
        format!(
            "{subject} up {result_size}, in “{}”, which holds only converted files.",
            file_name(results)
        )
    }

    /// Says what became of the space that the originals took up.
    fn describe_space(&self, trash_risk: TrashRisk, lost_folder: Option<&Path>) -> String {
        let text = match (self.original_place, self.files) {
            (OriginalPlace::Deleted, 1) => "The original was deleted, so its space is free now.",
            (OriginalPlace::Deleted, _) => {
                "The originals were deleted, so their space is free now."
            }
            (OriginalPlace::Kept, 1) => "The original was kept, so nothing is freed yet.",
            (OriginalPlace::Kept, _) => "The originals were kept, so nothing is freed yet.",
            (OriginalPlace::Trash, _) => {
                let size = bytes(self.original_size);
                let results = one_or_many(self.files, "result", "results");
                // Its disk may have lost the last results, or it may be in the Trash itself.
                let wait = lost_folder.map(file_name).map(|folder| {
                    format!(
                        "Don't empty the Trash until “{folder}” is back where it was, with every \
                         result in it. It may be in the Trash itself."
                    )
                });
                return match (wait, trash_risk.precaution(results)) {
                    (None, None) => {
                        format!("Check the {results}, then empty the Trash to free {size}.")
                    }
                    (None, Some(precaution)) => {
                        format!("Before you empty the Trash to free {size}, {precaution}.")
                    }
                    (Some(wait), None) => format!(
                        "{wait} Once it's back, check the {results}, then empty the Trash to free \
                         {size}."
                    ),
                    (Some(wait), Some(precaution)) => {
                        format!("{wait} Before you empty that to free {size}, {precaution}.")
                    }
                };
            }
        };
        text.to_owned()
    }
}

/// Says how files that weren't converted were left.
const fn as_before(files: usize, has_renamed: bool) -> &'static str {
    if has_renamed {
        one_or_many(
            files,
            "as it was, apart from its new name",
            "as they were, apart from any new names",
        )
    } else {
        one_or_many(files, "as it was", "as they were")
    }
}

fn extension_of(path: &Path) -> String {
    let extension = path.extension().unwrap_or_default();
    extension.to_string_lossy().to_lowercase()
}

fn write_stopped(page: &mut Page, cause: Interruption, lost: &Path) {
    let cause = match cause {
        Interruption::AskedToQuit => ", because converto was asked to quit".to_owned(),
        Interruption::CtrlC => String::new(),
        Interruption::Lost(_) => format!(", because {} disappeared", lost.display()),
        Interruption::TerminalClosed => ", because the terminal was closed".to_owned(),
    };
    page.say_at(STOPPED, Some(Style::Bold), &format!("Stopped early{cause}"));
}

/// Gives sentences on how to get back a folder that disappeared, and to finish a run that was cut
/// short.
fn next_steps(
    cut_short: Option<Interruption>,
    lost_folder: Option<&Path>,
    on: &str,
) -> Vec<String> {
    let mut sentences = Vec::new();
    if let Some(folder) = lost_folder
        && !matches!(cut_short, Some(Interruption::Lost(_)))
    {
        sentences.push(format!("{} has disappeared since then.", folder.display()));
    }
    let next = match (lost_folder, cut_short) {
        (None, None) => return sentences,
        (None, Some(_)) => format!("Run converto on {on}."),
        (Some(_), None) => "If its disk was disconnected, connect it, then check that nothing is \
                            missing."
            .to_owned(),
        (Some(_), Some(_)) => {
            format!("If its disk was disconnected, connect it. Then run converto on {on}.")
        }
    };
    sentences.push(next);
    sentences
}

fn compare(original_size: u64, result_size: Option<u64>) -> String {
    let Some(result_size) = result_size else {
        return "given up on early".to_owned();
    };
    let difference = result_size.abs_diff(original_size);
    let share = u128::from(difference) * 100 / u128::from(original_size.max(1));
    match (result_size.cmp(&original_size), share) {
        (Ordering::Equal, _) => "the same size".to_owned(),
        (Ordering::Greater, 0) => "less than 1% larger".to_owned(),
        (Ordering::Greater, _) => format!("{share}% larger"),
        (Ordering::Less, 0) => "less than 1% smaller".to_owned(),
        (Ordering::Less, _) => format!("only {share}% smaller"),
    }
}

/// Gives the title of a list of files that were skipped, for a reason whose files are listed.
const fn title_of_skipped(reason: SkipReason, count: usize) -> Option<&'static str> {
    match reason {
        SkipReason::NoRoom => Some("Skipped, because there wasn't enough free space"),
        SkipReason::ResultDiffers => Some(one_or_many(
            count,
            "Skipped, but its result may be out of date",
            "Skipped, but their results may be out of date",
        )),
        SkipReason::ResultUnclear => {
            Some("Skipped, because a result could be from another file with the same name")
        }
        _ => None,
    }
}

/// Completes a sentence that starts with how many files there are.
const fn describe_skipped(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::ActiveFormat => "with Active Format Description, which would be lost",
        SkipReason::AlreadyConverted => "already converted",
        SkipReason::AlreadyJpegXl => "already in JPEG XL",
        SkipReason::AlreadyLossy => "already in an efficient lossy format",
        SkipReason::Animated => "animated, and the animation would be lost",
        SkipReason::AudioFormat => "with audio in a format that can't be copied",
        SkipReason::AudioFormatChanges => "with audio that changes its format partway",
        SkipReason::AwaitsRepair => "that may be needed by a repair, which has to wait",
        SkipReason::Bmp(reason) => describe_skipped_bmp(reason),
        SkipReason::ClosedCaptions => "with closed captions in the picture, which would be lost",
        SkipReason::Cmyk => "in CMYK, which neither image encoder can read",
        SkipReason::ColoursDiffer => "with colours or HDR details that change partway, or disagree",
        SkipReason::ColoursIgnored => "with colours described in a way that macOS ignores",
        SkipReason::ColoursUnknown => "with no mention of what the colours are",
        SkipReason::ColoursUnsupported => "with colours that the chosen format can't describe",
        SkipReason::CompressedDescription => "with compressed track details that could hide edits",
        SkipReason::CoverArtFormat => "with cover art in a format that can't be copied",
        SkipReason::CurveForLosslessJxl => "with brightness macOS misreads in lossless JPEG XL",
        SkipReason::Damaged => "damaged",
        SkipReason::DamagedJpeg => "with a JPEG inside that may be damaged",
        SkipReason::DolbyVision => "in a kind of Dolby Vision that would be lost",
        SkipReason::DolbyVisionForH265 => {
            "in Dolby Vision without the screen it was made on, which H.265 needs but AV1 doesn't"
        }
        SkipReason::DynamicHdr => "in HDR10+ or a similar kind of HDR that would be lost",
        SkipReason::Edited => "with edits to speed, length, or sound that would be lost",
        SkipReason::Encrypted => "encrypted",
        SkipReason::ExtraPicture => {
            "with an extra picture, such as an HDR gain map, that would be lost"
        }
        SkipReason::GammaAndCoordinates => "with a gamma and colours macOS misreads in JPEG XL",
        SkipReason::HdrForWebP => "in HDR, which a WebP can't store",
        SkipReason::HiddenByEdit => {
            "with sound, subtitles, or chapters cut in a way that can't be copied"
        }
        SkipReason::ImagesLeftOut => "left out of this run, which only converts videos",
        SkipReason::Interlaced => "interlaced",
        SkipReason::IptcEncoding => "with IPTC details whose accents or symbols may be garbled",
        SkipReason::IptcUnreadable => {
            "with an IPTC caption or other details that can't be read or copied safely"
        }
        SkipReason::Linked => "played together with another MKV, such as an opening",
        SkipReason::LivePhoto => "in a Live Photo, whose two files belong together",
        SkipReason::LostMetadata => "with EXIF or XMP data that converto can't keep in this format",
        SkipReason::MissingExtension => "with no extension",
        SkipReason::MotionPhoto => "with a motion photo's video, which would be lost",
        SkipReason::NoHeicDecoder => "in HEIC, which the installed `heif-dec` can't decode",
        SkipReason::NoRoom => "too large for the free space, listed above",
        SkipReason::NoTools => "in TIFF or BMP, with `cjxl`, `djxl`, or `ffmpeg` missing or old",
        SkipReason::NoUsableName => "with no usable name for a result",
        SkipReason::NoVideoTrack => "with no video track",
        SkipReason::OddSizeForH265 => {
            "with an odd width or height, which H.265 can't store but recent versions of AV1's \
             encoder can (SVT-AV1 3 and later)"
        }
        SkipReason::OnlyInCloud => "only in the cloud",
        SkipReason::PictureShapeChanges => "with pixel shapes or rotations that change or disagree",
        SkipReason::PictureSizeChanges => "with a picture size that changes partway",
        SkipReason::PixelFormat => "with colours that aren't stored as 8-bit or 10-bit 4:2:0",
        SkipReason::PossibleLivePhotoInCloud => {
            "that may be in a Live Photo, part of which is only in the cloud"
        }
        SkipReason::PossibleLivePhotoUnread => "that may be in a Live Photo, but can't be checked",
        SkipReason::PossibleLivePhotoWithoutFfprobe => {
            "that may be in a Live Photo, which only `ffprobe` can tell"
        }
        SkipReason::PremultipliedOpacity => "with colours already multiplied by their opacity",
        SkipReason::ProfileForJxl => "with a colour profile that macOS may not open in JPEG XL",
        SkipReason::ResultDiffers => "with a result that may be out of date, listed above",
        SkipReason::ResultUnclear => "with a result that could be from another file, listed above",
        SkipReason::SeveralHardLinks => "with several hard links, so no space would be freed",
        SkipReason::SeveralVideoTracks => "with several video tracks",
        SkipReason::SeveralVideos => "with several videos in one file, where ffmpeg can miss some",
        SkipReason::SimilarLanguages => "with sound tracks that may be in the same language",
        SkipReason::SpecialPicture => {
            "with a transparent, stereo, 360°, or other special picture that would be lost"
        }
        SkipReason::SubtitleFormat => "with subtitles in a format that can't be copied",
        SkipReason::SubtitleLength => {
            "with subtitles that the installed ffmpeg can't time, but a newer one might"
        }
        SkipReason::SubtitleTimes => "with subtitles timed from before the video starts",
        SkipReason::Tiff(reason) => describe_skipped_tiff(reason),
        SkipReason::TooDeepForWebP => "with more than the 8 bits a channel that a WebP can store",
        SkipReason::TooLargeForWebP => "over 16,383 pixels a side, the most a WebP can store",
        SkipReason::TooPrecise => "with colours more precise than converto can keep",
        SkipReason::UnclearRotation => "with metadata that isn't clear about their rotation",
        SkipReason::UndecodableVideo => "that the installed ffmpeg can't decode",
        SkipReason::UnfamiliarExtension => "with an unfamiliar extension",
        SkipReason::UnidentifiedTrack => "with a track that ffmpeg can't identify",
        SkipReason::UnreadableVideo => "that ffprobe can't read, and may be damaged",
        SkipReason::UnrestorableJpeg => "with a JPEG inside that can't be restored",
        SkipReason::Unsupported => "in an unsupported format",
        SkipReason::UnsupportedHeic => "that would look different, or lose some details",
        SkipReason::UnsupportedImage => "in raw or AVIF, which converto can't convert",
        SkipReason::UnusualChapters => "with chapters that can't be copied, such as nested ones",
        SkipReason::UnusualSpeakers => "with audio for an unusual set of speakers",
        SkipReason::VideosLeftOut => "left out of this run, which only converts images",
    }
}

const fn describe_skipped_bmp(reason: BmpReason) -> &'static str {
    match reason {
        BmpReason::Compression => "in BMP, compressed in a way that may not decode exactly",
        BmpReason::Decodings => "in BMP, which two decoders didn't both read the same way",
        BmpReason::Opacity => "in BMP, with a fourth channel that may be opacity",
        BmpReason::SixteenBits => "in BMP, with 16 bits a pixel that may not decode exactly",
        BmpReason::TooLarge => "in BMP, with more pixels than ffmpeg can decode",
        BmpReason::Unusual => "in BMP, stored in a way that may not decode exactly",
    }
}

const fn describe_skipped_tiff(reason: TiffReason) -> &'static str {
    match reason {
        TiffReason::CaptionsDiffer => {
            "in TIFF, with captions or other details that differ between IPTC and XMP"
        }
        TiffReason::Channels => "in TIFF, with extra channels or unusual opacity",
        TiffReason::Colours => "in TIFF, in CMYK or other colours converto can't convert",
        TiffReason::Compression => "in TIFF, compressed in a way that may not decode exactly",
        TiffReason::Decodings => "in TIFF, which two decoders didn't both read the same way",
        TiffReason::Details => "in TIFF, with details that converto may not be able to keep",
        TiffReason::Layers => "in TIFF, with layers that would be lost",
        TiffReason::Levels => "in TIFF, with colours that aren't whole numbers of 8 or 16 bits",
        TiffReason::Pictures => "in TIFF, with several pages or pictures",
        TiffReason::Tiles => "in TIFF, stored in tiles that ffmpeg can decode wrongly",
        TiffReason::TooLarge => "in TIFF, with more pixels than ffmpeg can decode",
        TiffReason::Unusual => "in TIFF, stored in a way that may not decode exactly",
    }
}

pub const fn one_or_many(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

pub fn write_unreadable_folders(page: &mut Page, folder: &FoundFolder) {
    let unreadable = &folder.unreadable_folders;
    let rows = unreadable.iter().map(|UnreadableFolder { error, path }| {
        let name = name_in(&folder.path, path).to_string();
        (name, error.to_string())
    });
    let title = one_or_many(
        unreadable.len(),
        "Not opened, because it couldn't be read",
        "Not opened, because they couldn't be read",
    );
    write_list(page, Some(Style::Yellow), title, rows);
}

/// Counts what a run doesn't look in.
pub fn write_not_opened(page: &mut Page, folder: &FoundFolder) {
    let not_opened = not_opened(folder);
    let folders = one_or_many(not_opened, "folder not opened", "folders not opened");
    write_count(page, (Style::Grey, "○"), not_opened, folders);
    let closed = one_or_many(
        folder.closed_folders,
        "belongs to an app, a disc, or a camcorder",
        "belong to an app, a disc, or a camcorder",
    );
    write_detail(page, folder.closed_folders, closed);
    let repositories = one_or_many(folder.repositories, "Git repository", "Git repositories");
    write_detail(page, folder.repositories, repositories);
    let unreadable = folder.unreadable_folders.len();
    write_detail(page, unreadable, "couldn't be read, listed above");
}

pub fn not_opened(folder: &FoundFolder) -> usize {
    folder.closed_folders + folder.repositories + folder.unreadable_folders.len()
}

pub fn nothing_found(folder: &FoundFolder) -> String {
    // Any that are in a folder that wasn't opened are still here.
    let place = if not_opened(folder) == 0 {
        "here"
    } else {
        "found"
    };
    let nothing = format!("No {} {place}", kinds(folder.choices));
    let they_have = match folder.hard_linked {
        0 => return nothing,
        1 => "it has",
        _ => "they have",
    };
    format!(
        "{nothing}, apart from {} that would free no space, because {they_have} more than one name \
         on the disk (hard links)",
        grouped(folder.hard_linked)
    )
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
    use crate::cli::{Choices, ImageFormat, Misnamed, Mode, Originals};
    use crate::convert::SideEffects;
    use crate::exec::Watched;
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
            side_effects: SideEffects::default(),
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
                    cloud: None,
                    images: Some(ImageFormat::Jxl),
                    misnamed: Misnamed::Leave,
                    mode: Mode::Fast,
                    originals: Originals::Trash,
                    subfolders: Subfolders::Included,
                    tiffs_and_bmps: None,
                    videos: None,
                },
                closed_folders: 0,
                hard_linked: 0,
                path: "/Holiday".into(),
                repositories: 0,
                results: "/Holiday (converted)".into(),
                unreadable_folders: Vec::new(),
            }),
            interruption: None,
            lost_folder: None,
            misnamed: BTreeMap::new(),
            renames: BTreeMap::new(),
            time_taken: Some(Duration::from_mins(123)),
            trash_risk: TrashRisk::default(),
        }
    }

    fn edited() -> Displaced {
        Displaced::Edited {
            result: "/Holiday/.converto/3.jxl".into(),
            result_error: ErrorKind::AlreadyExists.into(),
        }
    }

    fn mixed_run() -> FinishedRun {
        let changed = Outcome::Converted {
            original_place: OriginalPlace::Trash,
            original_size: 5_000_000,
            result: "/Holiday/pier.mkv".into(),
            result_size: 1_000_000,
            side_effects: SideEffects {
                became_mkv: true,
                lossless_by_default: false,
                lost_hidden_data: true,
            },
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
                Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(edited()))),
            ),
            ("June/2.png", Outcome::Skipped(SkipReason::OnlyInCloud)),
            ("huge.png", Outcome::Skipped(SkipReason::NoRoom)),
            ("pier.mov", changed),
        ]);
        let folder = run.folder.as_mut().unwrap();
        folder.closed_folders = 1;
        folder.repositories = 2;
        folder.unreadable_folders.push(UnreadableFolder {
            error: ErrorKind::PermissionDenied.into(),
            path: "/Holiday/private".into(),
        });
        for name in ["broken.png", "large.png"] {
            let path = Path::new("/Holiday").join(name);
            let renamed = Ok(path.with_extension("jpg"));
            run.misnamed.insert(path.clone(), Format::Jpeg);
            run.renames.insert(path, renamed);
        }
        run
    }

    #[test]
    fn a_folder_has_its_lists_first_and_its_totals_last() {
        assert_eq!(
            mixed_run().summary(terminal(200)).join("\n"),
            "\
◇  Left as they were, apart from any new names, because the results weren't enough smaller
│  June/a photo of the harbour.png                 the same size
│  large.png (now “large.jpg”)                     only 8% smaller
│
◇  Failed, and left as it was, apart from its new name
│  broken.png (now “broken.jpg”)
│    a file couldn't be read or written: no storage space
│
◇  Failed, and needs sorting out
│  lost.png
│    the result couldn't be put in place (entity already exists). The original is in its place,
│    but it changed after it was converted, so the result was kept. It is
│    /Holiday/.converto/3.jxl
│
◇  Skipped, because there wasn't enough free space
│  huge.png
│
◇  Not opened, because it couldn't be read
│  private                                         permission denied
│
◆  Saved 6.0 MB (75%) in 2 h 3 min
│  8.0 MB is now 2.0 MB. Before you empty the Trash to free 8.0 MB, check the results, and take
│  out any originals of the files that failed or couldn't be repaired.
│
│  ✓      2  converted
│            1 video lost a hidden data track, such as motion data
│            1 video became MKV, which QuickTime can't open
│  −      2  left as they were, apart from any new names, listed above
│  ✗      2  failed, listed above
│  ○      4  skipped
│            2 only in the cloud
│            1 damaged
│            1 too large for the free space, listed above
│  ○      4  folders not opened
│            1 belongs to an app, a disc, or a camcorder
│            2 Git repositories
│            1 couldn't be read, listed above
│
│  2 files were renamed from .png to .jpg.
└"
        );
    }

    #[test]
    fn every_part_of_the_summary_wraps_in_a_narrow_terminal() {
        assert_eq!(
            mixed_run().summary(terminal(36)).join("\n"),
            "\
◇  Left as they were, apart from any
│  new names, because the results
│  weren't enough smaller
│  June/a photo of the harbour.png
│    the same size
│  large.png (now “large.jpg”)
│    only 8% smaller
│
◇  Failed, and left as it was, apart
│  from its new name
│  broken.png (now “broken.jpg”)
│    a file couldn't be read or
│    written: no storage space
│
◇  Failed, and needs sorting out
│  lost.png
│    the result couldn't be put in
│    place (entity already exists).
│    The original is in its place,
│    but it changed after it was
│    converted, so the result was
│    kept. It is
│    /Holiday/.converto/3.jxl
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
│  8.0 MB is now 2.0 MB. Before you
│  empty the Trash to free 8.0 MB,
│  check the results, and take out
│  any originals of the files that
│  failed or couldn't be repaired.
│
│  ✓      2  converted
│            1 video lost a hidden
│            data track, such as
│            motion data
│            1 video became MKV,
│            which QuickTime can't
│            open
│  −      2  left as they were,
│            apart from any new
│            names, listed above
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
│
│  2 files were renamed from .png to
│  .jpg.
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
        run.interruption = Some(Interruption::Lost(Watched::Target));
        run.lost_folder = Some("/Holiday".into());

        assert_eq!(
            run.summary(Look::Plain).join("\n"),
            "\
Stopped early, because /Holiday disappeared
The results are 6.0 kB smaller (75%) in 2 h 3 min
  They take up 2.0 kB, in “Holiday (converted)”, which holds only converted files. The originals were kept, so nothing is freed yet.

  ✓      2  converted
  ■      2  not reached

  If its disk was disconnected, connect it. Then run converto on this folder again to do the rest."
        );
    }

    #[test]
    fn a_folder_that_may_be_in_the_trash_is_looked_for_before_that_is_emptied() {
        let trashed = || ("beach.png", converted(OriginalPlace::Trash, 3000, 1000));
        let mut finished = folder_run([trashed()]);
        let mut interrupted = folder_run([trashed(), ("1.png", Outcome::NotReached)]);
        interrupted.interruption = Some(Interruption::CtrlC);
        for run in [&mut finished, &mut interrupted] {
            run.lost_folder = Some("/Holiday".into());
        }

        assert_eq!(
            finished.summary(Look::Plain).join("\n"),
            "\
Saved 2.0 kB (66%) in 2 h 3 min
  3.0 kB is now 1.0 kB. Don't empty the Trash until “Holiday” is back where it was, with every result in it. It may be in the Trash itself. Once it's back, check the result, then empty the Trash to free 3.0 kB.

  ✓      1  converted

  /Holiday has disappeared since then. If its disk was disconnected, connect it, then check that nothing is missing."
        );
        assert_eq!(
            interrupted.summary(Look::Plain).join("\n"),
            "\
Stopped early
Saved 2.0 kB (66%) in 2 h 3 min
  3.0 kB is now 1.0 kB. Don't empty the Trash until “Holiday” is back where it was, with every result in it. It may be in the Trash itself. Once it's back, check the result, then empty the Trash to free 3.0 kB.

  ✓      1  converted
  ■      1  not reached

  /Holiday has disappeared since then. If its disk was disconnected, connect it. Then run converto on this folder again to do the rest."
        );
    }

    #[test]
    fn a_single_file_gets_a_line_or_two() {
        let safe = TrashRisk::default();
        for (outcome, trash_risk, interruption, summary) in [
            (
                converted(OriginalPlace::Trash, 3000, 1000),
                safe,
                None,
                "\
Saved 2.0 kB (66%) in 12 s
  beach.png became “beach.jxl”, which takes up 1.0 kB. Check the result, then empty the Trash to free 3.0 kB.",
            ),
            (
                converted(OriginalPlace::Trash, 3000, 1000),
                TrashRisk {
                    may_share_original: true,
                    ..safe
                },
                None,
                "\
Saved 2.0 kB (66%) in 12 s
  beach.png became “beach.jxl”, which takes up 1.0 kB. Before you empty the Trash to free 3.0 kB, check the result, and copy any originals that are back in their places to another folder.",
            ),
            (
                converted(OriginalPlace::Trash, 3000, 1000),
                TrashRisk {
                    may_have_only_copy: true,
                    ..safe
                },
                None,
                "\
Saved 2.0 kB (66%) in 12 s
  beach.png became “beach.jxl”, which takes up 1.0 kB. Before you empty the Trash to free 3.0 kB, check the result, and take out any originals of the files that failed or couldn't be repaired.",
            ),
            (
                converted(OriginalPlace::Kept, 3000, 1000),
                safe,
                Some(Interruption::Lost(Watched::Target)),
                "\
The result is 2.0 kB smaller (66%) in 12 s
  beach.png became “beach.jxl” beside it, which takes up 1.0 kB. /Holiday has disappeared since then. If its disk was disconnected, connect it, then check that nothing is missing. The original was kept, so nothing is freed yet.",
            ),
            (
                dropped(1000, 1030),
                safe,
                None,
                "\
Nothing saved
  beach.png was left as it was, because its result was 3% larger.",
            ),
            (
                Outcome::NotReached,
                safe,
                Some(Interruption::TerminalClosed),
                "\
Stopped early, because the terminal was closed
  Nothing saved. beach.png wasn't converted. Run converto on this file again.",
            ),
            (
                Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(edited()))),
                safe,
                Some(Interruption::AskedToQuit),
                "\
Stopped early, because converto was asked to quit
  Nothing saved. beach.png failed: the result couldn't be put in place (entity already exists). The original is in its place, but it changed after it was converted, so the result was kept. It is /Holiday/.converto/3.jxl. Run converto on this file again.",
            ),
        ] {
            let run = FinishedRun {
                ended: vec![("/Holiday/beach.png".into(), outcome)],
                folder: None,
                interruption,
                lost_folder: (interruption == Some(Interruption::Lost(Watched::Target)))
                    .then(|| "/Holiday".into()),
                misnamed: BTreeMap::new(),
                renames: BTreeMap::new(),
                time_taken: Some(Duration::from_secs(12)),
                trash_risk,
            };
            assert_eq!(run.summary(Look::Plain).join("\n"), summary);
        }
    }
}

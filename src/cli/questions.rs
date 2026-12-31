use std::collections::BTreeMap;
use std::path::Path;

use super::estimating::{Estimating, Shown};
use super::{Cloud, Flags, ImageFormat, Misnamed, Mode, Only, Originals, VideoFormat};
use crate::offer::{Offer, Purpose, Tally};
use crate::report::{bytes, describe_in_cloud, describe_low_memory, files};
use crate::run::RunError;
use crate::scan::{ImageGroup, Kind};
use crate::tools::ToolError;

/// What a question is about, in the order they're asked.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Topic {
    Kinds,
    Cloud,
    Images,
    TiffsAndBmps,
    Videos,
    Originals,
    Misnamed,
    Mode,
}

impl Topic {
    pub const ALL: [Self; 8] = [
        Self::Kinds,
        Self::Cloud,
        Self::Images,
        Self::TiffsAndBmps,
        Self::Videos,
        Self::Originals,
        Self::Misnamed,
        Self::Mode,
    ];
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Answer {
    Cloud(Cloud),
    Images(ImageFormat),
    /// Both kinds, unless it's only one.
    Kinds(Option<Only>),
    Misnamed(Misnamed),
    Mode(Mode),
    Originals(Originals),
    TiffsAndBmps(ImageFormat),
    Videos(VideoFormat),
}

impl Answer {
    const fn image_format(self) -> Option<(ImageGroup, ImageFormat)> {
        match self {
            Self::Images(format) => Some((ImageGroup::Others, format)),
            Self::TiffsAndBmps(format) => Some((ImageGroup::TiffsAndBmps, format)),
            _ => None,
        }
    }

    pub fn apply_to(self, flags: Flags) -> Flags {
        match self {
            Self::Cloud(cloud) => Flags {
                cloud: Some(cloud),
                ..flags
            },
            Self::Images(format) => Flags {
                images: Some(format),
                ..flags
            },
            Self::Kinds(only) => Flags { only, ..flags },
            Self::Misnamed(misnamed) => Flags {
                misnamed: Some(misnamed),
                ..flags
            },
            Self::Mode(mode) => Flags {
                mode: Some(mode),
                ..flags
            },
            Self::Originals(originals) => Flags {
                originals: Some(originals),
                ..flags
            },
            Self::TiffsAndBmps(format) => Flags {
                tiffs_and_bmps: Some(format),
                ..flags
            },
            Self::Videos(format) => Flags {
                videos: Some(format),
                ..flags
            },
        }
    }

    /// How it's shown once it's been given.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cloud(Cloud::Download) => "Download",
            Self::Cloud(Cloud::Leave) => "Leave there",
            Self::Images(format) | Self::TiffsAndBmps(format) => match format {
                ImageFormat::Jxl => "JPEG XL",
                ImageFormat::JxlLossless => "JPEG XL lossless",
                ImageFormat::Webp => "WebP",
            },
            Self::Kinds(None) => "Images and videos",
            Self::Kinds(Some(Only::Images)) => "Only images",
            Self::Kinds(Some(Only::Videos)) => "Only videos",
            Self::Misnamed(Misnamed::Leave) => "Leave",
            Self::Misnamed(Misnamed::Rename) => "Rename",
            Self::Mode(Mode::Fast) => "Fast",
            Self::Mode(Mode::Gentle) => "Gentle",
            Self::Originals(Originals::Delete) => "Delete permanently",
            Self::Originals(Originals::Keep) => "Keep",
            Self::Originals(Originals::Trash) => "Move to the Trash",
            Self::Videos(VideoFormat::Av1) => "AV1",
            Self::Videos(VideoFormat::H265) => "H.265",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Choice {
    /// Nothing if it stops the run.
    pub answer: Option<Answer>,
    pub detail: String,
    pub estimate: Option<Shown>,
    pub label: String,
    /// What to say while it's highlighted, and once it's chosen.
    pub warning: Option<String>,
}

impl Choice {
    fn new(answer: Answer, detail: impl Into<String>) -> Self {
        Self {
            answer: Some(answer),
            detail: detail.into(),
            estimate: None,
            label: answer.name().to_owned(),
            warning: None,
        }
    }

    fn stop() -> Self {
        Self {
            answer: None,
            detail: "Nothing is converted or deleted".to_owned(),
            estimate: None,
            label: "Stop, and leave everything as it is".to_owned(),
            warning: None,
        }
    }

    /// Whether it loses files for good.
    pub fn is_permanent(&self) -> bool {
        self.answer == Some(Answer::Originals(Originals::Delete))
    }
}

/// A question with at least one choice, whose first is highlighted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Question {
    /// What to say about the estimates beside the choices.
    pub about_estimates: Option<String>,
    pub choices: Vec<Choice>,
    /// How many images there are to download, which the estimates can't count.
    pub downloads: usize,
    /// Why any choice was left out.
    pub notes: Vec<String>,
    /// What stands before its answer.
    pub subject: &'static str,
    pub title: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Answered {
    pub answer: Answer,
    pub notes: Vec<String>,
    /// How much it was said to save.
    pub saving: Option<String>,
    pub subject: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Next {
    /// The answer is known already.
    Answered(Answered),
    Ask(Question),
    /// It makes no difference to this run.
    LeaveOut,
}

impl Question {
    /// The formats to choose between, and the images they're for, if it's about images.
    pub fn image_formats(&self) -> Option<(ImageGroup, Vec<ImageFormat>)> {
        let answers = self.choices.iter().filter_map(|choice| choice.answer);
        let (groups, formats): (Vec<_>, Vec<_>) = answers.filter_map(Answer::image_format).unzip();
        groups.first().map(|&group| (group, formats))
    }

    pub fn show_estimates(&mut self, estimating: &Estimating, images: Tally) {
        let mut about = estimating.describe(images);
        if self.downloads > 0 && matches!(estimating, Estimating::Done(Some(_))) {
            about += " Images that are only in the cloud aren't counted.";
        }
        self.about_estimates = Some(about);
        for choice in &mut self.choices {
            let format = choice.answer.and_then(Answer::image_format);
            choice.estimate = format.and_then(|(_, format)| estimating.beside(format));
        }
    }

    /// Answers itself if there's nothing to choose between.
    fn settle(self) -> Next {
        match self.choices.as_slice() {
            &[
                Choice {
                    answer: Some(answer),
                    ..
                },
            ] => Next::Answered(self.answered(answer)),
            _ => Next::Ask(self),
        }
    }

    pub fn answered(self, answer: Answer) -> Answered {
        let mut choices = self.choices.iter();
        let chosen = choices.find(|choice| choice.answer == Some(answer));
        let estimate = chosen.and_then(|choice| choice.estimate.as_ref());
        let warning = chosen.and_then(|choice| choice.warning.clone());
        Answered {
            answer,
            notes: self.notes.into_iter().chain(warning).collect(),
            saving: estimate.and_then(Shown::saving),
            subject: self.subject,
        }
    }
}

/// Finds what to do about a topic, given the choices made so far.
pub fn next(topic: Topic, so_far: Flags, offer: &Offer) -> Result<Next, RunError> {
    match topic {
        // Reading the videos can find that there's nothing to convert after all.
        Topic::Mode | Topic::Originals if !converts_something(so_far, offer) => Ok(Next::LeaveOut),
        Topic::Cloud => Ok(cloud(so_far, offer)),
        Topic::Images => {
            let next = images(ImageGroup::Others, so_far, offer)?;
            // Done now, so that no missing tool or long wait comes after an image question.
            images(ImageGroup::TiffsAndBmps, so_far, offer)?;
            videos(so_far, offer)?;
            Ok(next)
        }
        Topic::Kinds => Ok(kinds(so_far, offer)),
        Topic::Misnamed => misnamed(so_far, offer),
        Topic::Mode => Ok(mode(so_far, offer)),
        Topic::Originals => Ok(originals(so_far, offer)),
        Topic::TiffsAndBmps => images(ImageGroup::TiffsAndBmps, so_far, offer),
        Topic::Videos => videos(so_far, offer),
    }
}

fn given(subject: &'static str, answer: Answer) -> Next {
    Next::Answered(Answered {
        answer,
        notes: Vec::new(),
        saving: None,
        subject,
    })
}

/// The files of a kind that will be downloaded.
fn downloads(kind: Kind, so_far: Flags, offer: &Offer) -> Tally {
    if so_far.cloud == Some(Cloud::Download) && so_far.include(kind) {
        return offer.found.tally_in_cloud(kind);
    }
    Tally::default()
}

fn kinds(so_far: Flags, offer: &Offer) -> Next {
    const SUBJECT: &str = "What to convert";
    if offer.is_for_one_file {
        return Next::LeaveOut;
    }
    if so_far.only.is_some() {
        return given(SUBJECT, Answer::Kinds(so_far.only));
    }
    let tallies = [Kind::Image, Kind::Video].map(|kind| {
        let in_cloud = offer.found.tally_in_cloud(kind).files;
        (offer.found.tally(kind), in_cloud)
    });
    let has_image_format = so_far.images.or(so_far.tiffs_and_bmps).is_some();
    let has_both_formats = has_image_format && so_far.videos.is_some();
    if has_both_formats || tallies.iter().any(|(here, cloud)| here.files + cloud == 0) {
        return Next::LeaveOut;
    }
    let [(images, cloud_images), (videos, cloud_videos)] = tallies;
    let describe = |here: Tally, in_cloud, name| {
        let here =
            (here.files > 0).then(|| format!("{}, {}", files(here.files, name), bytes(here.bytes)));
        match (here, in_cloud) {
            (None, in_cloud) => format!("{}, only in the cloud", files(in_cloud, name)),
            (Some(here), 0) => here,
            (Some(here), in_cloud) => format!("{here}, and {in_cloud} more in the cloud"),
        }
    };
    let in_all = match (offer.found.bytes(), cloud_images + cloud_videos) {
        (_, 0) => format!("{} in all", bytes(offer.found.bytes())),
        (0, in_cloud) => format!("{}, only in the cloud", files(in_cloud, "file")),
        (here, in_cloud) => format!("{} in all, and {in_cloud} more in the cloud", bytes(here)),
    };
    Next::Ask(Question {
        about_estimates: None,
        choices: vec![
            Choice::new(Answer::Kinds(None), in_all),
            Choice::new(
                Answer::Kinds(Some(Only::Images)),
                describe(images, cloud_images, "image"),
            ),
            Choice::new(
                Answer::Kinds(Some(Only::Videos)),
                describe(videos, cloud_videos, "video"),
            ),
        ],
        downloads: 0,
        notes: Vec::new(),
        subject: SUBJECT,
        title: "What should converto convert?".to_owned(),
    })
}

fn cloud(so_far: Flags, offer: &Offer) -> Next {
    const SUBJECT: &str = "Cloud-only files";
    let kinds = [Kind::Image, Kind::Video].into_iter();
    let in_cloud = kinds
        .filter(|&kind| so_far.include(kind))
        .map(|kind| offer.found.tally_in_cloud(kind))
        .fold(Tally::default(), Tally::and);
    if in_cloud.files == 0 {
        return Next::LeaveOut;
    }
    if let Some(cloud) = so_far.cloud {
        return given(SUBJECT, Answer::Cloud(cloud));
    }
    let (them, once_downloaded) = if in_cloud.files == 1 {
        ("it", "It stays downloaded, whatever becomes of it")
    } else {
        (
            "them",
            "Each one downloads when its turn comes, and stays downloaded",
        )
    };
    let choice = |cloud, verb, detail| Choice {
        label: format!("{verb} {them}"),
        ..Choice::new(Answer::Cloud(cloud), detail)
    };
    Next::Ask(Question {
        about_estimates: None,
        choices: vec![
            choice(
                Cloud::Leave,
                "Leave",
                "Convert only what's already on this computer",
            ),
            choice(Cloud::Download, "Download", once_downloaded),
        ],
        downloads: 0,
        notes: Vec::new(),
        subject: SUBJECT,
        title: format!(
            "{} only in the cloud. Download {them}?",
            describe_in_cloud(in_cloud)
        ),
    })
}

fn images(group: ImageGroup, so_far: Flags, offer: &Offer) -> Result<Next, RunError> {
    const MARKED_LOSE_DETAIL: &str = "Lossless JPEG XLs that converto made from TIFFs or BMPs \
        lose a little detail if they become this.";

    if !so_far.include(Kind::Image) {
        return Ok(Next::LeaveOut);
    }
    let downloads = match so_far.cloud {
        Some(Cloud::Download) => offer.found.tally_of_group_in_cloud(group).files,
        Some(Cloud::Leave) | None => 0,
    };
    let files = offer.found.tally_in_group(group).files + downloads;
    let (marked, maybe_marked) = match (group, so_far.cloud) {
        (ImageGroup::Others, _) => (0, 0),
        (ImageGroup::TiffsAndBmps, Some(Cloud::Download)) => {
            (offer.found.marked_results, offer.found.cloud_jpeg_xls)
        }
        (ImageGroup::TiffsAndBmps, _) => (offer.found.marked_results, 0),
    };
    let (subject, title) = match (group, files) {
        (_, 0) => return Ok(Next::LeaveOut),
        (ImageGroup::Others, 1) => ("Image", "Which format for the image?"),
        (ImageGroup::Others, _) => ("Images", "Which format for the images?"),
        (ImageGroup::TiffsAndBmps, 1) if marked == files => (
            "Lossless JPEG XL",
            "Which format for the lossless JPEG XL that was made from a TIFF or BMP?",
        ),
        (ImageGroup::TiffsAndBmps, _) if marked == files => (
            "Lossless JPEG XLs",
            "Which format for the lossless JPEG XLs that were made from TIFFs or BMPs?",
        ),
        (ImageGroup::TiffsAndBmps, _) => ("TIFFs and BMPs", "Which format for TIFFs and BMPs?"),
    };
    let answer = match group {
        ImageGroup::Others => Answer::Images,
        ImageGroup::TiffsAndBmps => Answer::TiffsAndBmps,
    };
    let formats = so_far
        .image_format(group)
        .map_or(ImageFormat::offered_for(group).to_vec(), |format| {
            vec![format]
        });
    let checked = formats.into_iter().map(|format| {
        let mut choice = Choice::new(
            answer(format),
            match format {
                ImageFormat::Jxl => "Looks the same. Opens in Apple apps and most new browsers",
                ImageFormat::JxlLossless if marked == files => "Changes nothing",
                ImageFormat::JxlLossless => "Keeps every pixel exactly",
                ImageFormat::Webp => "Looks the same. Opens almost everywhere",
            },
        );
        let loses_detail = format != ImageFormat::JxlLossless
            && (maybe_marked > 0 || marked > 0 && (offer.converts_marked_results)(format));
        if loses_detail {
            choice.warning = Some(MARKED_LOSE_DETAIL.to_owned());
        }
        (
            choice,
            (offer.check_image_tools)(group, format, so_far.cloud),
        )
    });
    let offered = Offered::new(checked);
    if offered.choices.is_empty() {
        return Err(match <[_; 1]>::try_from(offered.missing) {
            Ok([only]) => only.into(),
            Err(several) => RunError::NoImageFormat(several),
        });
    }
    let question = Question {
        downloads,
        ..offered.question(subject, title)
    };
    Ok(question.settle())
}

fn videos(so_far: Flags, offer: &Offer) -> Result<Next, RunError> {
    let formats = so_far
        .videos
        .map_or(VideoFormat::OFFERED.to_vec(), |format| vec![format]);
    let here = if has_videos_here(so_far, offer) {
        (offer.read_videos)(&formats)?.files
    } else {
        0
    };
    let (subject, title) = match here + downloads(Kind::Video, so_far, offer).files {
        0 => return Ok(Next::LeaveOut),
        1 => ("Video", "Which format for the video?"),
        _ => ("Videos", "Which format for the videos?"),
    };
    let checked = formats.into_iter().map(|format| {
        let low_memory = (offer.find_low_memory)(format);
        let detail = match format {
            VideoFormat::Av1 => "Similar size, much faster to convert, needs newer devices",
            VideoFormat::H265 => "Plays on almost any recent device",
        };
        let choice = Choice {
            warning: low_memory.map(|low| describe_low_memory(&low)),
            ..Choice::new(Answer::Videos(format), detail)
        };
        (choice, (offer.check_video_tools)(format))
    });
    let offered = Offered::new(checked);
    if offered.choices.is_empty() {
        return Err(match <[_; 1]>::try_from(offered.missing) {
            Ok([only]) => only.into(),
            Err(_) => RunError::NoVideoFormat,
        });
    }
    Ok(offered.question(subject, title).settle())
}

/// Whether finding out about a topic takes as long as reading every video.
pub fn reads_videos(topic: Topic, so_far: Flags, offer: &Offer) -> bool {
    topic == Topic::Images && has_videos_here(so_far, offer)
}

/// Whether there are videos here to read, though it may be that none can be converted.
fn has_videos_here(so_far: Flags, offer: &Offer) -> bool {
    so_far.include(Kind::Video) && offer.found.videos.files > 0
}

/// Whether the choices so far convert anything, whatever comes after them.
fn converts_something(so_far: Flags, offer: &Offer) -> bool {
    let has_images = || {
        let mut groups = ImageGroup::ALL.into_iter();
        so_far.include(Kind::Image)
            && groups.any(|group| {
                let format = so_far.image_format(group);
                format.is_some_and(|format| (offer.count_images)(group, format).files > 0)
            })
    };
    let has_videos = || {
        let format = so_far.videos;
        format.is_some_and(|format| {
            (offer.read_videos)(&[format]).is_ok_and(|videos| videos.files > 0)
        })
    };
    let has_downloads = || {
        let kinds = [Kind::Image, Kind::Video];
        kinds.map(|kind| downloads(kind, so_far, offer).files) != [0, 0]
    };
    has_images() || has_downloads() || (has_videos_here(so_far, offer) && has_videos())
}

/// The formats that the installed tools can write, and why the others are left out.
struct Offered {
    choices: Vec<Choice>,
    /// Each problem once, however many formats it leaves out.
    missing: Vec<ToolError>,
    notes: Vec<String>,
}

impl Offered {
    fn new(checked: impl IntoIterator<Item = (Choice, Result<(), ToolError>)>) -> Self {
        let mut choices = Vec::new();
        let mut missing = Vec::new();
        let mut left_out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (choice, tools) in checked {
            let Err(error) = tools else {
                choices.push(choice);
                continue;
            };
            let formats = left_out.entry(error.to_string()).or_default();
            if formats.is_empty() {
                missing.push(error);
            }
            formats.push(choice.label);
        }
        let notes = left_out.into_iter().map(|(reason, formats)| {
            let verb = if formats.len() == 1 {
                "isn't"
            } else {
                "aren't"
            };
            format!("{} {verb} offered, because {reason}", formats.join(" and "))
        });
        Self {
            choices,
            missing,
            notes: notes.collect(),
        }
    }

    fn question(self, subject: &'static str, title: &str) -> Question {
        Question {
            about_estimates: None,
            choices: self.choices,
            downloads: 0,
            notes: self.notes,
            subject,
            title: title.to_owned(),
        }
    }
}

fn originals(so_far: Flags, offer: &Offer) -> Next {
    let (subject, title) = if offer.is_for_one_file {
        ("Original", "What should happen to the original?")
    } else {
        ("Originals", "What should happen to the originals?")
    };
    if let Some(originals) = so_far.originals {
        return given(subject, Answer::Originals(originals));
    }

    let mut choices = Vec::new();
    let mut notes = Vec::new();
    match &offer.keeping {
        Ok(()) => choices.push(keep(offer)),
        Err(error) => notes.push(format!("Keeping them isn't offered, because {error}")),
    }
    match &offer.removing {
        None => {}
        Some(Ok(Originals::Trash)) => choices.insert(0, trash(offer)),
        Some(Ok(_)) => {
            if choices.is_empty() {
                choices.push(Choice::stop());
            }
            choices.push(delete(offer));
        }
        Some(Err(error)) => notes.push(error.to_string()),
    }
    Question {
        about_estimates: None,
        choices,
        downloads: 0,
        notes,
        subject,
        title: title.to_owned(),
    }
    .settle()
}

fn keep(offer: &Offer) -> Choice {
    let name = |path: &Path| {
        let name = path.file_name().unwrap_or(path.as_os_str());
        name.to_string_lossy().into_owned()
    };
    let (label, detail) = if offer.is_for_one_file {
        (
            "Keep the original",
            "The result goes beside it, with “(converted)” in its name".to_owned(),
        )
    } else {
        let place = if offer.results.starts_with(offer.target) {
            "at the top of this disk"
        } else {
            "beside this folder"
        };
        (
            "Keep the originals",
            format!("Results go {place}, in “{}”", name(offer.results)),
        )
    };
    Choice {
        label: label.to_owned(),
        ..Choice::new(Answer::Originals(Originals::Keep), detail)
    }
}

fn trash(offer: &Offer) -> Choice {
    Choice::new(Answer::Originals(Originals::Trash), once_checked(offer))
}

fn delete(offer: &Offer) -> Choice {
    let label = if offer.is_for_one_file {
        "Delete the original permanently (this disk has no Trash)"
    } else {
        "Delete originals permanently (this disk has no Trash)"
    };
    Choice {
        label: label.to_owned(),
        ..Choice::new(Answer::Originals(Originals::Delete), once_checked(offer))
    }
}

const fn once_checked(offer: &Offer) -> &'static str {
    if offer.is_for_one_file {
        "Once its result passes every check"
    } else {
        "Each one goes once its result passes every check"
    }
}

fn misnamed(so_far: Flags, offer: &Offer) -> Result<Next, RunError> {
    const SUBJECT: &str = "Wrong extensions";
    let renamable = (offer.count_misnamed)(so_far)?;
    if renamable.files == 0 {
        return Ok(Next::LeaveOut);
    }
    if let Some(misnamed) = so_far.misnamed {
        return Ok(given(SUBJECT, Answer::Misnamed(misnamed)));
    }
    let (them, names) = if renamable.files == 1 {
        ("it", "name")
    } else {
        ("them", "names")
    };
    let which = match (renamable.may_be_converted, renamable.files) {
        (false, _) => them,
        (true, 1) => "it if it isn't converted",
        (true, _) => "any that aren't converted",
    };
    let choice = |misnamed, verb, detail| Choice {
        label: format!("{verb} {them}"),
        ..Choice::new(Answer::Misnamed(misnamed), detail)
    };
    Ok(Next::Ask(Question {
        about_estimates: None,
        choices: vec![
            choice(
                Misnamed::Leave,
                "Leave",
                format!("The {names} won't change"),
            ),
            choice(
                Misnamed::Rename,
                "Rename",
                format!(
                    "Photo catalogues, edits, and links that use the old {names} may stop finding \
                     {them}"
                ),
            ),
        ],
        downloads: 0,
        notes: Vec::new(),
        subject: SUBJECT,
        title: format!(
            "{} with the wrong extension can be renamed. Rename {which}?",
            files(renamable.files, "file")
        ),
    }))
}

fn mode(so_far: Flags, offer: &Offer) -> Next {
    const SUBJECT: &str = "Mode";
    if let Some(mode) = so_far.mode {
        return given(SUBJECT, Answer::Mode(mode));
    }
    if offer.purpose == Purpose::Preview {
        return Next::LeaveOut;
    }
    Question {
        about_estimates: None,
        choices: Mode::OFFERED
            .map(|mode| {
                Choice::new(
                    Answer::Mode(mode),
                    match mode {
                        Mode::Fast => "Finishes soonest, but other heavy work may slow down",
                        Mode::Gentle => {
                            "Takes about 3 to 4 times as long, and other work barely slows down"
                        }
                    },
                )
            })
            .to_vec(),
        downloads: 0,
        notes: Vec::new(),
        subject: SUBJECT,
        title: "How hard should converto work?".to_owned(),
    }
    .settle()
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;
    use crate::exec::Installed;
    use crate::memory::LowMemory;
    use crate::offer::{Choose, Found, Renamable, Tally};
    use crate::replace::WorkFolderError;
    use crate::scan::Subfolders;
    use crate::tools::Tool;

    const NONE: Flags = Flags {
        cloud: None,
        images: None,
        misnamed: None,
        mode: None,
        only: None,
        originals: None,
        subfolders: Subfolders::Included,
        tiffs_and_bmps: None,
        videos: None,
    };
    const SOME: Tally = Tally {
        bytes: 5_000_000,
        files: 2,
    };
    const NO_FILES: Tally = Tally { bytes: 0, files: 0 };
    const BOTH: Found = Found {
        cloud_images: NO_FILES,
        cloud_jpeg_xls: 0,
        cloud_tiffs_and_bmps: NO_FILES,
        cloud_videos: NO_FILES,
        images: SOME,
        marked_results: 0,
        tiffs_and_bmps: NO_FILES,
        videos: SOME,
    };

    fn offer(found: Found, exec: &Installed) -> Offer<'_> {
        Offer {
            check_image_tools: &|_, _, _| Ok(()),
            check_video_tools: &|_| Ok(()),
            converts_marked_results: &|_| false,
            count_images: &|_, _| SOME,
            count_misnamed: &|_| Ok(Renamable::default()),
            estimate_images: &|_, _, _, _| None,
            exec,
            find_low_memory: &|_| None,
            found,
            is_for_one_file: false,
            keeping: Ok(()),
            low_space: None,
            purpose: Purpose::Convert,
            read_videos: &|_| Ok(SOME),
            removing: Some(Ok(Originals::Trash)),
            results: Path::new("/Holiday (converted)"),
            target: Path::new("/Holiday"),
        }
    }

    /// The answers a question offers, in order, or the one it already has.
    fn answers(next: Next) -> Vec<Option<Answer>> {
        match next {
            Next::Answered(answered) => vec![Some(answered.answer)],
            Next::Ask(question) => {
                let choices = question.choices.into_iter();
                choices.map(|choice| choice.answer).collect()
            }
            Next::LeaveOut => Vec::new(),
        }
    }

    fn missing<T>(tool: Tool) -> Result<T, ToolError> {
        Err(ToolError::Missing { tool })
    }

    #[test]
    fn what_to_convert_is_asked_only_if_a_folder_has_both_kinds_and_a_format_is_open() {
        let exec = Installed::default();
        let only_images = Found {
            images: SOME,
            ..Found::default()
        };
        let one_format = Flags {
            images: Some(ImageFormat::Webp),
            ..NONE
        };
        let both_formats = Flags {
            videos: Some(VideoFormat::Av1),
            ..one_format
        };
        let only_tiffs = Found {
            images: NO_FILES,
            tiffs_and_bmps: SOME,
            ..BOTH
        };
        let format_for_tiffs = Flags {
            images: None,
            tiffs_and_bmps: Some(ImageFormat::Webp),
            ..both_formats
        };
        let is_asked = |found, flags| matches!(kinds(flags, &offer(found, &exec)), Next::Ask(_));

        assert!(is_asked(BOTH, NONE));
        assert!(is_asked(BOTH, one_format));
        assert!(!is_asked(BOTH, both_formats));
        assert!(!is_asked(only_tiffs, format_for_tiffs));
        assert!(!is_asked(only_images, NONE));
    }

    #[test]
    fn a_format_is_left_out_with_the_reason_if_a_tool_it_needs_is_missing() {
        let exec = Installed::default();
        let offer = Offer {
            check_video_tools: &|format| match format {
                VideoFormat::Av1 => missing(Tool::Ffmpeg),
                VideoFormat::H265 => Ok(()),
            },
            ..offer(BOTH, &exec)
        };

        let Ok(Next::Answered(Answered { answer, notes, .. })) = videos(NONE, &offer) else {
            panic!("one choice answers itself");
        };
        assert_eq!(answer, Answer::Videos(VideoFormat::H265));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].starts_with("AV1 isn't offered, because `ffmpeg` isn't installed"));

        let av1 = Flags {
            videos: Some(VideoFormat::Av1),
            ..NONE
        };
        assert!(matches!(videos(av1, &offer), Err(RunError::Tool(_))));

        let none = Offer {
            check_image_tools: &|_, _, _| missing(Tool::Djxl),
            check_video_tools: &|_| missing(Tool::Ffmpeg),
            ..offer
        };
        assert!(matches!(
            images(ImageGroup::Others, NONE, &none),
            Err(RunError::Tool(_))
        ));
        let only_videos = Flags {
            only: Some(Only::Videos),
            ..NONE
        };
        let error = next(Topic::Images, only_videos, &none).unwrap_err();
        assert!(error.to_string().contains("--only images"), "{error}");
        let only_images = Flags {
            only: Some(Only::Images),
            ..NONE
        };
        assert_eq!(videos(only_images, &none).unwrap(), Next::LeaveOut);
    }

    #[test]
    fn lost_detail_is_warned_about_beside_formats_that_convert_a_marked_result_or_might() {
        use ImageFormat::{Jxl, Webp};

        let exec = Installed::default();
        let cloud = |cloud| Flags {
            cloud: Some(cloud),
            ..NONE
        };
        for (would_convert_marked, cloud_jpeg_xls, flags, warned) in [
            (&[][..], 0, NONE, &[][..]),
            (&[Jxl, Webp], 0, NONE, &[Jxl, Webp]),
            // A WebP can't hold its 16 bits a channel.
            (&[Jxl], 0, NONE, &[Jxl]),
            (&[], 1, cloud(Cloud::Leave), &[]),
            (&[], 1, cloud(Cloud::Download), &[Jxl, Webp]),
        ] {
            let found = Found {
                cloud_jpeg_xls,
                marked_results: would_convert_marked.len().min(1),
                tiffs_and_bmps: SOME,
                ..BOTH
            };
            let offer = Offer {
                converts_marked_results: &|format| would_convert_marked.contains(&format),
                ..offer(found, &exec)
            };
            let Ok(Next::Ask(question)) = images(ImageGroup::TiffsAndBmps, flags, &offer) else {
                panic!("every format can be chosen");
            };
            let warnings = question
                .choices
                .iter()
                .filter(|choice| choice.warning.is_some());
            let answers: Vec<_> = warnings.map(|choice| choice.answer).collect();
            let warned = warned
                .iter()
                .map(|&format| Some(Answer::TiffsAndBmps(format)));
            assert_eq!(answers, warned.collect::<Vec<_>>());
        }
    }

    #[test]
    fn low_memory_is_warned_about_only_beside_the_format_that_needs_too_much() {
        const GIB: u64 = 1 << 30;
        let exec = Installed::default();
        let offer = Offer {
            find_low_memory: &|format| {
                (format == VideoFormat::H265).then_some(LowMemory {
                    format,
                    installed: 8 * GIB,
                    needed: 7 * GIB + 1,
                    needed_by_av1: Some(4 * GIB),
                })
            },
            ..offer(BOTH, &exec)
        };
        let warning = "Memory is low: the largest video needs about 8 GB for H.265, and this \
            computer has 8 GB in all. It may be very slow. AV1 needs about 4 GB.";

        let Ok(Next::Ask(question)) = videos(NONE, &offer) else {
            panic!("both formats can be chosen");
        };
        let answered = |format| question.clone().answered(Answer::Videos(format)).notes;
        assert_eq!(answered(VideoFormat::H265), [warning]);
        assert_eq!(answered(VideoFormat::Av1), [""; 0]);

        let h265 = Flags {
            videos: Some(VideoFormat::H265),
            ..NONE
        };
        let Ok(Next::Answered(given)) = videos(h265, &offer) else {
            panic!("the format is given");
        };
        assert_eq!(given.notes, [warning]);
    }

    #[test]
    fn originals_can_go_only_where_the_disk_allows_and_deleting_is_never_assumed() {
        use Originals::{Delete, Keep, Trash};

        let exec = Installed::default();
        let refused = || WorkFolderError::NotWritable {
            path: "/Holiday".into(),
            source: ErrorKind::PermissionDenied.into(),
        };
        let stop = None;
        for (keeping, removing, offered, is_asked) in [
            (Ok(()), Ok(Trash), vec![Some(Trash), Some(Keep)], true),
            (Ok(()), Ok(Delete), vec![Some(Keep), Some(Delete)], true),
            (Ok(()), Err(refused()), vec![Some(Keep)], false),
            (Err(refused().into()), Ok(Trash), vec![Some(Trash)], false),
            (
                Err(refused().into()),
                Ok(Delete),
                vec![stop, Some(Delete)],
                true,
            ),
        ] {
            let offer = Offer {
                keeping,
                removing: Some(removing),
                ..offer(BOTH, &exec)
            };
            let next = originals(NONE, &offer);

            assert_eq!(matches!(next, Next::Ask(_)), is_asked, "{next:?}");
            let offered = offered.into_iter();
            let offered: Vec<_> = offered.map(|way| way.map(Answer::Originals)).collect();
            assert_eq!(answers(next), offered);
        }
    }

    #[test]
    fn cloud_only_files_of_the_chosen_kinds_are_asked_about_and_highlighted_to_be_left() {
        let exec = Installed::default();
        let offer = offer(
            Found {
                cloud_images: SOME,
                cloud_videos: SOME,
                ..BOTH
            },
            &exec,
        );
        let title = |flags| match cloud(flags, &offer) {
            Next::Ask(question) => question.title,
            next => panic!("{next:?}"),
        };
        let only_images = Flags {
            only: Some(Only::Images),
            ..NONE
        };
        let leave = Flags {
            cloud: Some(Cloud::Leave),
            ..NONE
        };

        assert_eq!(
            title(NONE),
            "4 files (10.0 MB) are only in the cloud. Download them?"
        );
        assert_eq!(
            title(only_images),
            "2 files (5.0 MB) are only in the cloud. Download them?"
        );
        assert_eq!(
            answers(cloud(NONE, &offer)),
            [Cloud::Leave, Cloud::Download].map(|cloud| Some(Answer::Cloud(cloud)))
        );
        assert!(matches!(cloud(leave, &offer), Next::Answered { .. }));
        let none_in_cloud = Offer {
            found: BOTH,
            ..offer
        };
        assert_eq!(cloud(leave, &none_in_cloud), Next::LeaveOut);
    }

    #[test]
    fn nothing_more_is_asked_about_files_that_are_left_in_the_cloud() {
        let exec = Installed::default();
        let offer = offer(
            Found {
                cloud_images: SOME,
                ..Found::default()
            },
            &exec,
        );
        for (cloud, is_asked) in [(Cloud::Download, true), (Cloud::Leave, false)] {
            let flags = Flags {
                cloud: Some(cloud),
                ..NONE
            };

            for topic in [Topic::Images, Topic::Originals, Topic::Mode] {
                let next = next(topic, flags, &offer).unwrap();
                assert_eq!(next != Next::LeaveOut, is_asked, "{topic:?}: {next:?}");
            }
        }
    }

    #[test]
    fn choices_without_one_for_the_cloud_are_refused_only_if_files_are_there() {
        let exec = Installed::default();
        let mut choices = NONE.settle();
        assert!(choices.choose(&offer(BOTH, &exec)).is_ok());

        let found = Found {
            cloud_videos: SOME,
            ..BOTH
        };
        let error = choices.choose(&offer(found, &exec)).unwrap_err();

        assert_eq!(
            error.to_string(),
            "2 files (5.0 MB) are only in the cloud. Use `--cloud download` to download them, or \
             `--cloud leave` to leave them"
        );
        choices.cloud = Some(Cloud::Leave);
        assert!(choices.choose(&offer(found, &exec)).is_ok());

        let scans = Found {
            cloud_tiffs_and_bmps: SOME,
            ..BOTH
        };
        choices.cloud = None;
        let settled = choices.choose(&offer(scans, &exec)).unwrap().unwrap();
        assert_eq!(settled.cloud, Some(Cloud::Leave));
        choices.tiffs_and_bmps = Some(ImageFormat::JxlLossless);
        assert!(choices.choose(&offer(scans, &exec)).is_err());
    }
}

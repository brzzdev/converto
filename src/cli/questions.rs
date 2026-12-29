use std::collections::BTreeMap;
use std::path::Path;

use super::estimating::{Estimating, Shown};
use super::{Flags, ImageFormat, Mode, Only, Originals, VideoFormat};
use crate::offer::{Offer, Purpose, Tally};
use crate::report::{bytes, files};
use crate::run::RunError;
use crate::scan::Kind;
use crate::tools::ToolError;

/// What a question is about, in the order they're asked.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Topic {
    Kinds,
    Images,
    Videos,
    Originals,
    Mode,
}

impl Topic {
    pub const ALL: [Self; 5] = [
        Self::Kinds,
        Self::Images,
        Self::Videos,
        Self::Originals,
        Self::Mode,
    ];
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Answer {
    Images(ImageFormat),
    /// Both kinds, unless it's only one.
    Kinds(Option<Only>),
    Mode(Mode),
    Originals(Originals),
    Videos(VideoFormat),
}

impl Answer {
    const fn image_format(self) -> Option<ImageFormat> {
        match self {
            Self::Images(format) => Some(format),
            _ => None,
        }
    }

    pub fn apply_to(self, flags: Flags) -> Flags {
        match self {
            Self::Images(format) => Flags {
                images: Some(format),
                ..flags
            },
            Self::Kinds(only) => Flags { only, ..flags },
            Self::Mode(mode) => Flags {
                mode: Some(mode),
                ..flags
            },
            Self::Originals(originals) => Flags {
                originals: Some(originals),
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
            Self::Images(ImageFormat::Jxl) => "JPEG XL",
            Self::Images(ImageFormat::JxlLossless) => "JPEG XL lossless",
            Self::Images(ImageFormat::Webp) => "WebP",
            Self::Kinds(None) => "Images and videos",
            Self::Kinds(Some(Only::Images)) => "Only images",
            Self::Kinds(Some(Only::Videos)) => "Only videos",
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
}

impl Choice {
    fn new(answer: Answer, detail: impl Into<String>) -> Self {
        Self {
            answer: Some(answer),
            detail: detail.into(),
            estimate: None,
            label: answer.name().to_owned(),
        }
    }

    fn stop() -> Self {
        Self {
            answer: None,
            detail: "Nothing is converted or deleted".to_owned(),
            estimate: None,
            label: "Stop, and leave everything as it is".to_owned(),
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
    /// Why any choice was left out.
    pub notes: Vec<String>,
    /// What stands before its answer.
    pub subject: &'static str,
    pub title: &'static str,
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
    /// The formats to choose between, if it's about images.
    pub fn image_formats(&self) -> Vec<ImageFormat> {
        let choices = self.choices.iter();
        choices
            .filter_map(|choice| choice.answer?.image_format())
            .collect()
    }

    pub fn show_estimates(&mut self, estimating: &Estimating, images: Tally) {
        self.about_estimates = Some(estimating.describe(images));
        for choice in &mut self.choices {
            let format = choice.answer.and_then(Answer::image_format);
            choice.estimate = format.and_then(|format| estimating.beside(format));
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
        Answered {
            answer,
            notes: self.notes,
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
        Topic::Images => {
            let images = images(so_far, offer)?;
            // Done now, so that no missing tool or long wait comes after the image question.
            videos(so_far, offer)?;
            Ok(images)
        }
        Topic::Kinds => Ok(kinds(so_far, offer)),
        Topic::Mode => Ok(mode(so_far, offer)),
        Topic::Originals => Ok(originals(so_far, offer)),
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

fn kinds(so_far: Flags, offer: &Offer) -> Next {
    const SUBJECT: &str = "What to convert";
    if offer.is_for_one_file {
        return Next::LeaveOut;
    }
    if so_far.only.is_some() {
        return given(SUBJECT, Answer::Kinds(so_far.only));
    }
    let [images, videos] = [Kind::Image, Kind::Video].map(|kind| offer.found.tally(kind));
    let has_both_formats = so_far.images.is_some() && so_far.videos.is_some();
    if has_both_formats || images.files == 0 || videos.files == 0 {
        return Next::LeaveOut;
    }
    Next::Ask(Question {
        about_estimates: None,
        choices: vec![
            Choice::new(
                Answer::Kinds(None),
                format!("{} in all", bytes(offer.found.bytes())),
            ),
            Choice::new(
                Answer::Kinds(Some(Only::Images)),
                format!("{}, {}", files(images.files, "image"), bytes(images.bytes)),
            ),
            Choice::new(
                Answer::Kinds(Some(Only::Videos)),
                format!("{}, {}", files(videos.files, "video"), bytes(videos.bytes)),
            ),
        ],
        notes: Vec::new(),
        subject: SUBJECT,
        title: "What should converto convert?",
    })
}

fn images(so_far: Flags, offer: &Offer) -> Result<Next, RunError> {
    let (subject, title) = match offer.found.images.files {
        0 => return Ok(Next::LeaveOut),
        1 => ("Image", "Which format for the image?"),
        _ => ("Images", "Which format for the images?"),
    };
    if !so_far.include(Kind::Image) {
        return Ok(Next::LeaveOut);
    }
    let formats = so_far
        .images
        .map_or(ImageFormat::OFFERED.to_vec(), |format| vec![format]);
    let checked = formats.into_iter().map(|format| {
        let choice = Choice::new(
            Answer::Images(format),
            match format {
                ImageFormat::Jxl => "Looks the same. Opens in Apple apps and most new browsers",
                ImageFormat::JxlLossless => "Keeps every pixel exactly",
                ImageFormat::Webp => "Looks the same. Opens almost everywhere",
            },
        );
        (choice, (offer.check_image_tools)(format))
    });
    let offered = Offered::new(checked);
    if offered.choices.is_empty() {
        return Err(match <[_; 1]>::try_from(offered.missing) {
            Ok([only]) => only.into(),
            Err(several) => RunError::NoImageFormat(several),
        });
    }
    Ok(offered.question(subject, title).settle())
}

fn videos(so_far: Flags, offer: &Offer) -> Result<Next, RunError> {
    if !may_have_videos(so_far, offer) {
        return Ok(Next::LeaveOut);
    }
    let formats = so_far
        .videos
        .map_or(VideoFormat::OFFERED.to_vec(), |format| vec![format]);
    let (subject, title) = match (offer.read_videos)(&formats)?.files {
        0 => return Ok(Next::LeaveOut),
        1 => ("Video", "Which format for the video?"),
        _ => ("Videos", "Which format for the videos?"),
    };
    let checked = formats.into_iter().map(|format| {
        let choice = Choice::new(
            Answer::Videos(format),
            match format {
                VideoFormat::Av1 => "Similar size, much faster to convert, needs newer devices",
                VideoFormat::H265 => "Plays on almost any recent device",
            },
        );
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
    topic == Topic::Images && may_have_videos(so_far, offer)
}

/// Whether there are videos to read, though it may be that none can be converted.
fn may_have_videos(so_far: Flags, offer: &Offer) -> bool {
    so_far.include(Kind::Video) && offer.found.videos.files > 0
}

/// Whether the choices so far convert anything, whatever comes after them.
fn converts_something(so_far: Flags, offer: &Offer) -> bool {
    let image_format = so_far.images.filter(|_| so_far.include(Kind::Image));
    let has_images = image_format.is_some_and(|format| (offer.count_images)(format).files > 0);
    let has_videos = || {
        let format = so_far.videos;
        format.is_some_and(|format| {
            (offer.read_videos)(&[format]).is_ok_and(|videos| videos.files > 0)
        })
    };
    has_images || (may_have_videos(so_far, offer) && has_videos())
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

    fn question(self, subject: &'static str, title: &'static str) -> Question {
        Question {
            about_estimates: None,
            choices: self.choices,
            notes: self.notes,
            subject,
            title,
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
        notes,
        subject,
        title,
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
        notes: Vec::new(),
        subject: SUBJECT,
        title: "How hard should converto work?",
    }
    .settle()
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;
    use crate::exec::Installed;
    use crate::offer::{Found, Tally};
    use crate::replace::WorkFolderError;
    use crate::scan::Subfolders;
    use crate::tools::Tool;

    const NONE: Flags = Flags {
        images: None,
        mode: None,
        only: None,
        originals: None,
        subfolders: Subfolders::Included,
        videos: None,
    };
    const SOME: Tally = Tally {
        bytes: 5_000_000,
        files: 2,
    };
    const BOTH: Found = Found {
        images: SOME,
        videos: SOME,
    };

    fn offer(found: Found, exec: &Installed) -> Offer<'_> {
        Offer {
            check_image_tools: &|_| Ok(()),
            check_video_tools: &|_| Ok(()),
            count_images: &|_| SOME,
            estimate_images: &|_, _, _| None,
            exec,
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
        let is_asked = |found, flags| matches!(kinds(flags, &offer(found, &exec)), Next::Ask(_));

        assert!(is_asked(BOTH, NONE));
        assert!(is_asked(BOTH, one_format));
        assert!(!is_asked(BOTH, both_formats));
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
            check_image_tools: &|_| missing(Tool::Djxl),
            check_video_tools: &|_| missing(Tool::Ffmpeg),
            ..offer
        };
        assert!(matches!(images(NONE, &none), Err(RunError::Tool(_))));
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
}

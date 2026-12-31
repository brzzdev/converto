use std::fs;
use std::sync::Mutex;

use super::plan_with_tools;
use super::planner::{Planner, Toolbox};
use crate::check::FailedCheck;
use crate::cli::{Choices, Cloud};
use crate::convert::{Failure, Outcome, Stage};
use crate::exec::Exec;
use crate::plan::{Conversion, Destination, Namesakes, SkipReason, Taken, VideoConversion};
use crate::scan::{self, Contents, Kind, ScannedFile};
use crate::space::Space;
use crate::tools::download::download;

/// Plans each file that was only in the cloud once it has been downloaded, around those before it.
pub struct Arrivals<'a, E> {
    choices: Choices,
    destination: &'a Destination,
    pub exec: &'a E,
    namesakes: &'a Namesakes,
    /// On the disk that files download to, which can be another than the results go on.
    room: Space<'a>,
    taken: Mutex<Taken>,
    tools: &'a Toolbox<'a, E>,
}

pub enum Planned {
    Image(Conversion),
    Video(VideoConversion),
}

impl Planned {
    pub fn original(&self) -> &ScannedFile {
        match self {
            Self::Image(conversion) => &conversion.original,
            Self::Video(conversion) => &conversion.original,
        }
    }

    pub fn space_needed(&self) -> u64 {
        match self {
            Self::Image(conversion) => conversion.space_needed(),
            Self::Video(conversion) => conversion.space_needed(),
        }
    }
}

impl<'a, E: Exec> Arrivals<'a, E> {
    pub fn new(
        tools: &'a Toolbox<'a, E>,
        choices: Choices,
        destination: &'a Destination,
        namesakes: &'a Namesakes,
        taken: Taken,
    ) -> Self {
        Self {
            // One that has gone back to the cloud by the time it's planned is left there.
            choices: Choices {
                cloud: Some(Cloud::Leave),
                ..choices
            },
            destination,
            exec: tools.exec,
            namesakes,
            room: Space::new(destination.originals()),
            taken: Mutex::new(taken),
            tools,
        }
    }

    /// Downloads a file if there's room for it, or gives what became of it instead. Calls `start` once
    /// there's room, or never will be, and again once the file has been downloaded, and `look` once it has
    /// been read.
    pub fn bring(
        &self,
        space: &Space,
        file: ScannedFile,
        start: impl Fn(),
        move_on: impl Fn(Stage),
        look: impl Fn(&ScannedFile),
    ) -> Result<Planned, Outcome> {
        let size = file.stamp.size;
        let set_aside = space
            .set_aside(space_needed(&file))
            .and_then(|space| Some((space, self.room.set_aside(size)?)));
        start();
        if self.exec.interruption().is_some() {
            return Err(Outcome::NotReached);
        }
        let Some(set_aside) = set_aside else {
            return Err(Outcome::Skipped(SkipReason::NoRoom));
        };
        // Something else in its place, such as a link, could lead to a file that nobody chose.
        if !file.is_unchanged().map_err(failed)? {
            return Err(failed(FailedCheck::OriginalChanged));
        }
        move_on(Stage::Downloading);
        download(self.exec, &file.path, size).map_err(failed)?;
        // It takes up its own space now, and converting it sets aside more.
        drop(set_aside);
        start();

        let planned = self.plan(file, look);
        // An interruption stops the tools that planning goes by.
        if self.exec.interruption().is_some() {
            return Err(Outcome::NotReached);
        }
        planned
    }

    fn plan(&self, scanned: ScannedFile, look: impl Fn(&ScannedFile)) -> Result<Planned, Outcome> {
        let metadata = fs::symlink_metadata(&scanned.path).map_err(failed)?;
        // Another can have taken its place while it was downloaded.
        if !scanned.is_still(&metadata).map_err(failed)? {
            return Err(failed(FailedCheck::OriginalChanged));
        }
        let file = scan::read_file(scanned.path, &metadata).map_err(failed)?;
        look(&file);
        let kind = match file.contents {
            Contents::Video(_) => Kind::Video,
            _ => Kind::Image,
        };
        let files = [file];
        let planner = Planner::new(self.tools, &files, 1, self.namesakes);
        let mut taken = self.taken.lock().expect("planning doesn't panic");
        let mut plan =
            plan_with_tools(&planner, self.choices, self.destination, &taken).map_err(failed)?;
        *taken = plan.taken;
        drop(taken);

        if let Some(conversion) = plan.conversions.pop() {
            return Ok(Planned::Image(conversion));
        }
        if let Some(conversion) = plan.video_conversions.pop() {
            return Ok(Planned::Video(conversion));
        }
        // One whose extension was for the other kind isn't in the plan if its own is left out.
        let reason = plan
            .skipped
            .pop()
            .map_or(SkipReason::left_out(kind), |(_, reason)| reason);
        Err(Outcome::Skipped(reason))
    }
}

fn failed(error: impl Into<Failure>) -> Outcome {
    Outcome::Failed(error.into())
}

/// How much space to have free before downloading a file: enough for that and a result as large.
pub fn space_needed(file: &ScannedFile) -> u64 {
    file.stamp.size.saturating_mul(2)
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io;
    use std::ops::ControlFlow;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use super::*;
    use crate::cli::{ImageFormat, Misnamed, Mode, Originals};
    use crate::exec::{Ending, Installed};
    use crate::scan::{Subfolders, Unread};

    /// As much of a PNG as it takes to be planned.
    const PNG: &[u8] = b"\x89PNG\r\n\x1A\n\0\0\0\x0DIHDR\0\0\0\x01\0\0\0\x01\
        \x08\0\0\0\0\0\0\0\0\0\0\0\0IDAT\0\0\0\0\0\0\0\0IEND\0\0\0\0";

    /// The start of a lossless result of a TIFF or BMP. Results out there have this mark, so it can't change.
    const MARKED: &[u8] = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\x14ftypjxl \0\0\0\0jxl \
        \0\0\0\x18uuid\x93\xDF\x59\xCC\x8B\x24\x43\x49\x9E\x79\x0A\xC4\x1C\x78\x7C\x6E\
        \0\0\0\x18jxlc\xFF\x0A\xFB\x40\x24\x08\x04\x01\0\x1A\xEF\x06\x2B\xF9\x8B\x91";

    const CHOICES: Choices = Choices {
        cloud: Some(Cloud::Download),
        images: Some(ImageFormat::Jxl),
        misnamed: Misnamed::Leave,
        mode: Mode::Fast,
        originals: Originals::Keep,
        subfolders: Subfolders::Included,
        tiffs_and_bmps: Some(ImageFormat::JxlLossless),
        videos: None,
    };

    /// Brings files that were only in the cloud when they were scanned, but are here by now.
    fn bring_all(
        exec: &impl Exec,
        folder: &Path,
        files: &[(&str, &[u8])],
    ) -> Vec<Result<PathBuf, Outcome>> {
        let destination = Destination::Separate {
            originals: folder.to_owned(),
            results: folder.join("results"),
        };
        let tools = Toolbox::new(exec);
        let space = Space::new(folder);
        let namesakes = Namesakes::default();
        let arrivals = Arrivals::new(&tools, CHOICES, &destination, &namesakes, Taken::default());
        let bring = |&(name, contents): &(&str, &[u8])| {
            let path = folder.join(name);
            fs::write(&path, contents).unwrap();
            let file = ScannedFile {
                contents: Contents::Unread(Unread::OnlyInCloud),
                ..ScannedFile::read_again(path).unwrap()
            };
            let planned = arrivals.bring(&space, file, || {}, |_| {}, |_| {});
            planned.map(|planned| match planned {
                Planned::Image(image) => image.result,
                Planned::Video(video) => video.result,
            })
        };
        files.iter().map(bring).collect()
    }

    #[test]
    fn a_downloaded_file_is_identified_and_named_around_those_before_it() {
        let folder = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(folder.path()).unwrap();

        let brought = bring_all(
            &Installed::default(),
            &folder,
            &[
                ("a.png", PNG),
                ("a.jpg", PNG),
                ("damaged.png", &PNG[..12]),
                ("notes.jpg", b"not a picture"),
                ("scan.jxl", MARKED),
            ],
        );

        let results = folder.join("results");
        let [Ok(first), Ok(second), Err(damaged), Err(notes), Err(scan)] = brought.as_slice()
        else {
            panic!("{brought:?}");
        };
        assert_eq!(*first, results.join("a.jxl"));
        assert_eq!(*second, results.join("a.jpg.jxl"));
        assert!(matches!(damaged, Outcome::Skipped(SkipReason::Damaged)));
        assert!(matches!(notes, Outcome::Skipped(SkipReason::Unsupported)));
        assert!(matches!(scan, Outcome::Skipped(SkipReason::AlreadyJpegXl)));
    }

    /// Puts a copy with the same size and date in a file's place as it's downloaded.
    struct ReplacesDownload;

    impl Exec for ReplacesDownload {
        fn run(
            &self,
            command: Command,
            on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
        ) -> io::Result<Ending> {
            Installed::default().run(command, on_output)
        }

        fn run_within(&self, limit: Duration, command: Command) -> io::Result<Ending> {
            let file = PathBuf::from(command.get_args().next().unwrap());
            let ending = Installed::default().run_within(limit, command);
            let copy = file.with_extension("copy");
            fs::copy(&file, &copy)?;
            let written = File::options().write(true).open(&copy)?;
            written.set_modified(fs::metadata(&file)?.modified()?)?;
            fs::rename(copy, file)?;
            ending
        }
    }

    #[test]
    fn a_file_that_is_replaced_as_it_downloads_is_not_taken_for_the_one_that_was_scanned() {
        let folder = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(folder.path()).unwrap();

        let brought = bring_all(&ReplacesDownload, &folder, &[("a.png", PNG)]);

        assert!(
            matches!(
                brought[..],
                [Err(Outcome::Failed(Failure::Check(
                    FailedCheck::OriginalChanged
                )))]
            ),
            "{brought:?}"
        );
    }
}

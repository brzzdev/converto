use std::ops::ControlFlow;
use std::process::Command;
use std::sync::Mutex;
use std::{fs, io, mem};

use converto::cli::ImageFormat;
use converto::convert::Outcome;
use converto::exec::{Ending, Exec, Installed, Stop};
use converto::memory::Memory;
use converto::plan::SkipReason;
use converto::run::Event;

use crate::files::{DETAILED, Folder};
use crate::folder::estimate::measure_within;
use crate::folder::interruption::LONGEST_WAIT;
use crate::folder::{PLENTY, run_with_memory};
use crate::one_image::iptc::{self, CITY, iptc_segment};
use crate::one_video::HLG;
use crate::tools::{tool, warnings};
use crate::videos::{CLIP, H264};

/// Runs the installed tools as converto does, except that `ffmpeg` and its encoders print their
/// warnings.
#[derive(Default)]
struct Talkative {
    installed: Installed,
    warnings: Mutex<Vec<String>>,
}

impl Talkative {
    fn record(
        &self,
        command: &Command,
        run: impl FnOnce(Command) -> io::Result<Ending>,
    ) -> io::Result<Ending> {
        let ending = run(with_warnings(command))?;
        let command = with_warnings(command);
        let (Ending::Failed { errors } | Ending::Finished { errors }) = &ending else {
            return Ok(ending);
        };
        let printed = warnings(&command, errors);
        let printed = printed
            .iter()
            .map(|line| format!("{line}\n    {command:?}"));
        self.warnings.lock().unwrap().extend(printed);
        Ok(match ending {
            // Or converto would take a warning for damage.
            Ending::Finished { .. } => Ending::Finished {
                errors: String::new(),
            },
            ending => ending,
        })
    }

    fn assert_none(&self) {
        let warnings = mem::take(&mut *self.warnings.lock().unwrap());
        assert!(warnings.is_empty(), "{}", warnings.join("\n"));
    }
}

impl Exec for Talkative {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        self.record(&command, |command| self.installed.run(command, on_output))
    }

    fn run_with_input(
        &self,
        command: Command,
        input: &[u8],
        stop: &Stop,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        self.record(&command, |command| {
            self.installed
                .run_with_input(command, input, stop, on_output)
        })
    }
}

fn with_warnings(command: &Command) -> Command {
    let mut talkative = Command::new(command.get_program());
    for arg in command.get_args().map(|arg| arg.to_str().unwrap()) {
        talkative.arg(match arg {
            "error" => "repeat+warning".to_owned(),
            _ => arg.replace("log-level=error", "log-level=warning"),
        });
    }
    if command.get_envs().any(|(name, _)| name == "SVT_LOG") {
        talkative.env("SVT_LOG", "2");
    }
    talkative
}

/// Fails when a new version of a tool deprecates something that converto uses.
#[test]
fn no_tool_warns_about_how_converto_runs_it() {
    let folder = Folder::new();
    let holiday = folder.path("Holiday");
    add_images(&folder);
    let exec = Talkative::default();

    let estimates = measure_within(LONGEST_WAIT, &exec, &ImageFormat::OFFERED, &holiday);

    assert!(estimates.is_some());
    exec.assert_none();

    add_videos(&folder);
    let little = Memory { installed: 1 << 28 };
    for (images, videos, memory) in [
        ("jxl", "h265", PLENTY),
        ("jxl-lossless", "av1", PLENTY),
        ("webp", "av1", little),
    ] {
        let choices = format!("--images {images} --videos {videos} --originals keep --mode fast");

        let events = run_with_memory(&exec, &holiday, &choices, memory).unwrap();

        let outcomes = events.into_iter().filter_map(|event| match event {
            Event::Ended { outcome, .. } => Some(outcome),
            _ => None,
        });
        let outcomes: Vec<_> = outcomes.collect();
        assert_eq!(outcomes.len(), 11, "{choices}: {outcomes:?}");
        for outcome in outcomes {
            let is_expected = matches!(
                outcome,
                Outcome::Converted { .. }
                    | Outcome::Dropped { .. }
                    | Outcome::Skipped(SkipReason::AlreadyJpegXl)
            );
            assert!(is_expected, "{outcome:?}");
        }
        exec.assert_none();
        fs::remove_dir_all(folder.path("Holiday (converted)")).unwrap();
    }
}

fn add_images(folder: &Folder) {
    let png = folder.png(DETAILED, "Holiday/png.png");
    let png = png.to_str().unwrap();
    let jpeg = folder.jpeg("2", "Holiday/jpeg.jpg");
    // converto writes it as XMP, which it adds by itself.
    iptc::insert(&jpeg, &iptc_segment(&[([2, CITY], b"Paris")]));
    folder.generate(CLIP, &[], "Holiday/gif.gif");
    folder.generate(DETAILED, &["-frames:v", "1"], "Holiday/still.gif");
    let path = |name: &str| folder.path(&format!("Holiday/{name}"));
    tool("cjxl", &["--quiet", "-d", "0", png], &path("jxl.jxl"));
    tool(
        "cwebp",
        &["-quiet", "-z", "0", png, "-o"],
        &path("webp.webp"),
    );
    tool("heif-enc", &["-q", "100", png, "-o"], &path("heic.heic"));
}

fn add_videos(folder: &Folder) {
    let subtitles = folder.path("subtitles.srt");
    fs::write(&subtitles, "1\n00:00:00,200 --> 00:00:00,800\nHello\n").unwrap();
    let subtitles = subtitles.to_str().unwrap();
    // converto tries samples only of the longest.
    for (container, codec, seconds) in [
        ("mkv", "subrip", 1),
        ("mov", "mov_text", 1),
        ("mp4", "mov_text", 21),
    ] {
        let clip = format!("testsrc2=duration={seconds}:rate=5:size=128x96");
        let sound = ["-f", "lavfi", "-i", "sine=duration=1", "-i", subtitles];
        let encoders = format!("{H264} -c:a aac -c:s {codec}");
        let args: Vec<_> = sound.into_iter().chain(encoders.split(' ')).collect();
        folder.generate(&clip, &args, &format!("Holiday/{container}.{container}"));
    }
    folder.dolby_vision_clip(HLG, "", [8, 4, 0], "Holiday/dolby vision.mp4");
}

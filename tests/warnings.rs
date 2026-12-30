use std::ops::ControlFlow;
use std::process::Command;
use std::sync::Mutex;
use std::{fs, io, mem};

use converto::cli::ImageFormat;
use converto::convert::Outcome;
use converto::exec::{Ending, Exec, Installed, Stop};
use converto::memory::Memory;
use converto::run::Event;

use crate::files::{DETAILED, Folder};
use crate::folder::estimate::measure_within;
use crate::folder::interruption::LONGEST_WAIT;
use crate::folder::{PLENTY, run_with_memory};
use crate::one_image::iptc::{self, CITY, iptc_segment};
use crate::one_image::{
    exif, insert_png_chunk, jpeg_segment, leave_out_numbers, png_profile, profile_segment, tiff,
};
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
        let printed = match &ending {
            Ending::Failed { errors } | Ending::Finished { errors } => warnings(command, errors),
            Ending::Stopped => vec!["It was stopped, which hides what it printed".to_owned()],
        };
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

    let estimates = measure_within(LONGEST_WAIT, &exec, &ImageFormat::ALL, &holiday);

    assert!(estimates.is_some());
    exec.assert_none();

    add_videos(&folder);
    let little = Memory { installed: 1 << 28 };
    for (images, videos, memory, encoded) in [
        ("jxl", "h265", PLENTY, 14),
        ("jxl-lossless", "av1", PLENTY, 13),
        ("webp", "av1", little, 14),
    ] {
        let choices = format!(
            "--images {images} --tiffs-and-bmps {images} --videos {videos} --originals keep \
             --mode fast"
        );

        let events = run_with_memory(&exec, &holiday, &choices, memory).unwrap();

        let outcomes = events.into_iter().filter_map(|event| match event {
            Event::Ended { outcome, .. } => Some(outcome),
            _ => None,
        });
        let outcomes: Vec<_> = outcomes.collect();
        let is_encoded = |outcome: &&Outcome| {
            matches!(outcome, Outcome::Converted { .. } | Outcome::Dropped { .. })
        };
        let count = outcomes.iter().filter(is_encoded).count();
        assert_eq!(count, encoded, "{choices}: {outcomes:?}");
        exec.assert_none();
        fs::remove_dir_all(folder.path("Holiday (converted)")).unwrap();
    }
}

fn add_images(folder: &Folder) {
    const UPRIGHT: u8 = 1;

    // macOS draws these colours differently in a JPEG XL, so converto changes how one describes them.
    let mut profile = folder.profile("RGB_D65_DCI_Rel_709");
    leave_out_numbers(&mut profile);

    let png = folder.png(DETAILED, "Holiday/png.png");
    insert_png_chunk(&png, b"eXIf", &exif(UPRIGHT));
    let png = png.to_str().unwrap();
    let wide = folder.png(DETAILED, "Holiday/wide.png");
    insert_png_chunk(&wide, b"iCCP", &png_profile(&profile));
    let jpeg = folder.jpeg("2", "Holiday/jpeg.jpg");
    for segment in [
        iptc_segment(&[([2, CITY], b"Paris")]),
        profile_segment(&profile),
        jpeg_segment(0xE1, &[b"Exif\0\0", &exif(UPRIGHT)]),
    ] {
        iptc::insert(&jpeg, &segment);
    }
    let jpeg = jpeg.to_str().unwrap();
    folder.generate(CLIP, &[], "Holiday/gif.gif");
    folder.generate(DETAILED, &["-frames:v", "1"], "Holiday/still.gif");
    folder.bmp("Holiday/bmp.bmp");
    folder.tiff(tiff::RGB, "deflate", "Holiday/tiff.tif");
    let path = |name: &str| folder.path(&format!("Holiday/{name}"));
    tool("cjxl", &["--quiet", "-d", "0", png], &path("jxl.jxl"));
    tool(
        "cwebp",
        &["-quiet", "-metadata", "all", "-z", "0", jpeg, "-o"],
        &path("webp.webp"),
    );
    tool("heif-enc", &["-q", "100", jpeg, "-o"], &path("heic.heic"));
}

fn add_videos(folder: &Folder) {
    let subtitles = folder.path("subtitles.srt");
    fs::write(&subtitles, "1\n00:00:00,200 --> 00:00:00,800\nHello\n").unwrap();
    let subtitles = subtitles.to_str().unwrap();
    // converto tries samples only of the longest.
    for (name, codec, seconds) in [
        // Shares its name with a photo, as half of a Live Photo does.
        ("jpeg.mov", "mov_text", 1),
        ("mkv.mkv", "subrip", 1),
        ("mp4.mp4", "mov_text", 21),
    ] {
        let clip = format!("testsrc2=duration={seconds}:rate=5:size=128x96");
        let sound = ["-f", "lavfi", "-i", "sine=duration=1", "-i", subtitles];
        let encoders = format!("{H264} -c:a aac -c:s {codec}");
        let args: Vec<_> = sound.into_iter().chain(encoders.split(' ')).collect();
        folder.generate(&clip, &args, &format!("Holiday/{name}"));
    }
    folder.dolby_vision_clip(HLG, "", [8, 4, 0], "Holiday/dolby vision.mp4");
}

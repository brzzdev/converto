use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::{fs, io};

use clap::Parser;
use converto::cli::Cli;
use converto::convert::Outcome;
use converto::exec::{Ending, Exec, Installed};
use converto::memory::Memory;
use converto::plan::SkipReason;
use converto::replace::SystemTrash;
use converto::run::Event;

use crate::files::{DETAILED, Folder};
use crate::tools::{tool, warnings};
use crate::videos::{CLIP, H264};

/// Runs the installed tools as converto does, except that they print their warnings.
#[derive(Default)]
struct Talkative {
    installed: Installed,
    warnings: Mutex<Vec<String>>,
}

impl Exec for Talkative {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let command = with_warnings(&command);
        let shown = format!("{command:?}");
        let result = command.get_args().last().map(PathBuf::from);
        let ending = self.installed.run(command, on_output)?;
        let Ending::Finished { errors } = ending else {
            return Ok(ending);
        };
        let printed = warnings(result.as_deref(), &errors);
        let printed = printed.iter().map(|line| format!("{line}\n    {shown}"));
        self.warnings.lock().unwrap().extend(printed);
        Ok(Ending::Finished {
            errors: String::new(),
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
    let png = folder.png(DETAILED, "Holiday/png.png");
    let png = png.to_str().unwrap();
    folder.jpeg("2", "Holiday/jpeg.jpg");
    folder.generate(CLIP, &[], "Holiday/gif.gif");
    let path = |name: &str| folder.path(&format!("Holiday/{name}"));
    tool("cjxl", &["--quiet", "-d", "0", png], &path("jxl.jxl"));
    tool(
        "cwebp",
        &["-quiet", "-z", "0", png, "-o"],
        &path("webp.webp"),
    );
    tool("heif-enc", &["-q", "100", png, "-o"], &path("heic.heic"));
    let sound = ["-f", "lavfi", "-i", "sine=duration=1"];
    let encoders = format!("{H264} -c:a aac");
    let args: Vec<_> = sound.into_iter().chain(encoders.split(' ')).collect();
    folder.generate(CLIP, &args, "Holiday/video.mp4");
    let holiday = folder.path("Holiday");

    for (images, videos) in [("jxl", "h265"), ("jxl-lossless", "av1"), ("webp", "h265")] {
        let exec = Talkative::default();

        let outcomes = convert(&exec, &holiday, images, videos);

        assert_eq!(outcomes.len(), 7, "{images} and {videos}: {outcomes:?}");
        for outcome in outcomes {
            let is_expected = matches!(
                outcome,
                Outcome::Converted { .. }
                    | Outcome::Dropped { .. }
                    | Outcome::Skipped(SkipReason::AlreadyJpegXl)
            );
            assert!(is_expected, "{outcome:?}");
        }
        let warnings = exec.warnings.into_inner().unwrap();
        assert!(warnings.is_empty(), "{}", warnings.join("\n"));
        fs::remove_dir_all(folder.path("Holiday (converted)")).unwrap();
    }
}

fn convert(exec: &impl Exec, folder: &Path, images: &str, videos: &str) -> Vec<Outcome> {
    let args = ["converto", folder.to_str().unwrap(), "--images", images];
    let choices = ["--videos", videos, "--originals", "keep", "--mode", "fast"];
    let cli = Cli::try_parse_from(args.into_iter().chain(choices)).unwrap();
    let (events, received) = mpsc::channel();
    converto::run::run(
        exec,
        &SystemTrash::new(Arc::default(), None, None),
        &cli.target,
        None,
        Memory::of_this_computer(),
        cli.choices().unwrap(),
        &events,
    )
    .unwrap();
    drop(events);
    received
        .into_iter()
        .filter_map(|event| match event {
            Event::Ended { outcome, .. } => Some(outcome),
            _ => None,
        })
        .collect()
}

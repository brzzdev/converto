use std::fs::{self, File, FileTimes, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use clap::Parser;
use converto::cli::Cli;
use converto::exec::{Ending, Exec, Installed};
use converto::replace::WorkFolder;

use files::{DETAILED, FLAT, Folder, cut_short, text};

#[path = "support/files.rs"]
mod files;

const CHOICES: &str = "--images jxl --videos h265 --originals keep --mode fast";

fn converto(target: &Path) -> Output {
    converto_with(target, &[])
}

fn converto_with(target: &Path, flags: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(".")
        .args(CHOICES.split(' '))
        .args(flags)
        .current_dir(target)
        .output()
        .unwrap()
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// One of this user's groups, and not the one that new files get if there's another.
fn another_group() -> u32 {
    let output = Command::new("id").arg("-G").output().unwrap();
    let groups = text(&output.stdout).split_whitespace();
    groups.last().unwrap().parse().unwrap()
}

/// Lists every file and empty folder inside a folder, however deep.
fn tree(folder: &Path) -> Vec<String> {
    fn add(folder: &Path, root: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let is_empty = |path: &Path| fs::read_dir(path).unwrap().next().is_none();
            if path.is_dir() && !is_empty(&path) {
                add(&path, root, found);
                continue;
            }
            let name = path.strip_prefix(root).unwrap();
            found.push(name.to_str().unwrap().to_owned());
        }
    }
    let mut found = Vec::new();
    add(folder, folder, &mut found);
    found.sort();
    found
}

#[test]
fn a_folder_that_cannot_be_written_to_converts_into_one_beside_it_with_the_same_layout() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    folder.jpeg("2", "Holiday/2024/June/sunset.jpg");
    fs::write(folder.path("Holiday/notes.txt"), "not a picture").unwrap();
    let holiday = folder.path("Holiday");
    set_mode(&holiday, 0o555);

    let output = converto(&holiday);

    set_mode(&holiday, 0o755);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(text(&output.stderr), "");
    let summary = text(&output.stdout);
    assert!(summary.contains("“Holiday (converted)”"), "{summary}");
    assert!(summary.contains("2 converted, 0 left as they were, 0 failed, 0 skipped"));
    assert_eq!(
        tree(&folder.path("Holiday (converted)")),
        ["2024/June/sunset.jxl", "beach.jxl"]
    );
    assert_eq!(
        tree(&holiday),
        ["2024/June/sunset.jpg", "beach.png", "notes.txt"]
    );
}

#[test]
fn subfolders_can_be_left_out() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    folder.png(DETAILED, "Holiday/2024/sunset.png");

    let output = converto_with(&folder.path("Holiday"), &["--no-subfolders"]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(tree(&folder.path("Holiday (converted)")), ["beach.jxl"]);
}

#[test]
fn running_again_skips_what_has_a_result_in_any_format_and_leaves_both_files_alone() {
    let folder = Folder::new();
    let beach = folder.png(DETAILED, "Holiday/beach.png");
    folder.png(DETAILED, "Holiday/2024/sunset.png");
    let holiday = folder.path("Holiday");
    assert_eq!(converto(&holiday).status.code(), Some(0));
    let results = folder.path("Holiday (converted)");
    fs::rename(
        results.join("2024/sunset.jxl"),
        results.join("2024/sunset.webp"),
    )
    .unwrap();
    let edited = File::options().write(true).open(beach).unwrap();
    let another_day = SystemTime::UNIX_EPOCH + Duration::from_hours(24);
    edited
        .set_times(FileTimes::new().set_modified(another_day))
        .unwrap();
    let result = fs::read(results.join("beach.jxl")).unwrap();

    let output = converto(&holiday);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let summary = text(&output.stdout);
    assert!(
        summary.contains("1 because it's already converted"),
        "{summary}"
    );
    assert!(
        summary.contains("1 because a result with a different modification date"),
        "{summary}"
    );
    assert_eq!(tree(&results), ["2024/sunset.webp", "beach.jxl"]);
    assert_eq!(fs::read(results.join("beach.jxl")).unwrap(), result);
}

#[test]
fn a_folder_of_results_is_scanned_only_once_its_originals_are_gone() {
    let folder = Folder::new();
    folder.png(DETAILED, "All/Holiday/beach.png");
    folder.png(DETAILED, "All/Holiday (converted)/beach.png");
    folder.png(DETAILED, "All/Party (converted)/cake.png");

    let refused = converto(&folder.path("All/Holiday (converted)"));
    let output = converto(&folder.path("All"));

    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        tree(&folder.path("All (converted)")),
        ["Holiday/beach.jxl", "Party (converted)/cake.jxl"]
    );
}

#[test]
fn a_failed_file_or_an_unreadable_folder_does_not_stop_the_run() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    cut_short(&folder.jpeg("2", "Holiday/broken.jpg"));
    let locked = folder.png(DETAILED, "Holiday/locked.png");
    let private = folder.path("Holiday/private");
    fs::create_dir(&private).unwrap();
    set_mode(&locked, 0o000);
    set_mode(&private, 0o000);

    let output = converto(&folder.path("Holiday"));

    set_mode(&private, 0o755);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let summary = text(&output.stdout);
    assert!(summary.contains("  broken.jpg: "), "{summary}");
    assert!(summary.contains("  locked.png: "), "{summary}");
    assert!(summary.contains("The folder private couldn't be read"));
    assert_eq!(tree(&folder.path("Holiday (converted)")), ["beach.jxl"]);
}

#[test]
fn a_run_that_converts_nothing_leaves_no_folder_behind() {
    let folder = Folder::new();
    let holiday = folder.path("Holiday");
    fs::create_dir(&holiday).unwrap();

    let empty = converto(&holiday);
    // Dropped, so the folder for results is needed at first.
    folder.generate(FLAT, &["-frames:v", "1", "-q:v", "31"], "Holiday/tiny.jpg");
    let dropped = converto(&holiday);

    assert_eq!(empty.status.code(), Some(0), "{empty:?}");
    assert_eq!(text(&empty.stdout), "No images or videos here.\n");
    assert_eq!(dropped.status.code(), Some(0), "{dropped:?}");
    assert!(text(&dropped.stdout).contains("tiny.jpg"), "{dropped:?}");
    assert_eq!(tree(folder.0.path()), ["Holiday/tiny.jpg"]);
}

#[test]
fn the_run_stops_if_the_folder_for_results_cannot_be_created() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    set_mode(folder.0.path(), 0o555);

    let output = converto(&folder.path("Holiday"));

    set_mode(folder.0.path(), 0o755);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(text(&output.stderr).contains("Holiday (converted) couldn't be created"));
    assert_eq!(text(&output.stdout), "");
}

#[test]
fn a_second_run_cannot_use_the_same_work_folder() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let holiday = folder.path("Holiday");
    let first = WorkFolder::open(&folder.path("Holiday (converted)"), &holiday).unwrap();

    let second = converto(&holiday);

    assert_eq!(second.status.code(), Some(1), "{second:?}");
    assert!(text(&second.stderr).contains("another run is using"));
    assert_eq!(text(&second.stdout), "");
    drop(first);
    assert_eq!(tree(folder.0.path()), ["Holiday/beach.png"]);
    assert_eq!(converto(&holiday).status.code(), Some(0));
}

#[test]
fn the_results_of_a_private_folder_stay_private() {
    let folder = Folder::new();
    let beach = folder.png(DETAILED, "Holiday/private/beach.png");
    let private = folder.path("Holiday/private");
    for (path, mode) in [(&beach, 0o640), (&private, 0o750)] {
        chown(path, None, Some(another_group())).unwrap();
        set_mode(path, mode);
    }

    assert_eq!(converto(&folder.path("Holiday")).status.code(), Some(0));

    let results = folder.path("Holiday (converted)/private");
    for (original, result) in [(beach, results.join("beach.jxl")), (private, results)] {
        let [original, result] = [original, result].map(|path| fs::metadata(path).unwrap());
        assert_eq!(
            (result.gid(), result.mode()),
            (original.gid(), original.mode())
        );
    }
}

/// Runs the real tools, but holds each `cjxl` back until a number of them are running.
struct Gathering {
    changed: Condvar,
    expected: usize,
    state: Mutex<Gathered>,
}

#[derive(Default)]
struct Gathered {
    is_over: bool,
    most: usize,
    running: usize,
}

impl Exec for Gathering {
    fn run(&self, command: Command, on_output: &mut dyn FnMut(&[u8])) -> io::Result<Ending> {
        const LONG_ENOUGH: Duration = Duration::from_secs(20);

        if command.get_program() != "cjxl" || command.get_args().any(|arg| arg == "--version") {
            return Installed.run(command, on_output);
        }
        let mut state = self.state.lock().unwrap();
        state.running += 1;
        state.most = state.most.max(state.running);
        state.is_over |= state.most >= self.expected;
        self.changed.notify_all();
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, LONG_ENOUGH, |state| !state.is_over)
            .unwrap();
        state.is_over = true;
        drop(state);

        let ending = Installed.run(command, on_output);
        self.state.lock().unwrap().running -= 1;
        ending
    }
}

#[test]
fn half_as_many_images_run_at_once_as_there_are_cores() {
    let expected = (thread::available_parallelism().unwrap().get() / 2).max(1);
    let folder = Folder::new();
    let first = folder.png(DETAILED, "Holiday/0.png");
    for number in 1..expected * 2 {
        fs::copy(&first, folder.path(&format!("Holiday/{number}.png"))).unwrap();
    }
    let gathering = Gathering {
        changed: Condvar::new(),
        expected,
        state: Mutex::default(),
    };
    let holiday = folder.path("Holiday");
    let args = ["converto", holiday.to_str().unwrap()];
    let cli = Cli::try_parse_from(args.into_iter().chain(CHOICES.split(' '))).unwrap();
    let (events, _received) = mpsc::channel();

    converto::run::run(&gathering, &cli.target, cli.choices().unwrap(), &events).unwrap();

    assert_eq!(gathering.state.into_inner().unwrap().most, expected);
    assert_eq!(
        tree(&folder.path("Holiday (converted)")).len(),
        expected * 2
    );
}

/// A disk image, which macOS can create and mount without a password.
#[cfg(target_os = "macos")]
struct Disk<'a>(&'a Path);

#[cfg(target_os = "macos")]
impl<'a> Disk<'a> {
    fn mount(image: &Path, at: &'a Path) -> Self {
        fs::create_dir(at).unwrap();
        let create = "create -quiet -size 20m -fs APFS -volname Photos";
        files::tool("hdiutil", &create.split(' ').collect::<Vec<_>>(), image);
        let image = image.to_str().unwrap();
        let attach = ["attach", "-quiet", "-nobrowse", image, "-mountpoint"];
        files::tool("hdiutil", &attach, at);
        Self(at)
    }
}

#[cfg(target_os = "macos")]
impl Drop for Disk<'_> {
    fn drop(&mut self) {
        files::tool("hdiutil", &["detach", "-quiet", "-force"], self.0);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_whole_disk_keeps_its_results_at_its_top_level_and_is_left_out_of_a_folder_around_it() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let stick = folder.path("Holiday/Stick");
    let _disk = Disk::mount(&folder.path("stick.dmg"), &stick);
    folder.png(DETAILED, "Holiday/Stick/sunset.png");
    let on_stick = || {
        let mut names = tree(&stick);
        names.retain(|name| !name.starts_with('.'));
        names
    };

    let around = converto(&folder.path("Holiday"));

    assert_eq!(around.status.code(), Some(0), "{around:?}");
    assert_eq!(tree(&folder.path("Holiday (converted)")), ["beach.jxl"]);
    assert_eq!(on_stick(), ["sunset.png"]);

    for summary in [
        "1 converted, 0 left as they were, 0 failed, 0 skipped",
        "Skipped:\n  1 because it's already converted\n\n",
    ] {
        let output = converto(&stick);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(text(&output.stdout).contains(summary), "{output:?}");
        assert_eq!(on_stick(), ["Stick (converted)/sunset.jxl", "sunset.png"]);
    }
}

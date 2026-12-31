use std::env;
use std::fs::{self, File, FileTimes, Permissions};
use std::io;
use std::ops::ControlFlow;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use clap::Parser;
use converto::cli::Cli;
use converto::exec::{Ending, Exec, Installed};
use converto::memory::Memory;
use converto::replace::{SystemTrash, WorkFolder};
use converto::run::{Event, RunError};
use converto::scan::Kind;

use crate::files::{DETAILED, FLAT, Folder, cut_short, text};
use crate::live_photos::{IDENTIFIER, live_photo_video};
use crate::missing::Without;
use crate::one_image::tiff;
use crate::tools::{read, tool};
use crate::videos::{CLIP, H264};

#[path = "folder/conversation.rs"]
mod conversation;
#[path = "folder/dry_run.rs"]
mod dry_run;
#[path = "folder/estimate.rs"]
pub mod estimate;
#[path = "folder/interruption.rs"]
pub mod interruption;
#[path = "folder/progress.rs"]
mod progress;
#[path = "folder/renames.rs"]
mod renames;
#[path = "folder/space.rs"]
mod space;

const CHOICES: &str = "--images jxl --videos h265 --originals keep --mode fast";
pub const PLENTY: Memory = Memory { installed: 1 << 40 };
const WEBP: &str = "--images webp --videos h265 --originals keep --mode fast";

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

fn run_with(exec: &impl Exec, target: &Path, choices: &str) -> Result<(), RunError> {
    run_with_memory(exec, target, choices, PLENTY).map(drop)
}

pub fn run_with_memory(
    exec: &impl Exec,
    target: &Path,
    choices: &str,
    memory: Memory,
) -> Result<Vec<Event>, RunError> {
    let args = ["converto", target.to_str().unwrap()];
    let cli = Cli::try_parse_from(args.into_iter().chain(choices.split(' '))).unwrap();
    let (events, received) = mpsc::channel();
    converto::run::run(
        exec,
        &SystemTrash::new(Arc::default(), None, None),
        &cli.target,
        None,
        memory,
        cli.choices().unwrap(),
        &events,
    )?;
    drop(events);
    Ok(received.into_iter().collect())
}

/// Puts stand-ins for some tools first on the path. Each runs some shell commands, which can use
/// its name as `$tool`, before it becomes the real one.
fn path_with_tools_after(commands: &str, tools: &[&str], folder: &Folder) -> String {
    let path = env::var("PATH").unwrap();
    let stand_ins = folder.path("tools");
    fs::create_dir(&stand_ins).unwrap();
    for tool in tools {
        let real = env::split_paths(&path)
            .map(|place| place.join(tool))
            .find(|place| place.is_file())
            .expect("every tool is installed");
        let script = format!(
            "#!/bin/sh\ntool={tool}\n{commands}\nexec '{}' \"$@\"\n",
            real.display()
        );
        fs::write(stand_ins.join(tool), script).unwrap();
        set_mode(&stand_ins.join(tool), 0o755);
    }
    format!("{}:{path}", stand_ins.display())
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// One of this user's groups, and not the one that new files get if there's another.
fn another_group() -> u32 {
    let groups = read(Command::new("id").arg("-G"));
    groups.split_whitespace().last().unwrap().parse().unwrap()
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
    let notices = text(&output.stderr);
    assert!(notices.starts_with("Found 2 images ("), "{notices}");
    assert_eq!(notices.lines().count(), 1, "{notices}");
    let summary = text(&output.stdout);
    assert!(summary.contains("“Holiday (converted)”"), "{summary}");
    assert!(
        summary.ends_with("\n\n  ✓      2  converted\n"),
        "{summary}"
    );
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
    assert!(summary.contains("1 already converted\n"), "{summary}");
    assert!(
        summary.starts_with("Skipped, but its result may be out of date\n  beach.png\n"),
        "{summary}"
    );
    assert!(
        summary.contains("1 with a result that may be out of date, listed above\n"),
        "{summary}"
    );
    assert_eq!(tree(&results), ["2024/sunset.webp", "beach.jxl"]);
    assert_eq!(fs::read(results.join("beach.jxl")).unwrap(), result);
}

#[test]
fn photos_with_the_same_name_and_date_never_count_as_converted_because_of_one_result() {
    const TOO_DEEP_FOR_WEBP: [&str; 6] = ["-frames:v", "1", "-c:v", "png", "-pix_fmt", "rgb48be"];
    let folder = Folder::new();
    let photos = ["Holiday/IMG_1.PNG", "Holiday/IMG_1.jpg"].map(|name| folder.path(name));
    folder.generate(DETAILED, &TOO_DEEP_FOR_WEBP, "Holiday/IMG_1.PNG");
    folder.jpeg("2", "Holiday/IMG_1.jpg");
    for photo in &photos {
        date(photo);
    }
    let holiday = folder.path("Holiday");
    let results = folder.path("Holiday (converted)");

    run_with(&Installed::default(), &holiday, WEBP).unwrap();
    assert_eq!(tree(&results), ["IMG_1.jpg.webp"]);
    for _ in 0..2 {
        run_with(&Installed::default(), &holiday, CHOICES).unwrap();
        assert_eq!(tree(&results), ["IMG_1.PNG.jxl", "IMG_1.jpg.webp"]);
    }

    let singles = folder.path("Singles");
    fs::create_dir(&singles).unwrap();
    for (first, second) in [(&photos[0], &photos[1]), (&photos[1], &photos[0])] {
        let [first, second] = [first, second].map(|photo| {
            let single = singles.join(photo.file_name().unwrap());
            (photo, single)
        });
        let add = |(photo, single): &(&PathBuf, PathBuf)| {
            fs::copy(photo, single).unwrap();
            date(single);
        };
        add(&first);
        run_with(&Installed::default(), &first.1, CHOICES).unwrap();
        add(&second);
        let before = tree(&singles);

        let assert_unclear = |single: &Path| {
            let output = Command::new(env!("CARGO_BIN_EXE_converto"))
                .arg(single)
                .args(CHOICES.split(' '))
                .output()
                .unwrap();
            let summary = text(&output.stdout);
            assert!(
                summary.contains("could be from this file or another"),
                "{summary}"
            );
        };
        assert_unclear(&first.1);
        assert_unclear(&second.1);
        // One that can't be opened may be the one that was converted.
        set_mode(&first.1, 0o000);
        assert_unclear(&second.1);
        assert_eq!(tree(&singles), before);
        fs::remove_dir_all(&singles).unwrap();
        fs::create_dir(&singles).unwrap();
    }
}

/// Gives a file the date that every file here with a namesake has.
fn date(path: &Path) {
    let day = SystemTime::UNIX_EPOCH + Duration::from_hours(24);
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(day).unwrap();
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
    let notices = text(&output.stderr);
    assert!(notices.contains("broken.jpg failed: "), "{notices}");
    assert!(notices.contains("locked.png failed: "), "{notices}");
    assert!(notices.starts_with("Found 2 images ("), "{notices}");
    assert_eq!(notices.lines().count(), 3, "{notices}");
    assert!(summary.contains("  private: "), "{summary}");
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
    assert_eq!(text(&empty.stdout), "No images or videos here\n");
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
fn a_work_folder_left_with_only_finders_file_is_removed_and_with_anything_else_is_kept() {
    type Leave = fn(&Path);
    let cases: [(&str, Leave, &[&str]); 5] = [
        (
            "only Finder's file",
            |file| fs::write(file, "Finder's").unwrap(),
            &[],
        ),
        (
            "Finder's file as macOS stores it on exFAT",
            |file| {
                fs::write(file, "Finder's").unwrap();
                fs::write(file.with_file_name("._.DS_Store"), "its attributes").unwrap();
            },
            &[],
        ),
        (
            "another file too",
            |file| {
                fs::write(file, "Finder's").unwrap();
                fs::write(file.with_file_name(".other"), "someone else's").unwrap();
            },
            &[".converto/.DS_Store", ".converto/.other"],
        ),
        (
            "a folder with its name",
            |file| {
                fs::create_dir(file).unwrap();
                fs::write(file.join("other"), "someone else's").unwrap();
            },
            &[".converto/.DS_Store/other"],
        ),
        (
            "a link with its name",
            |file| symlink("nowhere", file).unwrap(),
            &[".converto/.DS_Store"],
        ),
    ];
    for (case, leave, kept) in cases {
        let folder = Folder::new();
        folder.png(DETAILED, "Holiday/beach.png");
        let holiday = folder.path("Holiday");
        let results = folder.path("Holiday (converted)");
        fs::create_dir_all(results.join(".converto")).unwrap();
        leave(&results.join(".converto/.DS_Store"));
        let before = dry_run::state(folder.0.path());

        let previewed = converto_with(&holiday, &["--dry-run"]);

        assert_eq!(previewed.status.code(), Some(0), "{case}: {previewed:?}");
        assert_eq!(dry_run::state(folder.0.path()), before, "{case}");

        let output = converto(&holiday);

        assert_eq!(output.status.code(), Some(0), "{case}: {output:?}");
        assert_eq!(tree(&results), [kept, &["beach.jxl"]].concat(), "{case}");
        assert_eq!(
            results.join(".converto").exists(),
            !kept.is_empty(),
            "{case}"
        );
    }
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

/// Runs converto as if this folder were the user's home.
fn converto_at_home(home: &Path, target: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(target)
        .args(CHOICES.split(' '))
        .env("HOME", home)
        .output()
        .unwrap()
}

#[test]
fn hidden_linked_and_closed_items_and_repositories_are_left_alone() {
    let folder = Folder::new();
    let beach = folder.png(DETAILED, "Home/beach.png");
    let copy = |name: &str| {
        let path = folder.path("Home").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(&beach, &path).unwrap();
        path
    };
    // The target is in a repository itself.
    fs::create_dir(folder.path("Home/.git")).unwrap();
    for name in [
        ".cache/a.png",
        ".hidden.png",
        "Camera/AVCHD/a.png",
        "Film.fcpbundle/a.png",
        "Pictures/Photos Library.PHOTOSLIBRARY/originals/a.png",
        "code/site/logo.png",
        "code/submodule/logo.png",
    ] {
        copy(name);
    }
    fs::create_dir(folder.path("Home/code/site/.git")).unwrap();
    fs::write(folder.path("Home/code/submodule/.git"), "gitdir: ..").unwrap();
    fs::hard_link(copy("one.png"), folder.path("Home/other.png")).unwrap();
    symlink(&beach, folder.path("Home/link.png")).unwrap();
    let mut closed = 3;
    if cfg!(target_os = "macos") {
        copy("Library/a.png");
        // One that only macOS knows about.
        copy("Letter.rtfd/a.png");
        closed += 2;
        let marked = [copy("marked.png"), copy("Marked/a.png")];
        tool("chflags", &["hidden"], &marked[0]);
        tool("chflags", &["hidden"], marked[1].parent().unwrap());
    }

    let output = converto_at_home(&folder.path("Home"), &folder.path("Home"));

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(tree(&folder.path("Home (converted)")), ["beach.jxl"]);
    let summary = text(&output.stdout);
    assert!(
        summary.contains(&format!(
            "
  ✓      1  converted
  ○      {}  folders not opened
            {closed} belong to an app, a disc, or a camcorder
            2 Git repositories
",
            closed + 2
        )),
        "{summary}"
    );
}

#[test]
fn a_folder_with_only_hard_linked_photos_says_why_they_are_left_alone() {
    let folder = Folder::new();
    let beach = folder.png(DETAILED, "Holiday/beach.png");
    fs::hard_link(&beach, folder.path("beach.png")).unwrap();
    fs::hard_link(&beach, folder.path("Holiday/pier.avif")).unwrap();
    let why = "No images or videos here, apart from 1 that would free no space, because it has more than \
        one name on the disk";

    let output = converto(&folder.path("Holiday"));
    let previewed = converto_with(&folder.path("Holiday"), &["--dry-run"]);

    assert!(text(&output.stdout).contains(why), "{output:?}");
    assert!(text(&previewed.stderr).contains(why), "{previewed:?}");
}

#[test]
fn a_tool_that_starts_but_cannot_decode_is_named_as_the_problem() {
    let folder = Folder::new();
    folder.bmp("Holiday/logo.bmp");
    folder.tiff(tiff::RGB, "raw", "Holiday/scan.tif");
    let broken = "case \"$*\" in *_pipe*) echo 'no such library' >&2; exit 1;; esac";

    let output = Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(folder.path("Holiday"))
        .args(CHOICES.split(' '))
        .env("PATH", path_with_tools_after(broken, &["ffmpeg"], &folder))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let failed = "`ffmpeg` gave an error: no such library\n";
    let summary = text(&output.stdout);
    assert_eq!(summary.matches(failed).count(), 2, "{summary}");
}

#[test]
fn a_closed_folder_or_anything_inside_it_is_refused_as_a_target() {
    let folder = Folder::new();
    let home = folder.path("Home");
    let photo = folder.png(DETAILED, "Home/Photos.photoslibrary/originals/a.png");
    folder.png(DETAILED, "Home/Film/VIDEO_TS/a.png");
    let link = folder.path("Home/link");
    symlink(photo.parent().unwrap(), &link).unwrap();
    let mut refused = vec![
        folder.path("Home/Film/VIDEO_TS"),
        folder.path("Home/Photos.photoslibrary"),
        link.join("a.png"),
        link,
        photo,
    ];
    if cfg!(target_os = "macos") {
        folder.png(DETAILED, "Home/Library/Caches/a.png");
        folder.png(DETAILED, "Home/Library/Mobile Documents/Old.app/a.png");
        refused.extend([
            folder.path("Home/Library"),
            folder.path("Home/Library/Caches/a.png"),
            folder.path("Home/Library/Mobile Documents/Old.app"),
        ]);
    }
    let before = tree(folder.0.path());

    for target in refused {
        let output = converto_at_home(&home, &target);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(
            text(&output.stderr).contains("belong to an app"),
            "{output:?}"
        );
    }
    assert_eq!(tree(folder.0.path()), before);
}

#[test]
fn a_link_cannot_lead_results_into_a_closed_folder() {
    for link in ["Trip (converted)", "Trip (converted)/day"] {
        let folder = Folder::new();
        folder.png(DETAILED, "Trip/day/morning/a.png");
        folder.png(DETAILED, "Photos.photoslibrary/originals/b.png");
        let link = folder.path(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(folder.path("Photos.photoslibrary/originals"), link).unwrap();
        let before = tree(folder.0.path());

        let output = converto(&folder.path("Trip"));

        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let error = text(&output.stderr);
        assert!(error.contains("Photos.photoslibrary belong to"), "{error}");
        assert_eq!(tree(folder.0.path()), before);
    }
}

#[test]
fn a_link_can_lead_results_to_an_ordinary_folder() {
    let folder = Folder::new();
    folder.png(DETAILED, "Trip/day/a.png");
    fs::create_dir(folder.path("Elsewhere")).unwrap();
    symlink(folder.path("Elsewhere"), folder.path("Trip (converted)")).unwrap();

    let output = converto(&folder.path("Trip"));

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(tree(&folder.path("Elsewhere")), ["day/a.jxl"]);
}

#[cfg(target_os = "macos")]
#[test]
fn cloud_folders_work_as_targets_but_closed_folders_inside_them_are_left_alone() {
    let folder = Folder::new();
    for drive in [
        // Named after an account, whose domain can look like an app.
        "Library/CloudStorage/GoogleDrive-jo@studio.app",
        "Library/Mobile Documents/Drive",
    ] {
        folder.png(DETAILED, &format!("{drive}/beach.png"));
        folder.png(DETAILED, &format!("{drive}/Film.fcpbundle/a.png"));

        let output = converto_at_home(folder.0.path(), &folder.path(drive));

        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let results = folder.path(&format!("{drive} (converted)"));
        assert_eq!(tree(&results), ["beach.jxl"]);
    }
}

/// The start of a raw photo or video from a Canon camera, up to what says which it is.
fn canon_file(writer: &str) -> Vec<u8> {
    [
        &b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom"[..],
        b"\0\0\0\x46moov\0\0\0\x3Euuid",
        b"\x85\xC0\xB6\x87\x82\x0F\x11\xE0\x81\x11\xF4\xCE\x46\x2B\x6A\x48",
        b"\0\0\0\x26CNCV",
        writer.as_bytes(),
    ]
    .concat()
}

/// The start of a TIFF whose only directory has these tags, each with one 16-bit number.
pub fn tiff_with(tags: &[(u16, u16)]) -> Vec<u8> {
    let mut tiff = b"MM\0*\0\0\0\x08".to_vec();
    tiff.extend(u16::try_from(tags.len()).unwrap().to_be_bytes());
    for (tag, value) in tags {
        tiff.extend(tag.to_be_bytes());
        tiff.extend(b"\0\x03\0\0\0\x01");
        tiff.extend(value.to_be_bytes());
        tiff.extend(b"\0\0");
    }
    tiff.extend([0; 4]);
    tiff
}

/// Adds images that converto can't convert, and other files that it doesn't recognise.
fn add_unsupported_images(folder: &Folder) {
    const DNG_VERSION: (u16, u16) = (0xC612, 0x0104);
    const LEAF: (u16, u16) = (34310, 0);
    const MAKE: (u16, u16) = (0x010F, 0);
    const RGB: (u16, u16) = (0x0106, 2);
    const SENSOR_DATA: (u16, u16) = (0x0106, 32803);
    const SMALLER_PICTURES: (u16, u16) = (0x014A, 0);
    const AVIF: &[u8] = b"\0\0\0\x1Cftypmif1\0\0\0\0mif1miafavif";

    let canon = canon_file("CanonCR3_001/00.09.00/00.00.00");
    let dng = tiff_with(&[RGB, DNG_VERSION]);
    let camera = tiff_with(&[RGB, MAKE]);
    let whole = tiff_with(&[RGB]);
    fs::create_dir_all(folder.path("Holiday")).unwrap();
    for (name, contents) in [
        ("canon.cr3", &canon[..]),
        ("canon.mp4", &canon),
        ("cut.jpeg", &whole[..whole.len() - 8]),
        ("dng.dng", &dng),
        ("dng.jpeg", &dng),
        ("dng.tif", &dng),
        ("fuji.jpg", b"FUJIFILMCCD-RAW 0201FF000001\0"),
        ("fuji.raf", b"FUJIFILMCCD-RAW 0201FF000001\0"),
        ("leaf.jpeg", &tiff_with(&[RGB, LEAF])),
        ("nikon.jpeg", &tiff_with(&[RGB, SMALLER_PICTURES])),
        ("nikon.nef", &tiff_with(&[RGB, SMALLER_PICTURES])),
        ("other.JPEG", &dng),
        ("pentax.jpeg", &tiff_with(&[SENSOR_DATA])),
        ("phase-one.jpeg", &camera),
        ("photo.unknown", AVIF),
        ("right.avif", AVIF),
        ("right.heif", AVIF),
        ("scan.tif", &camera),
        ("web.png", AVIF),
        // None of these is an image.
        ("BMW.txt", b"BMW is a maker of cars and motorcycles"),
        (
            "canon-film.mp4",
            &canon_file("CanonCRM0001/02.09.00/00.00.00"),
        ),
        ("film.mp4", b"\0\0\0\x18ftypisom\0\0\0\0isommp42"),
        ("game.ts", b"MMORPG.start();"),
        ("notes.jpg", b"not a picture"),
    ] {
        fs::write(folder.path("Holiday").join(name), contents).unwrap();
    }
    let picture = |codec| ["-frames:v", "1", "-c:v", codec, "-f", "image2"];
    for name in ["old.bmp", "old.dib", "old.webp"] {
        folder.generate(FLAT, &picture("bmp"), &format!("Holiday/{name}"));
    }
    for name in ["scan.jpeg", "whole.tif", "whole.tiff"] {
        folder.generate(FLAT, &picture("tiff"), &format!("Holiday/{name}"));
    }
}

#[test]
fn unsupported_images_are_named_for_what_they_are_and_wrong_extensions_are_reported() {
    const IMAGES: &str = "--only images --images jxl --originals keep --mode fast";
    const SEVERAL: &str =
        "it's a TIFF with several pages or pictures, and all but one would be lost";
    const VIDEOS: &str = "--only videos --videos h265 --originals keep --mode fast";
    const OTHER_COLOURS: &str = "it's a TIFF in CMYK or other colours that converto can't convert";
    const RAW: &str = "it's a raw photo or AVIF, which converto can't convert";

    let folder = Folder::new();
    add_unsupported_images(&folder);
    // Its result has the right extension.
    folder.png(DETAILED, "Holiday/beach.jpg");
    let run = |target: &str, flags: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_converto"))
            .arg(folder.path(target))
            .args(flags.split(' '))
            .output()
            .unwrap();
        text(&output.stdout).to_owned()
    };

    let listed = run("Holiday", &format!("{IMAGES} --dry-run"));

    for (file, why) in [
        ("dng.jpeg (really .dng)", RAW),
        ("scan.jpeg (really .tif)", OTHER_COLOURS),
        ("nikon.jpeg (really a TIFF or raw photo)", SEVERAL),
        ("whole.tiff", OTHER_COLOURS),
        ("dng.dng", RAW),
        ("nikon.nef", RAW),
    ] {
        let line = format!("would skip      {file}, because {why}\n");
        assert!(listed.contains(&line), "{line}{listed}");
    }
    assert!(listed.contains("beach.jpg → beach.jxl\n"), "{listed}");

    let single = run("Holiday/dng.jpeg", IMAGES);
    assert!(
        single.ends_with("can't convert. Despite its name, it's really .dng.\n"),
        "{single}"
    );

    let summary = run("Holiday", IMAGES);
    assert!(
        summary.ends_with(
            "
  ✓      3  converted
            2 TIFFs and BMPs became JPEG XL lossless, which keeps every pixel, because `--tiffs-and-bmps` wasn't given
  ○     24  skipped
            14 in raw or AVIF, which converto can't convert
            3 in TIFF, with extra channels or unusual opacity
            3 in TIFF, in CMYK or other colours converto can't convert
            1 damaged
            1 in TIFF, with several pages or pictures
            1 with an unfamiliar extension
            1 in an unsupported format

  2 files named .jpeg are really .dng.
  5 files named .jpeg are really TIFFs or raw photos.
  1 file named .jpeg is really .tif.
  1 file named .jpg is really .raf.
  1 file named .mp4 is really .cr3.
  1 file named .png is really .avif.
  1 file named .tif is really .dng.
"
        ),
        "{summary}"
    );

    let again = run("Holiday", IMAGES);
    assert!(!again.contains("really .png"), "{again}");

    let videos = run("Holiday", VIDEOS);
    assert!(!videos.contains("really"), "{videos}");
}

#[test]
fn a_tool_that_only_one_original_needs_is_missed_before_anything_converts() {
    let folder = Folder::new();
    let beach = folder.png(DETAILED, "Holiday/beach.png");
    let sunset = folder.path("Holiday/sunset.jxl");
    let args = ["--quiet", "-d", "0", "-e", "1", beach.to_str().unwrap()];
    tool("cjxl", &args, &sunset);
    let holiday = folder.path("Holiday");

    let error = run_with(&Without("djxl"), &holiday, WEBP).unwrap_err();

    assert!(error.to_string().contains("`djxl` isn't installed"));
    assert_eq!(
        tree(folder.0.path()),
        ["Holiday/beach.png", "Holiday/sunset.jxl"]
    );

    run_with(&Installed::default(), &holiday, WEBP).unwrap();

    assert_eq!(
        tree(&folder.path("Holiday (converted)")),
        ["beach.webp", "sunset.webp"]
    );
}

/// Generates a photo and a video that share a name, as an iPhone does for a Live Photo, or without
/// Apple's identifier.
fn live_photo(folder: &Folder, photo: &str, video: &str, identifier: Option<&str>) {
    folder.png(DETAILED, photo);
    live_photo_video(folder, video, identifier);
}

/// Adds the identifier of a Live Photo as an iPhone does, among details of Apple's own in the EXIF.
fn name_live_photo(jpeg: &Path, identifier: &str) {
    let apple = [
        &b"Apple iOS\0\0\x01MM\0\x01"[..],
        b"\0\x11\0\x02\0\0\0\x25\0\0\0\x20\0\0\0\0",
        identifier.as_bytes(),
        b"\0",
    ]
    .concat();
    let length = u8::try_from(apple.len()).unwrap();
    let exif = [
        &b"Exif\0\0MM\0*\0\0\0\x08"[..],
        b"\0\x01\x87\x69\0\x04\0\0\0\x01\0\0\0\x1A\0\0\0\0",
        &[
            0, 1, 0x92, 0x7C, 0, 7, 0, 0, 0, length, 0, 0, 0, 44, 0, 0, 0, 0,
        ],
        &apple,
    ]
    .concat();
    let length = u8::try_from(exif.len() + 2).unwrap();
    let mut bytes = fs::read(jpeg).unwrap();
    bytes.splice(2..2, [&[0xFF, 0xE1, 0, length], &exif[..]].concat());
    fs::write(jpeg, bytes).unwrap();
}

#[test]
fn both_halves_of_a_live_photo_are_left_alone_whatever_the_run_converts() {
    let folder = Folder::new();
    let identifier = Some(IDENTIFIER);
    live_photo(&folder, "Trip/IMG_1.PNG", "Trip/img_1.MOV", identifier);
    live_photo(&folder, "Trip/IMG_2.png", "Trip/IMG_2.mov", None);
    // The same name twice, in another case and with one letter stored in two ways.
    live_photo(
        &folder,
        "Trip/caf\u{e9} \u{39f}\u{3a3}.png",
        "Trip/cafe\u{301} \u{3bf}\u{3c3}.mov",
        identifier,
    );
    // `icloudpd` adds this to the name of a HEIC's video.
    live_photo(&folder, "Trip/IMG_5.png", "Trip/IMG_5_HEVC.MOV", identifier);
    // Without its last part, this one can't say that it had an identifier.
    live_photo(&folder, "Trip/IMG_3.png", "Trip/IMG_3.mov", identifier);
    let movie = fs::read(folder.path("Trip/IMG_3.mov")).unwrap();
    fs::write(folder.path("Trip/IMG_3.mov"), &movie[..movie.len() - 100]).unwrap();
    // Google Takeout names the video so, and other programs can drop the identifier from it.
    live_photo(&folder, "Trip/IMG_6.png", "Trip/IMG_6.MP4", identifier);
    live_photo_video(&folder, "Trip/IMG_7.mp4", None);
    name_live_photo(&folder.jpeg("2", "Trip/IMG_7.jpg"), IDENTIFIER);
    live_photo(&folder, "Trip/IMG_8.png", "Trip/IMG_8.mkv", identifier);
    live_photo(&folder, "Trip/IMG_21.png", "Trip/IMG_21.mp4", None);
    live_photo(&folder, "Trip/IMG_22.png", "Trip/IMG_22.mkv", None);
    let trip = folder.path("Trip");
    live_photo(&folder, "Trip/IMG_4.png", "Trip/IMG_4.mov", identifier);
    fs::rename(trip.join("IMG_4.png"), trip.join("IMG_4")).unwrap();
    live_photo(&folder, "Trip/IMG_9.png", "Trip/IMG_9.mov", identifier);
    fs::rename(trip.join("IMG_9.mov"), trip.join("IMG_9")).unwrap();
    live_photo_video(&folder, "Trip/IMG_10.mov", identifier);
    fs::rename(trip.join("IMG_10.mov"), trip.join("IMG_10.qt")).unwrap();
    folder.png(DETAILED, "Trip/IMG_10.png");
    let names = tree(&trip);

    for target in [
        &trip,
        &trip.join("IMG_1.PNG"),
        &trip.join("img_1.MOV"),
        &trip.join("IMG_4.mov"),
        &trip.join("IMG_6.MP4"),
        &trip.join("IMG_7.jpg"),
        &trip.join("IMG_9.png"),
        &trip.join("IMG_10.png"),
    ] {
        for formats in [
            "--only images --images jxl",
            "--only videos --videos h265",
            "--images jxl --videos h265",
        ] {
            let output = Command::new(env!("CARGO_BIN_EXE_converto"))
                .arg(target)
                .args(formats.split(' '))
                .args(["--originals", "keep", "--mode", "fast"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(0), "{output:?}");
            let summary = text(&output.stdout);
            assert!(
                summary.contains("a Live Photo, whose two files belong together"),
                "{target:?} {formats}: {summary}"
            );
        }
    }
    assert_eq!(tree(&trip), names);
    let results = tree(&folder.path("Trip (converted)"));
    for result in [
        "IMG_2.jxl",
        "IMG_2.mp4",
        "IMG_21.jxl",
        "IMG_21.mp4",
        "IMG_22.jxl",
        "IMG_22.mkv",
    ] {
        assert!(results.contains(&result.to_owned()), "{results:?}");
    }
    assert!(
        results.iter().all(|name| name.contains("_2")),
        "{results:?}"
    );
}

#[test]
fn a_photo_and_video_that_share_a_name_are_left_alone_without_ffprobe() {
    let folder = Folder::new();
    live_photo(&folder, "Trip/IMG_1.png", "Trip/IMG_1.mov", None);
    let trip = folder.path("Trip");

    run_with(&Without("ffprobe"), &trip, CHOICES).unwrap();

    assert_eq!(tree(folder.0.path()), ["Trip/IMG_1.mov", "Trip/IMG_1.png"]);
}

/// Runs the real tools, but holds each encoder back until a number of images and a video are being
/// encoded.
struct Gathering {
    changed: Condvar,
    images_expected: usize,
    state: Mutex<Gathered>,
}

#[derive(Default)]
struct Gathered {
    images: Running,
    is_over: bool,
    /// Whether an image and a video were ever being encoded at the same time.
    is_shared: bool,
    videos: Running,
}

#[derive(Default)]
struct Running {
    most: usize,
    now: usize,
}

impl Gathered {
    fn running(&mut self, encoder: Kind) -> &mut Running {
        match encoder {
            Kind::Image => &mut self.images,
            Kind::Video => &mut self.videos,
        }
    }
}

fn kind_encoded_by(command: &Command) -> Option<Kind> {
    let has = |wanted: &str| command.get_args().any(|arg| arg == wanted);
    match command.get_program().to_str()? {
        "cjxl" if !has("--version") => Some(Kind::Image),
        "ffmpeg" if has("-i") => Some(Kind::Video),
        _ => None,
    }
}

impl Exec for Gathering {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        const LONG_ENOUGH: Duration = Duration::from_secs(20);

        let Some(kind) = kind_encoded_by(&command) else {
            return Installed::default().run(command, on_output);
        };
        let mut state = self.state.lock().unwrap();
        let running = state.running(kind);
        running.now += 1;
        running.most = running.most.max(running.now);
        state.is_shared |= state.images.now > 0 && state.videos.now > 0;
        state.is_over |= state.images.most >= self.images_expected && state.videos.most >= 1;
        self.changed.notify_all();
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, LONG_ENOUGH, |state| !state.is_over)
            .unwrap();
        state.is_over = true;
        drop(state);

        let ending = Installed::default().run(command, on_output);
        self.state.lock().unwrap().running(kind).now -= 1;
        ending
    }
}

#[test]
fn one_video_is_encoded_at_a_time_beside_half_as_many_images_as_there_are_cores() {
    let expected = (thread::available_parallelism().unwrap().get() / 2).max(1);
    let folder = Folder::new();
    let first = folder.png(DETAILED, "Holiday/0.png");
    for number in 1..expected * 2 {
        fs::copy(&first, folder.path(&format!("Holiday/{number}.png"))).unwrap();
    }
    let h264: Vec<_> = H264.split(' ').collect();
    for name in ["Holiday/a.mp4", "Holiday/b.mp4"] {
        folder.generate(CLIP, &h264, name);
    }
    let gathering = Gathering {
        changed: Condvar::new(),
        images_expected: expected,
        state: Mutex::default(),
    };
    let holiday = folder.path("Holiday");

    run_with(&gathering, &holiday, CHOICES).unwrap();

    let state = gathering.state.into_inner().unwrap();
    assert_eq!((state.images.most, state.videos.most), (expected, 1));
    assert_eq!(
        tree(&folder.path("Holiday (converted)")).len(),
        expected * 2 + 2
    );
}

#[test]
fn images_wait_while_a_video_needs_the_memory_and_every_result_is_the_same() {
    const TOO_LITTLE: Memory = Memory { installed: 1 << 28 };
    let folder = Folder::new();
    let first = folder.png(DETAILED, "Holiday/0.png");
    for number in 1..8 {
        fs::copy(&first, folder.path(&format!("Holiday/{number}.png"))).unwrap();
    }
    let h264: Vec<_> = H264.split(' ').collect();
    for name in ["Holiday/a.mp4", "Holiday/b.mp4"] {
        folder.generate(CLIP, &h264, name);
    }
    let holiday = folder.path("Holiday");
    let results = folder.path("Holiday (converted)");

    for videos in ["av1", "h265"] {
        let choices = format!("--images jxl --videos {videos} --originals keep --mode fast");
        let convert = |memory| {
            let gathering = Gathering {
                changed: Condvar::new(),
                images_expected: 0,
                state: Mutex::new(Gathered {
                    is_over: true,
                    ..Gathered::default()
                }),
            };
            let events = run_with_memory(&gathering, &holiday, &choices, memory).unwrap();
            let warnings = events
                .iter()
                .filter(|event| matches!(event, Event::MemoryIsLow(_)));
            let names = tree(&results);
            let video = fs::read(results.join("a.mp4")).unwrap();
            fs::remove_dir_all(&results).unwrap();
            let is_shared = gathering.state.into_inner().unwrap().is_shared;
            (warnings.count(), is_shared, names, video)
        };

        let (warnings, _, names, video) = convert(PLENTY);
        assert_eq!((warnings, names.len()), (0, 10));
        let (warnings, is_shared, same_names, same_video) = convert(TOO_LITTLE);
        assert_eq!((warnings, is_shared), (1, false));
        assert_eq!(same_names, names);
        // SVT-AV1 2.3 never gives the same bytes twice.
        assert!(videos == "av1" || same_video == video);
    }
}

#[test]
fn a_mixed_folder_converts_from_start_to_finish_or_one_kind_at_a_time() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/IMG_1.png");
    let h264: Vec<_> = H264.split(' ').collect();
    folder.generate(CLIP, &h264, "Holiday/IMG_1.mov");
    folder.jpeg("2", "Holiday/June/photo.jpg");
    folder.generate(CLIP, &h264, "Holiday/June/party.MP4");
    fs::write(folder.path("Holiday/notes.txt"), "not a picture").unwrap();
    let holiday = folder.path("Holiday");
    let results = folder.path("Holiday (converted)");
    let everything = ["IMG_1.jxl", "IMG_1.mp4", "June/party.mp4", "June/photo.jxl"];

    let both = converto(&holiday);

    assert_eq!(both.status.code(), Some(0), "{both:?}");
    let notices = text(&both.stderr);
    assert!(notices.starts_with("Found 2 images ("), "{notices}");
    assert!(notices.contains(" and 2 videos ("), "{notices}");
    assert_eq!(notices.lines().count(), 1, "{notices}");
    let summary = text(&both.stdout);
    assert!(summary.contains("✓      4  converted\n"));
    assert_eq!(tree(&results), everything);

    fs::remove_dir_all(&results).unwrap();
    for only in ["--only images --images jxl", "--only videos --videos h265"] {
        let output = Command::new(env!("CARGO_BIN_EXE_converto"))
            .arg(&holiday)
            .args(only.split(' '))
            .args(["--originals", "keep", "--mode", "fast"])
            .output()
            .unwrap();
        let summary = text(&output.stdout);
        assert!(summary.contains("✓      2  converted\n"), "{summary}");
    }
    assert_eq!(tree(&results), everything);
}

#[cfg(target_os = "macos")]
#[test]
fn a_whole_disk_keeps_its_results_at_its_top_level_and_is_left_out_of_a_folder_around_it() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let stick = folder.path("Holiday/Stick");
    let _disk = crate::disk::Disk::mount("APFS", &folder.path("stick.dmg"), &stick);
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
        "\n\n  ✓      1  converted\n",
        "\n\n  ○      1  skipped\n            1 already converted\n",
    ] {
        let output = converto(&stick);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(text(&output.stdout).contains(summary), "{output:?}");
        assert_eq!(on_stick(), ["Stick (converted)/sunset.jxl", "sunset.png"]);
    }
}

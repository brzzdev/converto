use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::{set_mode, tree};
use crate::files::{DETAILED, Folder, cut_short, text};
use crate::one_image::tiff;
use crate::screen::{DOWN, ENTER, Screen};
use crate::videos::{CLIP, H264};

const KEEP: &str = "--images jxl --videos h265 --originals keep";
const TRASH: &str = "--images jxl --videos h265 --originals trash";
#[cfg(target_os = "macos")]
const DELETE: &str = "--images jxl --videos h265 --originals delete";

fn converto(target: &Path, flags: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_converto"));
    command.arg(target).args(flags.split_whitespace());
    // Where Linux would create a Trash.
    command.env("XDG_DATA_HOME", target.with_file_name("data"));
    // Where `ffmpeg` and `ffprobe` would write a report.
    let report = target.with_file_name("report.log");
    command.env("FFREPORT", format!("file={}", report.display()));
    command
}

fn dry_run(target: &Path, flags: &str) -> Output {
    converto(target, &format!("{flags} --dry-run"))
        .output()
        .unwrap()
}

/// Gives everything in a folder, itself included, with what tells whether any of it was changed or
/// replaced.
pub fn state(folder: &Path) -> Vec<(PathBuf, [i64; 6], Option<Vec<u8>>)> {
    let metadata = fs::symlink_metadata(folder).unwrap();
    let details = [
        metadata.ino().cast_signed(),
        metadata.mode().into(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ];
    let mut found = vec![(folder.to_owned(), details, fs::read(folder).ok())];
    if metadata.is_dir() {
        for entry in fs::read_dir(folder).unwrap() {
            found.extend(state(&entry.unwrap().path()));
        }
    }
    found.sort();
    found
}

#[test]
fn only_a_file_in_a_format_that_results_have_counts_as_one() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/IMG_1.png");
    let h264: Vec<_> = H264.split(' ').collect();
    let movie = folder.generate(CLIP, &h264, "movie.mov");
    let modified = fs::metadata(&photo).unwrap().modified().unwrap();
    let results = folder.path("Holiday (converted)");

    for (target, stem, results) in [
        (folder.path("Holiday"), "IMG_1", &results),
        (photo.clone(), "IMG_1 (converted)", &folder.path("Holiday")),
    ] {
        fs::create_dir_all(results).unwrap();
        for (contents, extension, result) in [
            (&b""[..], "jxl", "IMG_1.png"),
            (b"not a picture", "jxl", "IMG_1.png"),
            // Only the start of one.
            (b"\xff\x0a", "jxl", "IMG_1.png"),
            (b"<x:xmpmeta/>", "xmp", "IMG_1"),
            (&fs::read(&photo).unwrap(), "png", "IMG_1"),
            (&fs::read(&movie).unwrap(), "mov", "IMG_1"),
        ] {
            let other = results.join(format!("{stem}.{extension}"));
            fs::write(&other, contents).unwrap();
            let file = File::options().write(true).open(&other).unwrap();
            file.set_modified(modified).unwrap();

            let listed = dry_run(&target, KEEP);

            let result = stem.replace("IMG_1", result);
            let expected = format!("would convert   IMG_1.png → {result}.jxl\n");
            assert_eq!(text(&listed.stdout), expected, "{other:?}");
            fs::remove_file(other).unwrap();
        }
    }

    let clip = folder.generate(CLIP, &h264, "Clips/clip.mov");
    let modified = fs::metadata(&clip).unwrap().modified().unwrap();
    let whole = folder.generate(CLIP, &h264, "whole.mp4");
    let sound = "-f lavfi -i sine=duration=1 -map 1 -c:a aac";
    let sound: Vec<_> = sound.split(' ').collect();
    let whole = fs::read(whole).unwrap();
    for contents in [
        &whole[..whole.len() / 2],
        &fs::read(folder.generate(CLIP, &h264, "phone.3gp")).unwrap(),
        &fs::read(folder.generate(CLIP, &sound, "sound.mp4")).unwrap(),
    ] {
        let other = folder.path("Clips (converted)/clip.mp4");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, contents).unwrap();
        let file = File::options().write(true).open(&other).unwrap();
        file.set_modified(modified).unwrap();

        let listed = dry_run(&folder.path("Clips"), KEEP);

        let expected = "would convert   clip.mov → clip.mov.mp4\n";
        assert_eq!(text(&listed.stdout), expected);
    }

    // The date is the link's own.
    symlink("nowhere", results.join("IMG_1.jxl")).unwrap();
    let listed = dry_run(&folder.path("Holiday"), KEEP);
    assert!(
        text(&listed.stdout).ends_with("→ IMG_1.png.jxl\n"),
        "{listed:?}"
    );
}

#[test]
fn a_dry_run_lists_what_the_run_then_does_and_changes_nothing() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    folder.png(DETAILED, "Holiday/June/two\nlines.png");
    folder.jpeg("2", "Holiday/June/two.jpg");
    let damaged = folder.png(DETAILED, "Holiday/damaged.png");
    fs::write(&damaged, &fs::read(&damaged).unwrap()[..20]).unwrap();
    let locked = folder.png(DETAILED, "Holiday/locked.png");
    set_mode(&locked, 0);
    let h264: Vec<_> = H264.split(' ').collect();
    folder.generate(CLIP, &h264, "Holiday/film.mp4");
    fs::write(folder.path("Holiday/notes.txt"), "not a picture").unwrap();
    let holiday = folder.path("Holiday");
    let before = state(folder.0.path());

    let listed = [KEEP, TRASH].map(|flags| dry_run(&holiday, flags));

    assert_eq!(state(folder.0.path()), before);
    for output in &listed {
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            text(&output.stdout),
            "\
would convert   June/two\u{fffd}lines.png → June/two\u{fffd}lines.jxl
would convert   June/two.jpg → June/two.jxl
would convert   beach.png → beach.jxl
would skip      damaged.png, because it's damaged
would convert   film.mp4 → film.mp4
would fail      locked.png, because a file couldn't be read or written: \
             Permission denied (os error 13)
"
        );
        let rest = text(&output.stderr);
        let totals = "4 files would be converted, 1 file would be skipped, 1 file would fail\n";
        assert!(rest.contains(totals), "{rest}");
        assert!(rest.contains("Converting the images saves"), "{rest}");
        assert!(
            rest.contains("There's no estimate for the video."),
            "{rest}"
        );
        assert!(rest.contains("can't tell which results will be too large"));
    }

    let mut run = converto(&holiday, &format!("{KEEP} --mode fast"));
    assert_eq!(run.output().unwrap().status.code(), Some(3));
    assert_eq!(
        tree(&folder.path("Holiday (converted)")),
        [
            "June/two\nlines.jxl",
            "June/two.jxl",
            "beach.jxl",
            "film.mp4"
        ]
    );
}

#[test]
fn tiffs_and_bmps_that_become_lossless_without_being_asked_to_are_explained() {
    const WHY: &str = "because `--tiffs-and-bmps` wasn't given";

    let folder = Folder::new();
    folder.jpeg("2", "Holiday/beach.jpg");
    folder.jpeg("2", "Photos/beach.jpg");
    folder.bmp("Holiday/logo.bmp");
    folder.tiff(tiff::RGB, "raw", "Holiday/scan.tif");
    let scan = folder.tiff(tiff::RGB, "raw", "scan.tif");
    let holiday = folder.path("Holiday");
    let chosen = format!("{KEEP} --tiffs-and-bmps jxl-lossless");

    let unexplained = [
        dry_run(&folder.path("Photos"), KEEP),
        dry_run(&holiday, &chosen),
    ];
    for output in unexplained {
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(!text(&output.stderr).contains(WHY), "{output:?}");
    }
    let previewed = dry_run(&holiday, KEEP);
    let rest = text(&previewed.stderr);
    let would = "TIFFs and BMPs would become JPEG XL lossless, which keeps every pixel, ";
    assert!(rest.contains(&format!("{would}{WHY}.\n")), "{rest}");

    let run = |target: &Path, flags: &str| {
        let mut command = converto(target, &format!("{flags} --mode fast"));
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        text(&output.stdout).to_owned()
    };
    let summary = run(&holiday, KEEP);
    let became = "2 TIFFs and BMPs became JPEG XL lossless, which keeps every pixel, ";
    assert!(summary.contains(&format!("{became}{WHY}\n")), "{summary}");
    let summary = run(&scan, KEEP);
    let is = "It's JPEG XL lossless, which keeps every pixel, ";
    assert!(summary.contains(&format!("{is}{WHY}.")), "{summary}");
    fs::remove_dir_all(folder.path("Holiday (converted)")).unwrap();
    let summary = run(&holiday, &chosen);
    assert!(!summary.contains(WHY), "{summary}");
}

#[test]
fn a_dry_run_counts_one_file_as_one_and_names_no_tiffs_if_only_their_results_are_there() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let scan = folder.tiff(tiff::RGB, "raw", "scan.tif");
    let made = converto(&scan, &format!("{KEEP} --mode fast"));
    assert!({ made }.output().unwrap().status.success());
    let result = folder.path("scan (converted).jxl");
    fs::rename(result, folder.path("Holiday/scan.jxl")).unwrap();

    let flags = format!("{KEEP} --tiffs-and-bmps jxl");
    let previewed = dry_run(&folder.path("Holiday"), &flags);

    let rest = text(&previewed.stderr);
    let marked = "the lossless JPEG XL made from a TIFF or BMP";
    for line in [
        format!("  Converting the image apart from {marked} saves"),
        format!("  Converting {marked} saves"),
    ] {
        assert!(rest.contains(&line), "{line:?} isn't in:\n{rest}");
    }
}

#[test]
fn a_dry_run_stops_for_the_same_reasons_as_a_run() {
    let folder = Folder::new();
    for name in [
        "Above",
        "Locked",
        "Taken",
        "Used",
        "Used/Below",
        "Work",
        "Works",
    ] {
        folder.png(DETAILED, &format!("{name}/beach.png"));
    }
    let path = |name: &str| folder.path(name);
    set_mode(&path("Locked"), 0o555);
    fs::write(path("Taken (converted)"), "someone else's").unwrap();
    let claimed = File::open(path("Used")).unwrap();
    claimed.lock().unwrap();
    // As a run does for each folder above its own.
    let shared = File::open(path("Above")).unwrap();
    shared.lock_shared().unwrap();
    // One is held by another run, and the other isn't converto's.
    for name in ["Work", "Works"] {
        fs::create_dir(path(name).join(".converto")).unwrap();
    }
    let held = File::create(path("Work/.converto/lock")).unwrap();
    held.lock().unwrap();
    fs::write(path("Works/.converto/lock"), "someone else's").unwrap();

    let no_tools = "/nowhere";
    let tools = &std::env::var("PATH").unwrap();
    for (target, flags, tools, code) in [
        ("Missing", KEEP, tools.as_str(), 2),
        ("Taken/beach.png", KEEP, no_tools, 1),
        ("Taken", KEEP, tools, 1),
        ("Locked", TRASH, tools, 1),
        ("Above", KEEP, tools, 1),
        ("Used", KEEP, tools, 1),
        ("Used/Below", KEEP, tools, 1),
        ("Used/beach.png", KEEP, tools, 1),
        ("Work/beach.png", KEEP, tools, 1),
        ("Works/beach.png", KEEP, tools, 1),
        #[cfg(target_os = "macos")]
        ("Taken", DELETE, tools, 2),
    ] {
        let run_with = |last: &str| {
            let mut command = converto(&path(target), &format!("{flags} {last}"));
            command.env("PATH", tools).output().unwrap()
        };

        let before = state(folder.0.path());
        let dry_run = run_with("--dry-run");
        assert_eq!(state(folder.0.path()), before, "{target}");
        let run = run_with("--mode fast");

        assert_eq!(run.status.code(), Some(code), "{target}: {run:?}");
        assert_eq!(dry_run.status.code(), Some(code), "{target}: {dry_run:?}");
        assert_eq!(text(&dry_run.stderr), text(&run.stderr));
        assert!(dry_run.stdout.is_empty(), "{dry_run:?}");
    }
    set_mode(&path("Locked"), 0o755);
}

#[test]
fn a_dry_run_that_asks_leaves_out_the_mode_and_ends_with_the_command_for_a_real_run() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let holiday = folder.path("Holiday");
    let before = state(folder.0.path());
    let mut screen = Screen::start(converto(&holiday, "--dry-run"), 200);
    screen.wait_for("● JPEG XL");
    screen.press(ENTER);
    screen.wait_for("● Move to the Trash");
    screen.press(DOWN);
    screen.wait_for("● Keep the originals");
    screen.press(ENTER);

    assert!(screen.end().success(), "{}", screen.text());
    let text = screen.text();
    let command = format!(
        "converto {} --images jxl --originals keep\n",
        holiday.display()
    );
    assert!(text.contains(&command), "{text}");
    assert!(!text.contains("Mode"), "{text}");
    assert!(text.contains("\nwould convert   beach.png → beach.jxl\n"));
    assert!(!text.contains("Trying a few images"), "{text}");
    assert_eq!(state(folder.0.path()), before);
}

#[test]
fn a_dry_run_whose_reader_stops_early_ends_as_usual() {
    let folder = Folder::new();
    cut_short(&folder.png(DETAILED, "Holiday/beach.png"));
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);

    let mut command = converto(&folder.path("Holiday"), &format!("{KEEP} --dry-run"));
    let output = command.stdout(writer).output().unwrap();

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let rest = text(&output.stderr);
    assert!(rest.ends_with("Nothing was changed.\n"), "{rest}");
}

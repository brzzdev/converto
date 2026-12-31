use std::fs::{self, File, FileTimes};
use std::io;
use std::ops::ControlFlow;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use converto::exec::{Ending, Exec, Installed, Interruption};
use converto::report::{Look, summarise};
use converto::run::{Event, NameKept};

use super::dry_run::state;
use super::{
    CHOICES, PLENTY, converto_with, path_with_tools_after, run_with_memory, set_mode, tiff_with,
    tree,
};
#[cfg(target_os = "macos")]
use crate::disk::Disk;
use crate::files::{DETAILED, Folder, cut_short, text};
use crate::screen::{DOWN, ENTER, Screen};
use crate::videos::{CLIP, H264};

const DNG: &[(u16, u16)] = &[(0x0106, 2), (0xC612, 0x0104)];
const RENAME: &[&str] = &["--misnamed", "rename"];

#[test]
fn a_file_with_the_wrong_extension_is_renamed_only_if_asked_and_nothing_else_about_it_changes() {
    #[cfg(target_os = "macos")]
    const TAGS: &str = "com.apple.metadata:_kMDItemUserTags";
    #[cfg(target_os = "linux")]
    const TAGS: &str = "user.tags";

    let folder = Folder::new();
    let photo = folder.path("photo.jpeg");
    let contents = tiff_with(DNG);
    fs::write(&photo, &contents).unwrap();
    xattr::set(&photo, TAGS, b"holiday").unwrap();
    set_mode(&photo, 0o640);
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let times = FileTimes::new().set_modified(modified);
    File::open(&photo).unwrap().set_times(times).unwrap();
    let created = fs::metadata(&photo).unwrap().created().ok();

    for flags in [&[][..], &["--misnamed", "leave"]] {
        assert!(converto_with(folder.0.path(), flags).status.success());
        assert_eq!(tree(folder.0.path()), ["photo.jpeg"]);
    }
    let output = converto_with(folder.0.path(), RENAME);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(tree(folder.0.path()), ["photo.dng"]);
    let renamed = folder.path("photo.dng");
    let metadata = fs::metadata(&renamed).unwrap();
    assert_eq!(fs::read(&renamed).unwrap(), contents);
    assert_eq!(metadata.modified().unwrap(), modified);
    assert_eq!(metadata.created().ok(), created);
    assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
    assert_eq!(xattr::get(&renamed, TAGS).unwrap().unwrap(), b"holiday");
    let summary = text(&output.stdout);
    assert!(
        summary.contains("1 file was renamed from .jpeg to .dng."),
        "{summary}"
    );
}

/// Adds three files that can be renamed, others that can't, and what goes with them.
fn add_misnamed(folder: &Folder) {
    let dng = tiff_with(DNG);
    for name in [
        "Straße.jpeg",
        "capture-one.jpeg",
        "edited-twice.jpeg",
        "edited.jpeg",
        "icloud.jpeg",
        "leftover.jpeg",
        "lightroom.jpeg",
        "linked.jpeg",
        "live.jpeg",
        "nikon.jpeg",
        "numbered(1).jpeg",
        "plain-edited.jpeg",
        "plain.jpeg",
        "raw(1).jpeg",
        "schnee-auf-der-straße-hinter-dem-bauernhof(1).jpeg",
        "snow-on-the-hills-behind-the-old-farmhouse.jpeg",
        "sunset-over-the-harbour-on-our-last-evening.jpeg",
        "taken.jpeg",
        "takeout(1).jpeg",
        "touched-up-edited.jpeg",
        "winter-bearbeitet(1).jpeg",
    ] {
        fs::write(folder.path(name), &dng).unwrap();
    }
    fs::write(folder.path("camera.jpeg"), tiff_with(&[(0x010F, 0)])).unwrap();
    for folder_of_edits in ["CaptureOne/Settings166", "NKSC_PARAM"] {
        fs::create_dir_all(folder.path(folder_of_edits)).unwrap();
    }
    for name in [
        "CaptureOne/Settings166/capture-one.jpeg.cos",
        "LIGHTROOM.XMP",
        "NKSC_PARAM/nikon.jpeg.nksc",
        "STRAẞE.xmp",
        "edited-twice_01.jpeg.xmp",
        "edited.jpeg.xmp",
        "icloud_HEVC.MOV",
        "leftover.dng.xmp",
        "live.mov",
        "numbered(1).jpeg.xmp",
        "plain.jpeg(2).json",
        "raw.dng.supplemental-metadata(1).json",
        "schnee-auf-der-straße-hinter-dem-bauernhof.jpe(1).json",
        "snow-on-the-hills-behind-the-old-farmhouse.jpe.json",
        "sunset-over-the-harbour-on-our-last-evening.dn.json",
        "taken.dng",
        "takeout.jpeg.supplemental-metadata(1).json",
        "touched-up.jpeg.json",
        "winter.jpeg.supplemental-metadata(1).json",
    ] {
        fs::write(folder.path(name), "something else").unwrap();
    }
    symlink("on another disk", folder.path("linked.xmp")).unwrap();
    // Skipped for its colours, once a video track has been found.
    let video = "-c:v libx264 -pix_fmt yuv444p -f";
    for (format, name) in [("asf", "windows.mp4"), ("matroska", "video.mp4")] {
        let args: Vec<_> = video.split(' ').chain([format]).collect();
        folder.generate(CLIP, &args, name);
    }
    let whole = fs::read(folder.path("video.mp4")).unwrap();
    let video_cut_short = folder.path("cut-short.mp4");
    fs::write(&video_cut_short, whole).unwrap();
    cut_short(&video_cut_short);
    let sound = ["-c:a", "pcm_s16le", "-f", "matroska"];
    folder.generate("sine=duration=1", &sound, "sound.mp4");
}

#[test]
fn a_name_that_may_matter_or_have_no_sure_replacement_is_left_alone_with_the_reason() {
    const COMPANION: &str = "another file has the same name, and may belong with it";
    const DAMAGED: &str = "it's damaged: part of it is missing or can't be read";
    const NOT_SURE: &str = "converto isn't sure what its extension should be";
    const SOUND: &str =
        "converto didn't confirm that it has a picture, and sound alone has a different extension";
    const TAKEN: &str = "another file has the right name, or may need it";

    let folder = Folder::new();
    add_misnamed(&folder);
    let before = state(folder.0.path());
    let names = tree(folder.0.path());
    let kept = [
        ("Straße.jpeg", COMPANION),
        ("camera.jpeg", NOT_SURE),
        ("capture-one.jpeg", COMPANION),
        ("cut-short.mp4", DAMAGED),
        ("edited-twice.jpeg", COMPANION),
        ("edited.jpeg", COMPANION),
        ("icloud.jpeg", COMPANION),
        ("leftover.jpeg", COMPANION),
        ("lightroom.jpeg", COMPANION),
        ("linked.jpeg", COMPANION),
        ("live.jpeg", COMPANION),
        ("nikon.jpeg", COMPANION),
        ("numbered(1).jpeg", COMPANION),
        ("raw(1).jpeg", COMPANION),
        (
            "schnee-auf-der-straße-hinter-dem-bauernhof(1).jpeg",
            COMPANION,
        ),
        ("snow-on-the-hills-behind-the-old-farmhouse.jpeg", COMPANION),
        ("sound.mp4", SOUND),
        (
            "sunset-over-the-harbour-on-our-last-evening.jpeg",
            COMPANION,
        ),
        ("taken.jpeg", TAKEN),
        ("takeout(1).jpeg", COMPANION),
        ("touched-up-edited.jpeg", COMPANION),
        ("windows.mp4", NOT_SURE),
        ("winter-bearbeitet(1).jpeg", COMPANION),
    ];

    let output = converto_with(folder.0.path(), &["--misnamed", "rename", "--dry-run"]);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(state(folder.0.path()), before);
    let listed = text(&output.stdout);
    let line_of = |name| {
        let mut lines = listed.lines();
        let line = lines.find(|line| line.contains(&format!("  {name} (really ")));
        line.unwrap_or_else(|| panic!("{name} isn't in:\n{listed}"))
    };
    for (name, reason) in kept {
        let end = format!(". It would keep its name, because {reason}");
        assert!(line_of(name).ends_with(&end), "{listed}");
    }
    for (name, renamed) in [
        ("plain-edited.jpeg", "plain-edited.dng"),
        ("plain.jpeg", "plain.dng"),
        ("video.mp4", "video.mkv"),
    ] {
        let end = format!(". It would be renamed to “{renamed}”");
        assert!(line_of(name).ends_with(&end), "{listed}");
    }
    let conclusion = text(&output.stderr);
    assert!(
        conclusion.contains("\n  3 files would be renamed.\n"),
        "{conclusion}"
    );

    let output = converto_with(folder.0.path(), RENAME);

    assert!(output.status.success(), "{output:?}");
    let mut renamed: Vec<_> = names
        .into_iter()
        .map(|name| match name.as_str() {
            "plain-edited.jpeg" => "plain-edited.dng".to_owned(),
            "plain.jpeg" => "plain.dng".to_owned(),
            "video.mp4" => "video.mkv".to_owned(),
            _ => name,
        })
        .collect();
    renamed.sort();
    assert_eq!(tree(folder.0.path()), renamed);
    let summary = text(&output.stdout);
    let lines = kept.map(|(name, reason)| format!("  {name}: {reason}\n"));
    let list = "Not renamed, though the extension is wrong\n".to_owned() + &lines.concat();
    assert!(summary.contains(&list), "{summary}");
    let count = "3 files were renamed: 2 from .jpeg to .dng, 1 from .mp4 to .mkv.";
    assert!(summary.contains(count), "{summary}");
}

/// Only macOS moves these Finder tags with their file, and would show them on any other with its name.
#[cfg(target_os = "linux")]
#[test]
fn a_file_is_not_given_the_finder_tags_of_another() {
    let folder = Folder::new();
    fs::write(folder.path("photo.jpeg"), tiff_with(DNG)).unwrap();
    fs::write(folder.path("._photo.dng"), "another file's tags").unwrap();

    let output = converto_with(folder.0.path(), RENAME);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(tree(folder.0.path()), ["._photo.dng", "photo.jpeg"]);
    let kept = "photo.jpeg: another file has the same name, and may belong with it\n";
    assert!(text(&output.stdout).contains(kept), "{output:?}");
}

/// Nothing shows that an AVI is cut short until all of it is read.
#[test]
fn a_video_that_fails_because_it_is_damaged_keeps_its_name() {
    let folder = Folder::new();
    let args: Vec<_> = H264.split(' ').chain(["-f", "avi"]).collect();
    cut_short(&folder.generate(CLIP, &args, "video.mp4"));

    let output = converto_with(folder.0.path(), RENAME);

    assert_eq!(tree(folder.0.path()), ["video.mp4"], "{output:?}");
    let kept = "video.mp4: it's damaged: part of it is missing or can't be read\n";
    assert!(text(&output.stdout).contains(kept), "{output:?}");
}

#[test]
fn a_file_that_takes_the_right_name_during_the_run_is_not_replaced() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let photo = folder.path("Holiday/photo.jpeg");
    fs::write(&photo, tiff_with(DNG)).unwrap();
    let taken = folder.path("Holiday/photo.dng");
    let arrive = format!("echo another > '{}'", taken.display());

    let output = Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(folder.path("Holiday"))
        .args(CHOICES.split(' ').chain(RENAME.iter().copied()))
        .env("PATH", path_with_tools_after(&arrive, &["cjxl"], &folder))
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(&photo).unwrap(), tiff_with(DNG));
    assert_eq!(fs::read(&taken).unwrap(), b"another\n");
    let summary = text(&output.stdout);
    let kept = "photo.jpeg: another file has the right name, or may need it\n";
    assert!(summary.contains(kept), "{summary}");
}

/// exFAT can't refuse to replace a file that takes the name just before.
#[cfg(target_os = "macos")]
#[test]
fn no_file_is_renamed_on_a_disk_that_could_replace_another() {
    let folder = Folder::new();
    let stick = folder.path("Stick");
    let _disk = Disk::mount("ExFAT", &folder.path("stick.dmg"), &stick);
    let photo = stick.join("photo.jpeg");
    fs::write(&photo, tiff_with(DNG)).unwrap();

    let output = converto_with(&stick, RENAME);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(&photo).unwrap(), tiff_with(DNG));
    assert!(!stick.join("photo.dng").exists());
    let kept = "photo.jpeg: its disk can't rename it without the risk of replacing another file\n";
    assert!(text(&output.stdout).contains(kept), "{output:?}");
}

/// Is interrupted as soon as a file exists.
struct InterruptedBy(PathBuf);

impl Exec for InterruptedBy {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        Installed::default().run(command, on_output)
    }

    fn interruption(&self) -> Option<Interruption> {
        self.0.exists().then_some(Interruption::CtrlC)
    }
}

#[test]
fn a_run_stopped_while_it_renames_leaves_each_file_with_its_old_name_or_its_new_one() {
    let folder = Folder::new();
    for name in ["1.jpeg", "2.jpeg"] {
        fs::write(folder.path(name), tiff_with(DNG)).unwrap();
    }
    fs::write(folder.path("camera.jpeg"), tiff_with(&[(0x010F, 0)])).unwrap();
    let exec = InterruptedBy(folder.path("1.dng"));
    let choices = format!("{CHOICES} {}", RENAME.join(" "));

    let events = run_with_memory(&exec, folder.0.path(), &choices, PLENTY).unwrap();

    assert_eq!(tree(folder.0.path()), ["1.dng", "2.jpeg", "camera.jpeg"]);
    let is_reported = events.iter().any(|event| {
        matches!(event, Event::Renamed { path, renamed: Err(NameKept::NotReached) }
            if path.ends_with("2.jpeg"))
    });
    assert!(is_reported, "{events:?}");
    let (sender, received) = mpsc::channel();
    for event in events {
        sender.send(event).unwrap();
    }
    drop(sender);
    let mut summary = Vec::new();
    summarise(&received, &mut summary, &mut io::sink(), None, || {
        Look::Plain
    })
    .unwrap();
    let summary = text(&summary);
    for expected in [
        "  2.jpeg: the run stopped first\n",
        "  camera.jpeg: converto isn't sure what its extension should be\n",
        "Stopped early\n",
        "Run converto on this folder again to do the rest.\n",
    ] {
        assert!(summary.contains(expected), "{summary}");
    }
}

#[test]
fn the_question_about_wrong_extensions_leaves_them_unless_another_answer_is_chosen() {
    let folder = Folder::new();
    fs::write(folder.path("photo.jpeg"), tiff_with(DNG)).unwrap();
    let ask = |keys: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_converto"));
        command.arg(folder.0.path());
        let mut screen = Screen::start(command, 200);
        screen.wait_for("1 file with the wrong extension can be renamed. Rename it?");
        screen.wait_for("● Leave it");
        screen.wait_for("Photo catalogues, edits, and links that use the old name may stop");
        for key in keys {
            screen.press(key);
        }
        assert!(screen.end().success(), "{}", screen.text());
        screen.text()
    };

    let left = ask(&[ENTER]);
    assert_eq!(tree(folder.0.path()), ["photo.jpeg"], "{left}");
    assert!(left.contains(" --misnamed leave"), "{left}");

    let renamed = ask(&[DOWN, ENTER]);
    assert_eq!(tree(folder.0.path()), ["photo.dng"], "{renamed}");
    assert!(renamed.contains(" --misnamed rename"), "{renamed}");
}

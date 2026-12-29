use std::env;
use std::fs::{self, Permissions};
use std::io::{self, ErrorKind};
use std::ops::ControlFlow;
#[cfg(target_os = "linux")]
use std::os::unix::fs::symlink;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Stdio;
use std::process::{self, Command, Output};
use std::sync::{Mutex, mpsc};

use clap::Parser;
use converto::cli::Cli;
use converto::convert::{Failure, Outcome};
use converto::exec::{Ending, Exec, Installed, Interruption};
use converto::replace::{Displaced, Opened, ReplaceError, Trash, WorkFolderError};
use converto::report::summarise;
use converto::run::{Event, RunError, run};

#[cfg(target_os = "macos")]
use disk::Disk;
use files::{DETAILED, FLAT, Folder, cut_short, text, tool};
use live_photos::{IDENTIFIER, live_photo_video};
use videos::{CLIP, H264};

#[cfg(target_os = "macos")]
#[path = "support/disk.rs"]
mod disk;
#[path = "support/files.rs"]
mod files;
#[path = "support/live_photos.rs"]
mod live_photos;
#[path = "support/videos.rs"]
mod videos;

const KEEP: &str = "--only images --images jxl --originals keep --mode fast";
const TRASH: &str = "--images jxl --videos h265 --originals trash --mode fast";

fn converto(target: &Path, choices: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_converto"));
    command.arg(target).args(choices.split(' '));
    command
}

fn output(mut command: Command) -> Output {
    command.output().unwrap()
}

/// Lists the files in a folder and its subfolders with their contents.
fn contents(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(contents(&path));
        } else {
            let bytes = fs::read(&path).unwrap();
            found.push((path, bytes));
        }
    }
    found.sort();
    found
}

fn names(folder: &Path) -> Vec<String> {
    contents(folder)
        .into_iter()
        .map(|(path, _)| {
            let name = path.strip_prefix(folder).unwrap();
            name.to_str().unwrap().to_owned()
        })
        .collect()
}

fn decodes(result: &Path) -> bool {
    let args = ["--disable_output", result.to_str().unwrap()];
    let ended = Command::new("djxl").args(args).output().unwrap();
    ended.status.success()
}

/// Moves originals to a folder of its own, and then does something else.
struct StandIn<F> {
    folder: PathBuf,
    then: F,
}

impl<F: Fn(&Path) + Sync> StandIn<F> {
    fn new(folder: PathBuf, then: F) -> Self {
        fs::create_dir_all(&folder).unwrap();
        Self { folder, then }
    }
}

impl<F: Fn(&Path) + Sync> Trash for StandIn<F> {
    fn is_available(&self, _: &Path) -> bool {
        true
    }

    fn put(&self, original: &Opened) -> io::Result<PathBuf> {
        original.check_movable()?;
        let file = original.path();
        let trashed = self.folder.join(file.file_name().unwrap());
        fs::rename(file, &trashed)?;
        (self.then)(file);
        Ok(trashed)
    }
}

struct Refuses;

impl Trash for Refuses {
    fn is_available(&self, _: &Path) -> bool {
        true
    }

    fn put(&self, _: &Opened) -> io::Result<PathBuf> {
        Err(ErrorKind::PermissionDenied.into())
    }
}

struct Absent;

impl Trash for Absent {
    fn is_available(&self, _: &Path) -> bool {
        false
    }

    fn put(&self, _: &Opened) -> io::Result<PathBuf> {
        Err(ErrorKind::Unsupported.into())
    }
}

fn run_with(exec: &impl Exec, trash: &impl Trash, target: &Path) -> Result<Vec<Event>, RunError> {
    let args = ["converto", target.to_str().unwrap()];
    let cli = Cli::try_parse_from(args.into_iter().chain(TRASH.split(' '))).unwrap();
    let (events, received) = mpsc::channel();
    run(
        exec,
        trash,
        &cli.target,
        None,
        cli.choices().unwrap(),
        &events,
    )?;
    drop(events);
    Ok(received.into_iter().collect())
}

fn summary(events: Vec<Event>) -> String {
    let (sender, received) = mpsc::channel();
    for event in events {
        sender.send(event).unwrap();
    }
    drop(sender);
    let mut summary = Vec::new();
    summarise(received, &mut summary).unwrap();
    text(&summary).to_owned()
}

#[test]
fn each_original_goes_to_the_trash_and_its_result_takes_its_place() {
    let folder = Folder::new();
    let originals = ["Holiday/beach.png", "Holiday/June/sunset.png"]
        .map(|name| fs::read(folder.png(DETAILED, name)).unwrap());
    // A result that needs its original's own name.
    let mislabelled = folder.jpeg("2", "Holiday/photo.jxl");
    let mislabelled = fs::read(mislabelled).unwrap();
    // One that can't pass every check, and one that would save too little.
    cut_short(&folder.jpeg("2", "Holiday/broken.jpg"));
    folder.generate(FLAT, &["-frames:v", "1", "-q:v", "31"], "Holiday/tiny.jpg");
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let holiday = folder.path("Holiday");
    // Only a run that keeps the originals needs this name.
    let unrelated = folder.path("Holiday (converted)");
    fs::write(&unrelated, "someone else's").unwrap();

    let events = run_with(&Installed::default(), &trash, &holiday).unwrap();

    assert_eq!(
        names(&holiday),
        [
            "June/sunset.jxl",
            "beach.jxl",
            "broken.jpg",
            "photo.jxl",
            "tiny.jpg"
        ]
    );
    for result in ["June/sunset.jxl", "beach.jxl", "photo.jxl"] {
        assert!(decodes(&holiday.join(result)), "{result}");
    }
    let trashed: Vec<_> = contents(&trash.folder)
        .into_iter()
        .map(|(_, bytes)| bytes)
        .collect();
    assert_eq!(
        trashed,
        [originals[0].clone(), mislabelled, originals[1].clone()]
    );
    let size: usize = trashed.iter().map(Vec::len).sum();
    let summary = summary(events);
    let freed = format!("Empty the Trash to free {} kB.", size / 1000);
    assert!(summary.contains(&freed), "{summary}");
    assert_eq!(fs::read(unrelated).unwrap(), b"someone else's");
}

const CRASH_ON: &str = "CONVERTO_TEST_CRASH_ON";

#[test]
fn a_crash_between_the_two_steps_leaves_a_result_that_nothing_clears() {
    if let Some(target) = env::var_os(CRASH_ON) {
        let target = PathBuf::from(target);
        let trash = target.with_file_name("Trash");
        // Leaves without cleaning up, as a crash does.
        let trash = StandIn::new(trash, |_| process::exit(0));
        run_with(&Installed::default(), &trash, &target).unwrap();
        unreachable!("the Trash ends the process");
    }
    let folder = Folder::new();
    let holiday = folder.path("Holiday");
    let original = fs::read(folder.png(DETAILED, "Holiday/beach.png")).unwrap();

    let crashed = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "a_crash_between_the_two_steps_leaves_a_result_that_nothing_clears",
        ])
        .env(CRASH_ON, &holiday)
        .output()
        .unwrap();

    assert!(crashed.status.success(), "{crashed:?}");
    assert_eq!(fs::read(folder.path("Trash/beach.png")).unwrap(), original);
    let left = contents(&holiday);
    let results: Vec<_> = left.iter().filter(|(path, _)| decodes(path)).collect();
    assert_eq!(results.len(), 1, "{:?}", names(&holiday));
    assert!(results[0].0.starts_with(holiday.join(".converto")));

    folder.png(DETAILED, "Holiday/sunset.png");
    let left = contents(&holiday);
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let trashing = run_with(&Installed::default(), &trash, &holiday).unwrap_err();
    assert!(
        matches!(
            &trashing,
            RunError::WorkFolder(WorkFolderError::LeftOver(_))
        ),
        "{trashing}"
    );
    for target in [holiday.clone(), holiday.join("sunset.png")] {
        let keeping = output(converto(&target, KEEP));
        assert_eq!(keeping.status.code(), Some(1), "{keeping:?}");
        let work_folder = holiday.join(".converto");
        assert!(text(&keeping.stderr).contains(work_folder.to_str().unwrap()));
    }
    assert_eq!(contents(&holiday), left);
}

#[test]
fn an_original_that_cannot_be_trashed_stays_put_and_fails() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let before = contents(&folder.path("Holiday"));

    let events = run_with(&Installed::default(), &Refuses, &photo).unwrap();

    assert!(
        matches!(
            events[..],
            [Event::Ended {
                outcome: Outcome::Failed(Failure::NotReplaced(ReplaceError::NotTrashed(_))),
                ..
            }]
        ),
        "{events:?}"
    );
    assert_eq!(contents(&folder.path("Holiday")), before);
    assert!(!folder.path("Holiday/.converto").exists());
}

/// Does something else once, as soon as a tool has written to the work folder.
struct MeanwhileOnce<F>(Mutex<Option<F>>);

impl<F: FnOnce() + Send> MeanwhileOnce<F> {
    fn new(meanwhile: F) -> Self {
        Self(Mutex::new(Some(meanwhile)))
    }
}

impl<F: FnOnce() + Send> Exec for MeanwhileOnce<F> {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let is_converting = command
            .get_args()
            .any(|arg| arg.to_string_lossy().contains("/.converto/"));
        let ending = Installed::default().run(command, on_output)?;
        if is_converting && let Some(meanwhile) = self.0.lock().unwrap().take() {
            meanwhile();
        }
        Ok(ending)
    }
}

#[test]
fn a_photo_or_video_goes_to_the_trash_unless_it_is_replaced_or_linked_to_as_it_is_converted() {
    let folder = Folder::new();
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let h264: Vec<_> = H264.split(' ').collect();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let video = folder.generate(CLIP, &h264, "Holiday/video.mov");

    for original in [&photo, &video] {
        let other = original.with_file_name("other");
        let link = MeanwhileOnce::new(|| fs::hard_link(original, &other).unwrap());

        let linked = summary(run_with(&link, &trash, original).unwrap());

        assert!(linked.contains("it gained a hard link"), "{linked}");
        assert_eq!(names(&folder.path("Trash")), [""; 0]);
        fs::remove_file(&other).unwrap();
        let replace = MeanwhileOnce::new(|| {
            fs::rename(original, &other).unwrap();
            fs::copy(&other, original).unwrap();
            let saved = fs::File::options().write(true).open(original).unwrap();
            let modified = fs::metadata(&other).unwrap().modified().unwrap();
            saved.set_modified(modified).unwrap();
        });

        let replaced = summary(run_with(&replace, &trash, original).unwrap());

        assert!(
            replaced.contains("it changed while it was being converted"),
            "{replaced}"
        );
        assert_eq!(names(&folder.path("Trash")), [""; 0]);
        fs::rename(&other, original).unwrap();
    }

    run_with(&Installed::default(), &trash, &folder.path("Holiday")).unwrap();

    assert_eq!(names(&folder.path("Trash")), ["photo.png", "video.mov"]);
    assert_eq!(names(&folder.path("Holiday")), ["photo.jxl", "video.mp4"]);
}

#[test]
fn an_original_stays_if_the_other_half_of_its_live_photo_arrives_as_it_is_converted() {
    let folder = Folder::new();
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let photo = folder.png(DETAILED, "Holiday/IMG_1.png");
    let video = live_photo_video(&folder, "Holiday/IMG_2.mov", Some(IDENTIFIER));
    let half = live_photo_video(&folder, "half.mov", Some(IDENTIFIER));
    let ordinary = live_photo_video(&folder, "ordinary.mov", None);

    // The first look finds an ordinary video here, and then the half takes its place.
    fs::copy(&ordinary, photo.with_extension("mov")).unwrap();

    for (original, other, extension) in [(&photo, &half, "mov"), (&video, &photo, "png")] {
        let arrived = original.with_extension(extension);
        let arrive = MeanwhileOnce::new(|| {
            fs::copy(other, &arrived).unwrap();
        });

        let left_alone = summary(run_with(&arrive, &trash, original).unwrap());

        assert!(left_alone.contains("half of a Live Photo"), "{left_alone}");
        assert!(original.exists());
        fs::remove_file(arrived).unwrap();
    }
    assert_eq!(names(&folder.path("Trash")), [""; 0]);

    let arrive = MeanwhileOnce::new(|| {
        fs::copy(&ordinary, photo.with_extension("mov")).unwrap();
    });
    run_with(&arrive, &trash, &photo).unwrap();
    assert_eq!(names(&folder.path("Trash")), ["IMG_1.png"]);
}

#[test]
fn an_original_is_put_back_if_its_result_will_not_go_in() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let original = fs::read(&photo).unwrap();
    let taken = photo.with_extension("jxl");
    let trash = StandIn::new(folder.path("Trash"), |_| {
        fs::write(&taken, "someone else's").unwrap();
    });

    let events = run_with(&Installed::default(), &trash, &photo).unwrap();

    assert!(
        matches!(
            events[..],
            [Event::Ended {
                outcome: Outcome::Failed(Failure::NotReplaced(ReplaceError::ResultNotMoved(_))),
                ..
            }]
        ),
        "{events:?}"
    );
    assert_eq!(fs::read(&photo).unwrap(), original);
    assert_eq!(fs::read(&taken).unwrap(), b"someone else's");
    assert_eq!(names(&folder.path("Holiday")), ["photo.jxl", "photo.png"]);
    assert_eq!(names(&trash.folder), [""; 0]);
}

/// Gives where the original and the result of a failed file are now.
fn displaced(events: &[Event]) -> (PathBuf, PathBuf) {
    events
        .iter()
        .find_map(|event| match event {
            Event::Ended {
                outcome:
                    Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(
                        Displaced::InTrash {
                            original, result, ..
                        },
                    ))),
                ..
            } => Some((original.clone(), result.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{events:?}"))
}

#[test]
fn if_neither_copy_will_go_back_both_stay_and_the_summary_says_where() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let original = fs::read(&photo).unwrap();
    folder.png(DETAILED, "Holiday/beach.png");
    let trash = StandIn::new(folder.path("Trash"), |original: &Path| {
        if original.ends_with("beach.png") {
            return;
        }
        fs::write(original, "someone else's").unwrap();
        fs::write(original.with_extension("jxl"), "someone else's").unwrap();
    });

    for target in [folder.path("Holiday"), photo.clone()] {
        let events = run_with(&Installed::default(), &trash, &target).unwrap();

        let (trashed, result) = displaced(&events);
        assert_eq!(fs::read(&trashed).unwrap(), original);
        assert!(decodes(&result));
        let summary = summary(events);
        for place in [&trashed, &result] {
            assert!(summary.contains(place.to_str().unwrap()), "{summary}");
        }
        assert!(!summary.contains("left as it was"), "{summary}");
        assert!(!summary.contains("left as they were:"), "{summary}");
        assert!(!summary.contains("Empty the Trash"), "{summary}");
        let warns = summary.contains("take out any originals of the files that failed");
        assert_eq!(warns, summary.contains("1 converted"), "{summary}");

        fs::remove_dir_all(folder.path("Holiday")).unwrap();
        folder.png(DETAILED, "Holiday/photo.png");
    }
}

/// Writes a file with the size and date of another, but not its contents.
fn write_lookalike(path: &Path, of: &Path) {
    let metadata = fs::metadata(of).unwrap();
    let size = usize::try_from(metadata.len()).unwrap();
    fs::write(path, vec![0; size]).unwrap();
    let written = fs::File::options().write(true).open(path).unwrap();
    written.set_modified(metadata.modified().unwrap()).unwrap();
}

/// Moves an original away, puts another file in its place, and then reports a failure.
struct Loses(PathBuf);

impl Trash for Loses {
    fn is_available(&self, _: &Path) -> bool {
        true
    }

    fn put(&self, original: &Opened) -> io::Result<PathBuf> {
        fs::rename(original.path(), &self.0)?;
        write_lookalike(original.path(), &self.0);
        Err(ErrorKind::TimedOut.into())
    }
}

#[test]
fn another_file_with_the_originals_name_is_never_taken_for_it() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let trashed = folder.path("Trash/photo.png");
    let emptied = StandIn::new(folder.path("Trash"), |_| {
        let emptied = folder.path("emptied");
        fs::rename(&trashed, &emptied).unwrap();
        write_lookalike(&trashed, &emptied);
        fs::remove_file(emptied).unwrap();
    });

    let after_emptying = run_with(&Installed::default(), &emptied, &photo).unwrap();

    assert!(trashed.exists());
    assert!(!photo.exists());
    let result = only_result(&folder.path("Holiday/.converto"));
    assert!(summary(after_emptying).contains(result.to_str().unwrap()));

    // As a Mac may do with its main disk's Trash.
    let photo = folder.png(DETAILED, "May/photo.png");
    let locked_away = folder.path("Locked away");
    let trashed = locked_away.join("photo.png");
    let destroys = StandIn::new(locked_away.clone(), |_| {
        fs::remove_file(&trashed).unwrap();
        fs::set_permissions(&locked_away, Permissions::from_mode(0o000)).unwrap();
    });

    let after_destroying = run_with(&Installed::default(), &destroys, &photo).unwrap();

    fs::set_permissions(&locked_away, Permissions::from_mode(0o755)).unwrap();
    let result = only_result(&folder.path("May/.converto"));
    assert!(summary(after_destroying).contains(result.to_str().unwrap()));

    // As if an editor kept a backup and saved a new version just before the move.
    let photo = folder.png(DETAILED, "July/photo.png");
    let takes_the_edit = StandIn::new(locked_away.clone(), |original| {
        fs::rename(&trashed, original.with_file_name("backup.png")).unwrap();
        fs::write(&trashed, "an edit").unwrap();
        fs::set_permissions(&locked_away, Permissions::from_mode(0o000)).unwrap();
    });

    let after_saving = run_with(&Installed::default(), &takes_the_edit, &photo).unwrap();

    fs::set_permissions(&locked_away, Permissions::from_mode(0o755)).unwrap();
    let result = only_result(&folder.path("July/.converto"));
    let summary_after_saving = summary(after_saving);
    for place in [&trashed, &result] {
        let place = place.to_str().unwrap();
        assert!(
            summary_after_saving.contains(place),
            "{summary_after_saving}"
        );
    }

    let photo = folder.png(DETAILED, "June/photo.png");

    let after_losing =
        run_with(&Installed::default(), &Loses(folder.path("lost")), &photo).unwrap();

    let result = only_result(&folder.path("June/.converto"));
    assert!(summary(after_losing).contains(result.to_str().unwrap()));
}

fn only_result(work_folder: &Path) -> PathBuf {
    let mut left = contents(work_folder);
    let (result, _) = left.pop().unwrap();
    assert_eq!(left, []);
    assert!(decodes(&result));
    result
}

#[test]
fn an_edit_made_as_the_original_moves_is_put_back_in_its_place() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let trashed = folder.path("Trash/photo.png");
    let trash = StandIn::new(folder.path("Trash"), |_| {
        fs::write(&trashed, "an edit").unwrap();
    });

    let events = run_with(&Installed::default(), &trash, &photo).unwrap();

    assert_eq!(fs::read(&photo).unwrap(), b"an edit");
    assert_eq!(names(&folder.path("Holiday")), ["photo.png"]);
    let put_back = summary(events);
    assert!(put_back.contains("the original changed"), "{put_back}");

    // As a Mac may do with its main disk's Trash.
    let photo = folder.png(DETAILED, "June/photo.png");
    let locked_away = folder.path("Locked away");
    let trash = StandIn::new(locked_away.clone(), |_| {
        fs::write(locked_away.join("photo.png"), "an edit").unwrap();
        fs::set_permissions(&locked_away, Permissions::from_mode(0o000)).unwrap();
    });

    let events = run_with(&Installed::default(), &trash, &photo).unwrap();

    fs::set_permissions(&locked_away, Permissions::from_mode(0o755)).unwrap();
    assert_eq!(fs::read(locked_away.join("photo.png")).unwrap(), b"an edit");
    let left_there = summary(events);
    assert!(left_there.contains("the original changed"), "{left_there}");
}

#[test]
fn both_copies_are_where_the_summary_says_if_their_folder_becomes_unreadable_partway() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let original = fs::read(&photo).unwrap();
    let holiday = folder.path("Holiday");
    let trash = StandIn::new(folder.path("Trash"), |_| {
        fs::set_permissions(&holiday, Permissions::from_mode(0o000)).unwrap();
    });

    let events = run_with(&Installed::default(), &trash, &photo).unwrap();

    fs::set_permissions(&holiday, Permissions::from_mode(0o755)).unwrap();
    let (trashed, result) = displaced(&events);
    assert_eq!(fs::read(trashed).unwrap(), original);
    assert!(decodes(&result));
}

#[cfg(target_os = "macos")]
const ACL_REFUSED_FOR: &str = "CONVERTO_TEST_ACL_REFUSED_FOR";

/// A sandbox refuses the ACL, because nothing else stops a file's owner from setting it.
#[cfg(target_os = "macos")]
#[test]
fn a_result_that_cannot_have_its_originals_acl_comes_back_out_and_neither_copy_is_lost() {
    let name =
        "a_result_that_cannot_have_its_originals_acl_comes_back_out_and_neither_copy_is_lost";
    if let Some(photo) = env::var_os(ACL_REFUSED_FOR) {
        let photo = PathBuf::from(photo);
        let trash = photo.with_file_name("Trash");
        let takes_its_place = photo.with_file_name("taken").exists();
        let trash = StandIn::new(trash, |original| {
            if takes_its_place {
                fs::write(original, "someone else's").unwrap();
            }
        });
        let events = run_with(&Installed::default(), &trash, &photo).unwrap();
        print!("{}", summary(events));
        return;
    }
    for is_taken in [false, true] {
        let folder = Folder::new();
        let photo = folder.png(DETAILED, "photo.png");
        let photo = fs::canonicalize(photo).unwrap();
        let original = fs::read(&photo).unwrap();
        tool("chmod", &["+a", "everyone allow read"], &photo);
        if is_taken {
            fs::write(folder.path("taken"), "").unwrap();
        }
        let result = photo.with_extension("jxl");
        let refused =
            format!("(version 1)(allow default)(deny file-write-acl (literal {result:?}))");

        let ended = Command::new("sandbox-exec")
            .args(["-p", &refused])
            .arg(env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(ACL_REFUSED_FOR, &photo)
            .output()
            .unwrap();

        assert!(ended.status.success(), "{ended:?}");
        assert!(
            text(&ended.stdout).contains("photo.png failed"),
            "{ended:?}"
        );
        assert!(!result.exists());
        if !is_taken {
            assert_eq!(fs::read(&photo).unwrap(), original);
            assert_eq!(names(folder.0.path()), ["photo.png"]);
            continue;
        }
        assert_eq!(fs::read(folder.path("Trash/photo.png")).unwrap(), original);
        let result = only_result(&photo.with_file_name(".converto"));
        assert!(text(&ended.stdout).contains(result.to_str().unwrap()));
    }
}

#[test]
fn a_replacement_under_way_finishes_when_the_run_is_interrupted() {
    let folder = Folder::new();
    let original = fs::read(folder.png(DETAILED, "Holiday/photo.png")).unwrap();
    let commands = Installed::default();
    let trash = StandIn::new(folder.path("Trash"), |_| {
        commands.interrupt(Interruption::CtrlC);
    });
    let holiday = folder.path("Holiday");

    run_with(&commands, &trash, &holiday).unwrap();

    assert_eq!(fs::read(trash.folder.join("photo.png")).unwrap(), original);
    assert_eq!(names(&holiday), ["photo.jxl"]);
    assert!(decodes(&holiday.join("photo.jxl")));
}

#[test]
fn an_interruption_while_neither_copy_will_go_back_keeps_both() {
    let folder = Folder::new();
    let original = fs::read(folder.png(DETAILED, "Holiday/photo.png")).unwrap();
    let commands = Installed::default();
    let trash = StandIn::new(folder.path("Trash"), |original: &Path| {
        commands.interrupt(Interruption::CtrlC);
        fs::write(original, "someone else's").unwrap();
        fs::write(original.with_extension("jxl"), "someone else's").unwrap();
    });

    let events = run_with(&commands, &trash, &folder.path("Holiday")).unwrap();

    assert_eq!(fs::read(trash.folder.join("photo.png")).unwrap(), original);
    let result = only_result(&folder.path("Holiday/.converto"));
    let summary = summary(events);
    assert!(summary.contains(result.to_str().unwrap()), "{summary}");
}

/// Starts other runs before every command of its own run, from its first check of the tools.
struct StartsOthers<'a> {
    outputs: Mutex<Vec<Output>>,
    targets: [&'a Path; 2],
}

impl Exec for StartsOthers<'_> {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let others = self.targets.map(|target| output(converto(target, KEEP)));
        self.outputs.lock().unwrap().extend(others);
        Installed::default().run(command, on_output)
    }
}

#[test]
fn a_second_run_on_the_same_target_or_in_the_same_folder_is_refused_whatever_it_chose() {
    let folder = Folder::new();
    let one = folder.png(DETAILED, "Holiday/one.png");
    let other = folder.png(DETAILED, "Holiday/other.png");
    let holiday = folder.path("Holiday");
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let exec = StartsOthers {
        outputs: Mutex::default(),
        targets: [&holiday, &other],
    };

    run_with(&exec, &trash, &one).unwrap();

    let outputs = exec.outputs.into_inner().unwrap();
    assert_ne!(outputs, []);
    for second in outputs {
        assert_eq!(second.status.code(), Some(1), "{second:?}");
        assert!(text(&second.stderr).contains("another run is using"));
    }
    assert_eq!(names(&holiday), ["one.jxl", "other.png"]);
    assert!(!folder.path("Holiday (converted)").exists());
}

#[test]
fn nothing_is_encoded_if_the_target_cannot_be_written_to_or_has_no_trash() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/photo.png");
    let holiday = folder.path("Holiday");
    let before = contents(&holiday);
    let trash = StandIn::new(folder.path("Trash"), |_| {});

    fs::set_permissions(&holiday, Permissions::from_mode(0o555)).unwrap();
    let not_writable = run_with(&Installed::default(), &trash, &holiday).unwrap_err();
    fs::set_permissions(&holiday, Permissions::from_mode(0o755)).unwrap();
    let no_trash = run_with(&Installed::default(), &Absent, &holiday).unwrap_err();

    assert!(
        matches!(
            &not_writable,
            RunError::WorkFolder(WorkFolderError::NotWritable { .. })
        ),
        "{not_writable}"
    );
    assert!(matches!(&no_trash, RunError::NoTrash(_)), "{no_trash}");
    assert_eq!(contents(&holiday), before);
}

#[cfg(target_os = "macos")]
#[test]
fn originals_on_another_disk_go_to_its_own_trash_and_a_locked_one_stays_put() {
    let folder = Folder::new();
    let stick = folder.path("Stick");
    let _disk = Disk::mount(&folder.path("stick.dmg"), &stick);
    let beach = fs::read(folder.png(DETAILED, "Stick/Holiday/beach.png")).unwrap();
    let locked = folder.png(DETAILED, "Stick/Holiday/locked.png");
    tool("chflags", &["uchg"], &locked);
    let holiday = folder.path("Stick/Holiday");

    let ended = output(converto(&holiday, TRASH));

    assert_eq!(ended.status.code(), Some(3), "{ended:?}");
    assert_eq!(names(&holiday), ["beach.jxl", "locked.png"], "{ended:?}");
    let user = fs::metadata(&holiday).unwrap().uid();
    let trashed = stick.join(format!(".Trashes/{user}/beach.png"));
    assert_eq!(fs::read(trashed).unwrap(), beach);
    let summary = text(&ended.stdout);
    assert!(summary.contains("  locked.png: it couldn't be moved to the Trash"));
    assert!(summary.contains("Empty the Trash to free"), "{summary}");
}

#[cfg(target_os = "macos")]
#[test]
fn runs_that_trash_files_with_the_same_name_at_once_overwrite_none_in_the_trash() {
    use std::sync::Arc;

    use converto::replace::SystemTrash;

    const FILES: usize = 100;
    const ORIGINALS_IN: &str = "CONVERTO_TEST_ORIGINALS_IN";
    const RUNS: usize = 4;

    let name = "runs_that_trash_files_with_the_same_name_at_once_overwrite_none_in_the_trash";
    if let Some(originals) = env::var_os(ORIGINALS_IN) {
        for folder in fs::read_dir(originals).unwrap() {
            let photo = folder.unwrap().path().join("photo.png");
            let photo = Opened::new(&photo).unwrap();
            SystemTrash::new(Arc::default(), None, None)
                .put(&photo)
                .unwrap();
        }
        return;
    }
    let folder = Folder::new();
    let stick = folder.path("Stick");
    let _disk = Disk::mount(&folder.path("stick.dmg"), &stick);
    let originals = (0..RUNS).map(|run| {
        let originals = stick.join(run.to_string());
        for number in 0..FILES {
            let folder = originals.join(number.to_string());
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("photo.png"), format!("{run} {number}")).unwrap();
        }
        originals
    });
    let originals: Vec<_> = originals.collect();

    let runs = originals.into_iter().map(|originals| {
        Command::new(env::current_exe().unwrap())
            .args(["--exact", name])
            .env(ORIGINALS_IN, originals)
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    });
    let runs: Vec<_> = runs.collect();

    for mut run in runs {
        assert!(run.wait().unwrap().success());
    }
    let user = fs::metadata(folder.0.path()).unwrap().uid();
    // macOS can add a file of its own.
    let trashed: Vec<_> = contents(&stick.join(format!(".Trashes/{user}")))
        .into_iter()
        .map(|(_, bytes)| bytes)
        .collect();
    let written = (0..RUNS).flat_map(|run| (0..FILES).map(move |number| format!("{run} {number}")));
    let missing: Vec<_> = written
        .filter(|written| !trashed.iter().any(|bytes| bytes == written.as_bytes()))
        .collect();
    assert_eq!(missing, [""; 0]);
}

#[cfg(target_os = "macos")]
#[test]
fn a_disk_with_no_trash_is_refused_before_anything_changes() {
    let folder = Folder::new();
    let stick = folder.path("Stick");
    let _disk = Disk::mount(&folder.path("stick.dmg"), &stick);
    // Where macOS would create the disk's Trash.
    fs::write(stick.join(".Trashes"), "").unwrap();
    folder.png(DETAILED, "Stick/Holiday/beach.png");

    let refused = output(converto(&stick.join("Holiday"), TRASH));

    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert!(text(&refused.stderr).contains("has no Trash"));
    assert_eq!(names(&stick.join("Holiday")), ["beach.png"]);
}

#[cfg(target_os = "linux")]
#[test]
fn an_original_lands_in_the_trash_that_linux_desktops_share() {
    let folder = Folder::new();
    let data_home = folder.path("data");
    let trash = data_home.join("Trash");
    let photo = folder.png(DETAILED, "Holiday/été 1%.png");
    let original = fs::read(&photo).unwrap();
    fs::create_dir_all(trash.join("info")).unwrap();
    fs::write(trash.join("info/été 1%.png.trashinfo"), "someone else's").unwrap();

    let mut command = converto(&photo, TRASH);
    command.env("XDG_DATA_HOME", &data_home);
    let ended = output(command);

    assert_eq!(ended.status.code(), Some(0), "{ended:?}");
    assert_eq!(names(&folder.path("Holiday")), ["été 1%.jxl"]);
    assert_eq!(
        fs::read(trash.join("files/été 1% 2.png")).unwrap(),
        original
    );
    let info = fs::read_to_string(trash.join("info/été 1% 2.png.trashinfo")).unwrap();
    let holiday = fs::canonicalize(folder.path("Holiday")).unwrap();
    let path = format!("Path={}/%C3%A9t%C3%A9%201%25.png", holiday.display());
    let lines: Vec<_> = info.lines().collect();
    assert_eq!(lines[..2], ["[Trash Info]", &path]);
    let date = lines[2].strip_prefix("DeletionDate=").unwrap();
    tool("date", &["--date"], Path::new(date));
    assert_eq!(names(&trash).len(), 3);
}

#[cfg(target_os = "linux")]
#[test]
fn originals_on_a_disk_with_no_trash_are_never_copied_to_the_home_one() {
    // The top of the disk that holds the build is an administrator's.
    let folder = Folder(tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap());
    let photo = folder.png(DETAILED, "photo.png");
    let data_home = tempfile::tempdir_in("/dev/shm").unwrap();

    let mut command = converto(&photo, TRASH);
    command.env("XDG_DATA_HOME", data_home.path());
    let refused = output(command);

    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert!(text(&refused.stderr).contains("has no Trash"));
    assert_eq!(names(folder.0.path()), ["photo.png"]);
    assert_eq!(names(data_home.path()), [""; 0]);
}

#[cfg(target_os = "linux")]
#[test]
fn an_original_on_another_disk_goes_to_the_trash_at_its_top_level() {
    // The one other disk that every user can write to.
    let top = Path::new("/dev/shm");
    let folder = Folder(tempfile::tempdir_in(top).unwrap());
    let photo = folder.png(DETAILED, "photo.png");
    let original = fs::read(&photo).unwrap();
    // A home Trash that leads nowhere says nothing about this disk.
    let data_home = tempfile::tempdir().unwrap();
    symlink("nowhere", data_home.path().join("Trash")).unwrap();

    let mut command = converto(&photo, TRASH);
    command.env("XDG_DATA_HOME", data_home.path());
    let ended = output(command);

    let user = fs::metadata(folder.0.path()).unwrap().uid();
    let trash = top.join(format!(".Trash-{user}"));
    let relative = photo.strip_prefix(top).unwrap().to_str().unwrap();
    let (info, _) = contents(&trash.join("info"))
        .into_iter()
        .find(|(_, info)| text(info).contains(&format!("\nPath={relative}\n")))
        .unwrap_or_else(|| panic!("{ended:?}"));
    let trashed = trash.join("files").join(info.file_stem().unwrap());
    let found = fs::read(&trashed).unwrap();
    // Only this test's own files go, because the Trash is shared.
    fs::remove_file(&trashed).unwrap();
    fs::remove_file(&info).unwrap();
    for folder in ["files", "info", ""] {
        let _ = fs::remove_dir(trash.join(folder));
    }
    assert_eq!(found, original);
    assert_eq!(ended.status.code(), Some(0), "{ended:?}");
    assert_eq!(names(folder.0.path()), ["photo.jxl"]);
}

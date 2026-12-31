use std::env;
use std::fs::{self, Permissions};
use std::io::{self, ErrorKind};
use std::ops::ControlFlow;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Stdio;
use std::process::{self, Command, Output};
use std::sync::{Mutex, OnceLock, mpsc};

use clap::Parser;
use converto::check::{Candidate, Checked, Efficiency, Facts, Likeness};
use converto::cli::{Choices, Cli, Flags};
use converto::convert::{Failure, Outcome};
use converto::exec::{Ending, Exec, Installed, Interruption, Watched};
use converto::memory::Memory;
use converto::offer::{Choose, Offer};
use converto::replace::{
    Displaced, Opened, Removal, Repair, ReplaceError, Trash, WorkFolder, WorkFolderError, checksum,
    repair_left_in, replace,
};
use converto::report::{Look, summarise};
use converto::run::{Event, NameKept, RunError, run};
use converto::scan::{Compression, Contents, Dimensions, Image, identify};

#[cfg(target_os = "macos")]
use crate::disk::Disk;
use crate::files::{DETAILED, FLAT, Folder, cut_short, text};
use crate::folder::tiff_with;
use crate::live_photos::{IDENTIFIER, live_photo_video};
use crate::tools::{output_of, read, tool};
use crate::videos::{CLIP, H264};

const DELETE: &str = "--images jxl --videos h265 --originals delete --mode fast";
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
    let mut decode = Command::new("djxl");
    decode.args(["--quiet", "--disable_output"]).arg(result);
    output_of(&mut decode).status.success()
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
    run_choosing(TRASH, exec, trash, target)
}

fn run_choosing(
    choices: &str,
    exec: &impl Exec,
    trash: &impl Trash,
    target: &Path,
) -> Result<Vec<Event>, RunError> {
    run_asking(parse(choices, target), exec, trash, target)
}

fn parse(choices: &str, target: &Path) -> Choices {
    let args = ["converto", target.to_str().unwrap()];
    let cli = Cli::try_parse_from(args.into_iter().chain(choices.split(' '))).unwrap();
    cli.choices().unwrap()
}

fn run_asking(
    choose: impl Choose,
    exec: &impl Exec,
    trash: &impl Trash,
    target: &Path,
) -> Result<Vec<Event>, RunError> {
    let (events, received) = mpsc::channel();
    let memory = Memory::of_this_computer();
    run(exec, trash, target, None, memory, choose, &events)?;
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
    summarise(&received, &mut summary, &mut Vec::new(), None, || {
        Look::Plain
    })
    .unwrap();
    text(&summary).to_owned()
}

#[test]
fn a_target_in_any_trash_is_refused_before_anything_changes() {
    let folder = Folder::new();
    let data_home = folder.path("data");
    let in_trash = [
        "Home/.Trash/Holiday",
        "Home/.local/share/Trash/files/Holiday",
        "Stick/.Trash/1000/files/Holiday",
        "Stick/.Trash-1000/files/Holiday",
        "Stick/.Trashes/501/Holiday",
        // Only Linux has one here.
        #[cfg(target_os = "linux")]
        "data/Trash/files/Holiday",
    ];
    let photos = in_trash.map(|holiday| folder.png(DETAILED, &format!("{holiday}/beach.png")));
    let link = folder.path("link");
    symlink(folder.path(in_trash[0]), &link).unwrap();
    let mut refused = vec![link.join("beach.png"), link, folder.path("Home/.Trash")];
    refused.extend(photos);
    refused.extend(in_trash.map(|holiday| folder.path(holiday)));
    folder.png(DETAILED, "Trash/Holiday/beach.png");
    let before = contents(folder.0.path());
    let run = |target: &Path, choices: &str| {
        let mut command = converto(target, choices);
        command.env("XDG_DATA_HOME", &data_home);
        output(command)
    };

    for target in refused {
        for choices in [&format!("{KEEP} --dry-run"), KEEP] {
            let ended = run(&target, choices);

            assert_eq!(ended.status.code(), Some(2), "{ended:?}");
            assert!(text(&ended.stderr).contains("emptying the Trash"));
        }
    }
    assert_eq!(contents(folder.0.path()), before);

    let ended = run(&folder.path("Trash/Holiday"), KEEP);

    assert_eq!(ended.status.code(), Some(0), "{ended:?}");
    assert!(folder.path("Trash/Holiday (converted)/beach.jxl").exists());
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
    let freed = format!(
        "Check the results, then empty the Trash to free {} kB.",
        size / 1000
    );
    assert!(summary.contains(&freed), "{summary}");
    assert_eq!(fs::read(unrelated).unwrap(), b"someone else's");
}

#[test]
fn a_misnamed_file_keeps_its_name_beside_one_that_the_run_replaced() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/photo.png");
    let holiday = folder.path("Holiday");
    let misnamed = holiday.join("photo.jxl");
    let dng = tiff_with(&[(0x0106, 2), (0xC612, 0x0104)]);
    fs::write(&misnamed, &dng).unwrap();
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let choices = format!("{TRASH} --misnamed rename");

    let events = run_choosing(&choices, &Installed::default(), &trash, &holiday).unwrap();

    assert_eq!(names(&holiday), ["photo.jxl", "photo.png.jxl"]);
    assert_eq!(fs::read(&misnamed).unwrap(), dng);
    let is_reported = events.iter().any(|event| {
        matches!(event, Event::Renamed { path, renamed: Err(NameKept::HasCompanion) }
            if path.ends_with("photo.jxl"))
    });
    assert!(is_reported, "{events:?}");
}

const CRASH_ON: &str = "CONVERTO_TEST_CRASH_ON";

/// Runs on a file, or a folder with only one, until the original is in a folder named `Trash` beside
/// the target's own, and crashes there. Gives the folder that the work folder has for the file.
fn crash_between_the_two_steps(target: &Path) -> PathBuf {
    let crashed = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "trash::the_next_run_repairs_what_a_crash_left_whichever_target_left_it",
        ])
        .env(CRASH_ON, target)
        .output()
        .unwrap();
    assert!(crashed.status.success(), "{crashed:?}");
    let left = contents(&target_folder(target).join(".converto"));
    let results: Vec<_> = left.iter().filter(|(path, _)| decodes(path)).collect();
    assert_eq!(results.len(), 1, "{left:?}");
    results[0].0.parent().unwrap().to_owned()
}

fn target_folder(target: &Path) -> &Path {
    if target.is_dir() {
        target
    } else {
        target.parent().unwrap()
    }
}

#[test]
fn the_next_run_repairs_what_a_crash_left_whichever_target_left_it() {
    if let Some(target) = env::var_os(CRASH_ON) {
        let target = PathBuf::from(target);
        let trash = target_folder(&target).with_file_name("Trash");
        // Leaves without cleaning up, as a crash does.
        let trash = StandIn::new(trash, |_| process::exit(0));
        run_with(&Installed::default(), &trash, &target).unwrap();
        unreachable!("the Trash ends the process");
    }

    for (next, listed, results) in [
        // The crash left it with neither copy in its place.
        ("Holiday/beach.png", "", &[][..]),
        (
            "Holiday/sunset.png",
            "would convert   sunset.png → sunset (converted).jxl\n",
            &["Holiday/sunset (converted).jxl"],
        ),
        (
            "Holiday",
            "would convert   sunset.png → sunset.jxl\n",
            &["Holiday (converted)/sunset.jxl"],
        ),
    ] {
        let folder = Folder::new();
        let beach = folder.png(DETAILED, "Holiday/beach.png");
        folder.png(DETAILED, "Holiday/sunset.png");
        crash_between_the_two_steps(&beach);
        let before = contents(folder.0.path());

        let previewed = output(converto(&folder.path(next), &format!("{KEEP} --dry-run")));

        assert_eq!(previewed.status.code(), Some(0), "{next}: {previewed:?}");
        assert_eq!(text(&previewed.stdout), listed, "{next}");
        let notice = "beach.png. A real run would try to repair that before anything else";
        assert!(text(&previewed.stderr).contains(notice), "{previewed:?}");
        assert_eq!(contents(folder.0.path()), before, "{next}");

        let ended = output(converto(&folder.path(next), KEEP));

        assert_eq!(ended.status.code(), Some(0), "{next}: {ended:?}");
        let repairs = text(&ended.stderr);
        assert!(repairs.contains("beach.png: its result was put in place"));
        let mut expected = ["Holiday/beach.jxl", "Holiday/sunset.png", "Trash/beach.png"].to_vec();
        expected.extend(results);
        expected.sort_by(|one, other| Path::new(one).cmp(Path::new(other)));
        assert_eq!(names(folder.0.path()), expected, "{next}");
        assert!(decodes(&folder.path("Holiday/beach.jxl")));
        assert!(!folder.path("Holiday/.converto").exists());
    }
}

#[derive(Clone, Copy, Debug)]
enum Place {
    /// Where a result goes for a moment as it's taken back out.
    Aside,
    /// The original's own, or the one its result is given.
    Final,
    Nowhere,
    WorkFolder,
}

/// An original whose conversion was cut short by a crash.
struct Crashed {
    /// The contents of the original and its result.
    contents: [Vec<u8>; 2],
    folder: Folder,
    /// Where the original and its result belong, which may be the same place.
    places: [PathBuf; 2],
    /// Where the two wait in the work folder.
    waiting: [PathBuf; 2],
}

impl Crashed {
    /// Leaves the original and its result where a crash could have left them.
    fn leaving(folder: Folder, name: &str, at: [Place; 2]) -> Self {
        let original = folder.jpeg("2", &format!("Holiday/{name}"));
        fs::write(folder.path("Holiday/notes.txt"), "not a picture").unwrap();
        let slot = crash_between_the_two_steps(&original);
        let trashed = folder.path("Trash").join(name);
        let waiting = [slot.join("original"), slot.join("result")];
        let crashed = Self {
            contents: [&trashed, &waiting[1]].map(|path| fs::read(path).unwrap()),
            places: [original.clone(), original.with_extension("jxl")],
            folder,
            waiting,
        };
        let now = [&trashed, &crashed.waiting[1]];
        for index in 0..2 {
            match at[index] {
                Place::Aside => {
                    let aside = crashed.waiting[index].with_extension("aside");
                    fs::rename(now[index], aside).unwrap();
                }
                Place::Final => fs::rename(now[index], &crashed.places[index]).unwrap(),
                Place::Nowhere => fs::remove_file(now[index]).unwrap(),
                Place::WorkFolder => fs::rename(now[index], &crashed.waiting[index]).unwrap(),
            }
        }
        crashed
    }

    /// Runs on another file in the same folder, with nothing to convert.
    fn next_run(&self) -> Output {
        output(converto(&self.folder.path("Holiday/notes.txt"), KEEP))
    }

    /// Gives what a dry run says of the crash.
    fn dry_run(&self) -> String {
        let holiday = self.folder.path("Holiday");
        let before = contents(&holiday);
        let flags = format!("{KEEP} --dry-run");
        let ended = output(converto(&holiday.join("notes.txt"), &flags));
        assert_eq!(ended.status.code(), Some(0), "{ended:?}");
        assert_eq!(contents(&holiday), before);
        text(&ended.stderr).to_owned()
    }

    fn assert_only_survivor(&self, survivor: usize, case: &str) {
        let place = &self.places[survivor];
        let now = fs::read(place).unwrap_or_else(|error| panic!("{error}: {case}"));
        assert_eq!(now, self.contents[survivor], "{case}");
        let mut left = ["notes.txt", place.file_name().unwrap().to_str().unwrap()];
        left.sort_unstable();
        let holiday = self.folder.path("Holiday");
        let names: Vec<_> = names(&holiday)
            .into_iter()
            .filter(|name| !name.starts_with("._"))
            .collect();
        assert_eq!(names, left, "{case}");
        assert!(!holiday.join(".converto").exists(), "{case}");
    }
}

const ORIGINAL: usize = 0;
const RESULT: usize = 1;

/// Whether every name that a crashed run could have claimed has an empty file.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Placeholders {
    Everywhere,
    Nowhere,
}

/// Checks every state that a crash can leave, each in a new folder.
fn check_repairs(new_folder: impl Fn() -> Folder, placeholders: Placeholders) {
    use Place::{Aside, Final, Nowhere, WorkFolder};

    for name in ["photo.jpg", "photo.jxl"] {
        for (at, survivor) in [
            ([Nowhere, Aside], RESULT),
            ([WorkFolder, Aside], RESULT),
            ([Nowhere, WorkFolder], RESULT),
            ([WorkFolder, WorkFolder], RESULT),
            ([Final, WorkFolder], ORIGINAL),
            ([WorkFolder, Nowhere], ORIGINAL),
            ([WorkFolder, Final], RESULT),
        ] {
            let crashed = Crashed::leaving(new_folder(), name, at);
            if placeholders == Placeholders::Everywhere {
                let aside = crashed.waiting[RESULT].with_extension("aside");
                for path in crashed
                    .places
                    .iter()
                    .chain(&crashed.waiting)
                    .chain([&aside])
                {
                    let _ = fs::File::create_new(path);
                }
            }

            let previewed = crashed.dry_run();
            let ended = crashed.next_run();

            let case = format!("{name} {at:?}: {previewed} {ended:?}");
            let notice = match placeholders {
                // An empty file could be someone's, so a dry run may promise less.
                Placeholders::Everywhere => "An earlier run ended while replacing",
                Placeholders::Nowhere => "would try to repair",
            };
            assert!(previewed.contains(notice), "{case}");
            assert_eq!(ended.status.code(), Some(0), "{case}");
            assert!(text(&ended.stderr).contains(name), "{case}");
            let may_share_trash =
                placeholders == Placeholders::Everywhere && matches!(at[ORIGINAL], Final);
            let warns = text(&ended.stderr).contains("before you empty the Trash");
            assert_eq!(warns, may_share_trash, "{case}");
            crashed.assert_only_survivor(survivor, &case);
        }
    }
}

#[test]
fn every_state_that_a_crash_can_leave_is_repaired_without_losing_a_file() {
    check_repairs(Folder::new, Placeholders::Nowhere);
}

#[cfg(target_os = "macos")]
#[test]
fn repairs_clear_the_empty_files_that_claim_names_on_a_disk_that_overwrites() {
    let folder = Folder::new();
    let stick = folder.path("Stick");
    let _disk = Disk::mount("ExFAT", &folder.path("stick.dmg"), &stick);

    let new_folder = || Folder(tempfile::tempdir_in(&stick).unwrap());
    check_repairs(new_folder, Placeholders::Everywhere);

    // A power cut can bring back the name that an original had before it moved to the Trash.
    let crashed = Crashed::leaving(new_folder(), "photo.jpg", [Place::Final, Place::Final]);
    assert!(crashed.dry_run().contains("would try to repair"));
    let ended = crashed.next_run();
    assert!(
        text(&ended.stderr).contains("before you empty the Trash"),
        "{ended:?}"
    );
    assert!(crashed.places.iter().all(|place| place.exists()));

    // This disk can't tell two identical files from one that it lists twice.
    let at = [Place::Nowhere, Place::WorkFolder];
    let crashed = Crashed::leaving(new_folder(), "photo.jpg", at);
    let both = [&crashed.waiting[RESULT], &crashed.places[RESULT]];
    fs::copy(both[0], both[1]).unwrap();
    let modified = fs::metadata(both[0]).unwrap().modified().unwrap();
    let copy = fs::File::options().write(true).open(both[1]).unwrap();
    copy.set_modified(modified).unwrap();
    drop(copy);
    let ended = crashed.next_run();
    assert_eq!(ended.status.code(), Some(3), "{ended:?}");
    assert!(
        text(&ended.stderr).contains("its disk may list one file as both"),
        "{ended:?}"
    );
    for path in both {
        assert_eq!(fs::read(path).unwrap(), crashed.contents[RESULT]);
    }
}

#[test]
fn an_original_is_never_deleted_for_a_damaged_result() {
    use Place::{Final, WorkFolder};

    for name in ["photo.jpg", "photo.jxl"] {
        for at in [[WorkFolder, WorkFolder], [WorkFolder, Final]] {
            let crashed = Crashed::leaving(Folder::new(), name, at);
            let result = [&crashed.waiting[RESULT], &crashed.places[RESULT]]
                .into_iter()
                .find(|path| path.exists())
                .unwrap();
            blank(result);

            let previewed = crashed.dry_run();
            let ended = crashed.next_run();

            let case = format!("{name} {at:?}: {previewed} {ended:?}");
            if let WorkFolder = at[RESULT] {
                assert!(previewed.contains("would try to repair"), "{case}");
                assert_eq!(ended.status.code(), Some(0), "{case}");
                crashed.assert_only_survivor(ORIGINAL, &case);
                continue;
            }
            assert!(previewed.contains("may not be able"), "{case}");
            // Only the user can tell whether it's damaged, or a file of their own.
            assert_eq!(ended.status.code(), Some(3), "{case}");
            let original = fs::read(&crashed.waiting[ORIGINAL]).unwrap();
            assert_eq!(original, crashed.contents[ORIGINAL]);
            assert!(result.exists());
            for path in [&crashed.waiting[ORIGINAL], result] {
                assert!(text(&ended.stderr).contains(path.to_str().unwrap()));
            }
        }
    }
}

/// Leaves what a power cut can: the right size and date, but no contents.
fn blank(file: &Path) {
    let metadata = fs::metadata(file).unwrap();
    fs::write(file, vec![0; metadata.len().try_into().unwrap()]).unwrap();
    let file = fs::File::options().write(true).open(file).unwrap();
    file.set_modified(metadata.modified().unwrap()).unwrap();
}

#[test]
fn a_result_outlives_a_damaged_original() {
    use Place::{Final, WorkFolder};

    for (at, damage) in [
        ([Final, WorkFolder], blank as fn(&Path)),
        ([WorkFolder, WorkFolder], blank),
        ([WorkFolder, WorkFolder], cut_short),
        ([WorkFolder, Final], blank),
        ([WorkFolder, Final], cut_short),
    ] {
        let crashed = Crashed::leaving(Folder::new(), "photo.jpg", at);
        damage(match at[ORIGINAL] {
            Final => &crashed.places[ORIGINAL],
            _ => &crashed.waiting[ORIGINAL],
        });

        let ended = crashed.next_run();

        assert_eq!(ended.status.code(), Some(3), "{at:?}: {ended:?}");
        let results = [&crashed.waiting[RESULT], &crashed.places[RESULT]];
        assert!(results.into_iter().any(|path| decodes(path)), "{at:?}");
    }
}

#[test]
fn a_repair_that_cannot_be_made_leaves_every_copy_where_it_is_and_says_where() {
    use Place::{Final, Nowhere, WorkFolder};

    const OTHER: &str = "someone else's";
    // Which copy takes its place once the file in its way has moved, if that's all it needs.
    for (name, at, taken, contents_there, then_repaired) in [
        // Someone else's file has the result's place, the original's place, or both.
        (
            "photo.jpg",
            [Nowhere, WorkFolder],
            "photo.jxl",
            OTHER,
            Some(RESULT),
        ),
        ("photo.jpg", [Nowhere, WorkFolder], "photo.jpg", OTHER, None),
        (
            "photo.jxl",
            [WorkFolder, WorkFolder],
            "photo.jxl",
            OTHER,
            Some(RESULT),
        ),
        (
            "photo.jxl",
            [WorkFolder, Nowhere],
            "photo.jxl",
            OTHER,
            Some(ORIGINAL),
        ),
        (
            "photo.jxl",
            [WorkFolder, WorkFolder],
            "photo.jxl",
            "",
            Some(RESULT),
        ),
        // The original or the result was edited after the crash.
        ("photo.jpg", [Final, WorkFolder], "photo.jpg", OTHER, None),
        (
            "photo.jxl",
            [WorkFolder, Final],
            "photo.jxl",
            OTHER,
            Some(ORIGINAL),
        ),
    ] {
        let crashed = Crashed::leaving(Folder::new(), name, at);
        let holiday = crashed.folder.path("Holiday");
        let taken = holiday.join(taken);
        fs::write(&taken, contents_there).unwrap();
        let before = contents(&holiday);
        let move_it = format!(
            "doesn't recognise is now at {}. Move or rename that file, but keep it, then run converto \
             again.",
            fs::canonicalize(&taken).unwrap().display()
        );

        for target in [&holiday.join("notes.txt"), &crashed.places[ORIGINAL]] {
            let unchanged = contents(&holiday);
            let previewed = output(converto(target, &format!("{KEEP} --dry-run")));
            assert_eq!(previewed.status.code(), Some(0), "{previewed:?}");
            let said = text(&previewed.stderr);
            let expected = match then_repaired {
                // An empty file may only claim the name, which shows only by changing something.
                Some(_) if !contents_there.is_empty() => &move_it,
                _ => "may not be able",
            };
            assert!(said.contains(expected), "{name} {at:?}: {said}");
            assert_eq!(contents(&holiday), unchanged);

            let ended = output(converto(target, KEEP));

            let case = format!("{name} {at:?} {}: {ended:?}", taken.display());
            assert_eq!(ended.status.code(), Some(3), "{case}");
            let said = text(&ended.stderr);
            if then_repaired.is_some() {
                assert!(said.contains(&move_it), "{case}");
                assert!(!said.contains("delete"), "{case}");
            } else {
                for path in crashed.waiting.iter().filter(|path| path.exists()) {
                    assert!(said.contains(path.to_str().unwrap()), "{case}");
                }
            }
            // Whatever has its place now, the original itself went to the Trash or was edited.
            assert_eq!(
                said.contains("the Trash"),
                !crashed.waiting[ORIGINAL].exists(),
                "{case}"
            );
            let lock = holiday.join(".converto/lock");
            let after: Vec<_> = contents(&holiday)
                .into_iter()
                .filter(|(path, _)| *path != lock)
                .collect();
            let before: Vec<_> = before.iter().filter(|(path, _)| *path != lock).collect();
            assert!(after.iter().eq(before), "{case}");
        }

        let Some(survivor) = then_repaired else {
            continue;
        };
        fs::rename(&taken, crashed.folder.path("moved")).unwrap();
        let ended = crashed.next_run();
        let case = format!("{name} {at:?}, once it moved: {ended:?}");
        assert_eq!(ended.status.code(), Some(0), "{case}");
        crashed.assert_only_survivor(survivor, &case);
    }
}

#[test]
fn a_run_takes_no_name_that_a_repair_needs_once_the_file_in_its_way_has_moved() {
    use Place::{Nowhere, WorkFolder};

    const TO_WEBP: &str = "--images webp --videos h265 --originals trash --mode fast";
    let crashed = Crashed::leaving(Folder::new(), "photo.webp", [Nowhere, WorkFolder]);
    let holiday = crashed.folder.path("Holiday");
    let [original, result] = &crashed.places;
    fs::write(result, "someone else's").unwrap();
    crashed.folder.png(DETAILED, "Holiday/photo.png");
    let trash = StandIn::new(crashed.folder.path("Trash"), |_| {});

    run_choosing(TO_WEBP, &Installed::default(), &trash, &holiday).unwrap();

    assert!(holiday.join("photo.png.webp").exists());
    assert!(!original.exists());

    fs::rename(result, crashed.folder.path("moved")).unwrap();
    let ended = crashed.next_run();
    assert_eq!(ended.status.code(), Some(0), "{ended:?}");
    assert_eq!(fs::read(result).unwrap(), crashed.contents[RESULT]);
}

#[test]
fn the_trash_is_not_to_be_emptied_while_it_may_have_an_original_that_was_not_repaired() {
    use Place::{Final, Nowhere, WorkFolder};

    let taken = Crashed::leaving(Folder::new(), "photo.jpg", [Nowhere, WorkFolder]);
    fs::write(&taken.places[RESULT], "someone else's").unwrap();
    let damaged = Crashed::leaving(Folder::new(), "photo.jpg", [Nowhere, Final]);
    blank(&damaged.places[RESULT]);
    let replaced = Crashed::leaving(Folder::new(), "photo.jpg", [Nowhere, WorkFolder]);
    fs::write(&replaced.waiting[ORIGINAL], "someone else's").unwrap();
    let listed_twice = Crashed::leaving(Folder::new(), "photo.jpg", [Final, WorkFolder]);
    fs::hard_link(&listed_twice.waiting[RESULT], &listed_twice.places[RESULT]).unwrap();

    for (crashed, target, mode) in [
        (&taken, "Holiday/beach.png", 0o700),
        (&taken, "Holiday", 0o700),
        (&taken, "Holiday", 0o000),
        (&damaged, "Holiday", 0o700),
        (&replaced, "Holiday", 0o700),
        (&listed_twice, "Holiday/beach.png", 0o700),
    ] {
        let trash = StandIn::new(crashed.folder.path("Trash"), |_| {});
        let slot = crashed.waiting[RESULT].parent().unwrap();
        crashed.folder.png(DETAILED, "Holiday/beach.png");
        let target = crashed.folder.path(target);
        fs::set_permissions(slot, Permissions::from_mode(mode)).unwrap();
        let summary = summary(run_with(&Installed::default(), &trash, &target).unwrap());
        fs::set_permissions(slot, Permissions::from_mode(0o700)).unwrap();

        assert!(summary.contains("Before you empty the Trash"), "{summary}");
        fs::remove_file(crashed.folder.path("Holiday/beach.jxl")).unwrap();
    }
}

#[test]
fn neither_name_is_deleted_if_a_disk_lists_a_file_twice() {
    use Place::WorkFolder;

    for twice in [ORIGINAL, RESULT] {
        let crashed = Crashed::leaving(Folder::new(), "photo.jpg", [WorkFolder, WorkFolder]);
        // As a power cut during a move can leave FAT and exFAT.
        fs::hard_link(&crashed.waiting[twice], &crashed.places[twice]).unwrap();
        assert!(crashed.dry_run().contains("may not be able"));

        let ended = crashed.next_run();

        assert_eq!(ended.status.code(), Some(3), "{ended:?}");
        for path in [&crashed.waiting[twice], &crashed.places[twice]] {
            assert!(path.exists());
            assert!(text(&ended.stderr).contains(path.to_str().unwrap()));
        }
        assert!(crashed.waiting.iter().all(|path| path.exists()));
    }
}

#[test]
fn a_run_on_a_subfolder_first_repairs_what_a_run_above_left_there_and_nothing_else() {
    const TO_WEBP: &str = "--only images --images webp --originals trash --mode fast";
    for is_original_back in [true, false] {
        let folder = Folder::new();
        let photo = folder.jpeg("2", "Holiday/June/photo.jpg");
        let [holiday, june, may] =
            ["Holiday", "Holiday/June", "Holiday/May"].map(|path| folder.path(path));
        fs::create_dir(&may).unwrap();
        crash_between_the_two_steps(&holiday);
        if is_original_back {
            // As if it had crashed just before it moved the original.
            fs::rename(folder.path("Trash/photo.jpg"), &photo).unwrap();
        }
        let trash = StandIn::new(folder.path("Trash"), |_| {});
        let before = contents(&holiday);

        run_choosing(TO_WEBP, &Installed::default(), &trash, &may).unwrap();
        assert_eq!(contents(&holiday), before);
        let previewed = output(converto(&june, &format!("{KEEP} --dry-run")));
        assert!(text(&previewed.stderr).contains("would try to repair"));
        assert_eq!(contents(&holiday), before);
        let (target, result) = if is_original_back {
            (&june, "June/photo.webp")
        } else {
            (&photo, "June/photo.jxl")
        };
        run_choosing(TO_WEBP, &Installed::default(), &trash, target).unwrap();

        assert_eq!(names(&holiday), [result]);
        assert!(!holiday.join(".converto").exists());
    }
}

#[test]
fn a_result_left_by_a_crash_is_cleared_if_the_same_one_has_taken_its_place_since() {
    // In the second, the result needs its original's own name.
    for name in ["photo.jpg", "photo.jxl"] {
        let folder = Folder::new();
        let photo = folder.jpeg("2", &format!("Holiday/June/{name}"));
        let [holiday, june] = ["Holiday", "Holiday/June"].map(|path| folder.path(path));
        crash_between_the_two_steps(&holiday);
        // As if it had crashed just before it moved the original.
        fs::rename(folder.path("Trash").join(name), &photo).unwrap();
        // Older versions converted a subfolder without looking for a work folder above it.
        let hidden = folder.path("hidden");
        fs::rename(holiday.join(".converto"), &hidden).unwrap();
        let trash = StandIn::new(folder.path("Trash"), |_| {});
        run_with(&Installed::default(), &trash, &june).unwrap();
        fs::rename(&hidden, holiday.join(".converto")).unwrap();
        assert_eq!(names(&june), ["photo.jxl"]);
        let result = fs::read(june.join("photo.jxl")).unwrap();

        let previewed = output(converto(&holiday, &format!("{KEEP} --dry-run")));
        let ended = output(converto(&holiday, KEEP));

        let case = format!("{name}: {previewed:?} {ended:?}");
        assert!(
            text(&previewed.stderr).contains("would try to repair"),
            "{case}"
        );
        assert_eq!(ended.status.code(), Some(0), "{case}");
        assert_eq!(names(&holiday), ["June/photo.jxl"], "{case}");
        assert_eq!(fs::read(june.join("photo.jxl")).unwrap(), result);
        assert!(!holiday.join(".converto").exists(), "{case}");
    }
}

#[test]
fn an_interrupted_run_keeps_what_it_has_yet_to_repair() {
    use Place::{Nowhere, WorkFolder};

    for at in [[WorkFolder, WorkFolder], [Nowhere, WorkFolder]] {
        let crashed = Crashed::leaving(Folder::new(), "photo.jpg", at);
        let waiting = crashed.waiting.each_ref().map(|path| path.exists());
        let commands = Installed::default();
        commands.interrupt(Interruption::CtrlC);

        let target = crashed.folder.path("Holiday/notes.txt");
        let events = run_choosing(KEEP, &commands, &Absent, &target);

        assert!(matches!(events, Err(RunError::Stopped)), "{events:?}");
        assert_eq!(
            crashed.waiting.each_ref().map(|path| path.exists()),
            waiting
        );
        let ended = crashed.next_run();
        crashed.assert_only_survivor(RESULT, &format!("{at:?}: {ended:?}"));
    }
}

#[test]
fn originals_are_deleted_only_where_there_is_no_trash() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    // A result that needs its original's own name, and one that would save too little.
    folder.jpeg("2", "Holiday/June/photo.jxl");
    folder.generate(FLAT, &["-frames:v", "1", "-q:v", "31"], "Holiday/tiny.jpg");
    let h264: Vec<_> = H264.split(' ').collect();
    folder.generate(CLIP, &h264, "Holiday/video.mov");
    let holiday = folder.path("Holiday");
    let before = contents(&holiday);
    let trash = StandIn::new(folder.path("Trash"), |_| {});

    let refused = run_choosing(DELETE, &Installed::default(), &trash, &holiday).unwrap_err();
    assert!(matches!(&refused, RunError::HasTrash(_)), "{refused}");
    assert_eq!(contents(&holiday), before);

    let events = run_choosing(DELETE, &Installed::default(), &Absent, &holiday).unwrap();
    assert_eq!(
        names(&holiday),
        ["June/photo.jxl", "beach.jxl", "tiny.jpg", "video.mp4"]
    );
    for result in ["June/photo.jxl", "beach.jxl"] {
        assert!(decodes(&holiday.join(result)), "{result}");
    }
    assert!(!holiday.join(".converto").exists());
    let summary = summary(events);
    assert!(summary.contains("so their space is free now."), "{summary}");
}

#[test]
fn a_later_run_never_makes_the_lossless_result_of_a_tiff_or_bmp_lossy_unless_told_to() {
    let folder = Folder::new();
    let picture = |codec, pixels, name: &str| {
        let args = ["-frames:v", "1", "-c:v", codec, "-pix_fmt", pixels];
        folder.generate(DETAILED, &[&args[..], &["-f", "image2"]].concat(), name);
    };
    picture("bmp", "bgr24", "Scans/logo.bmp");
    picture("tiff", "rgb24", "Scans/scan.tif");
    picture("tiff", "rgb48le", "Scans/slide.tif");
    let scans = folder.path("Scans");
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let trashing = |choices: &str| {
        let choices = format!("--only images --originals trash --mode fast {choices}");
        run_choosing(&choices, &Installed::default(), &trash, &scans).unwrap();
    };
    let is_lossy = |name: &str| {
        let Contents::Image(Image::JpegXl { compression, .. }) =
            identify(&scans.join(name)).unwrap()
        else {
            panic!("{name} isn't a JPEG XL");
        };
        compression == Compression::Lossy
    };

    let deleted = folder.path("Deleted");
    fs::create_dir(&deleted).unwrap();
    for (original, _) in contents(&scans) {
        fs::copy(&original, deleted.join(original.file_name().unwrap())).unwrap();
    }
    let deleting = || {
        let choices = "--only images --images jxl --mode fast --originals delete";
        run_choosing(choices, &Installed::default(), &Absent, &deleted).unwrap();
        contents(&deleted)
    };
    let results = deleting();
    assert_eq!(names(&deleted), ["logo.jxl", "scan.jxl", "slide.jxl"]);
    assert_eq!(deleting(), results);

    trashing("--images jxl");
    let results = contents(&scans);
    assert_eq!(names(&scans), ["logo.jxl", "scan.jxl", "slide.jxl"]);
    for images in ["jxl", "jxl-lossless", "webp"] {
        for tiffs in ["", " --tiffs-and-bmps jxl-lossless"] {
            let choices = format!("--images {images}{tiffs}");
            let dry_run = format!("--only images --originals trash {choices} --dry-run");
            let previewed = output(converto(&scans, &dry_run));
            let listed = text(&previewed.stdout);
            let skipped = "because it's already a JPEG XL";
            assert_eq!(listed.matches(skipped).count(), 3, "{choices}: {listed}");

            trashing(&choices);

            assert!(contents(&scans) == results, "{choices}");
        }
    }

    // Nothing says what this one was made from.
    let png = folder.png(DETAILED, "photo.png");
    let photo = scans.join("photo.jxl");
    tool(
        "cjxl",
        &["--quiet", "-d", "0", png.to_str().unwrap()],
        &photo,
    );
    trashing("--images jxl");
    assert!(is_lossy("photo.jxl"));
    assert!(!is_lossy("scan.jxl"));

    fs::remove_file(scans.join("slide.jxl")).unwrap();
    fs::copy(scans.join("scan.jxl"), scans.join("sketch.jxl")).unwrap();
    trashing("--images jxl-lossless --tiffs-and-bmps jxl");
    for name in ["logo.jxl", "scan.jxl", "sketch.jxl"] {
        assert!(is_lossy(name), "{name}");
    }
    fs::copy(deleted.join("scan.jxl"), scans.join("scan.jxl")).unwrap();
    trashing("--images jxl-lossless --tiffs-and-bmps webp");
    assert_eq!(
        names(&scans),
        ["logo.jxl", "photo.jxl", "scan.webp", "sketch.jxl"]
    );
}

/// Damages each result once it has been read back, without changing its size.
struct DamagesAfterChecking;

impl Exec for DamagesAfterChecking {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let result = command
            .get_args()
            .map(PathBuf::from)
            .find(|arg| command.get_program() == "djxl" && arg.is_file());
        let ending = Installed::default().run(command, on_output)?;
        if let Some(result) = result {
            blank(&result);
        }
        Ok(ending)
    }
}

#[test]
fn an_original_is_not_deleted_if_it_or_its_result_changed_without_a_new_date() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "photo.png");
    let original = fs::read(&photo).unwrap();

    for choices in [DELETE, KEEP] {
        run_choosing(choices, &DamagesAfterChecking, &Absent, &photo).unwrap();

        assert_eq!(names(folder.0.path()), ["photo.png"]);
        assert_eq!(fs::read(&photo).unwrap(), original);
    }

    let edit = MeanwhileOnce::new(|| blank(&photo));
    run_choosing(DELETE, &edit, &Absent, &photo).unwrap();

    assert_eq!(fs::read(&photo).unwrap(), vec![0; original.len()]);
}

#[test]
fn an_edited_result_is_not_deleted_with_its_work_folder() {
    use Place::{Final, WorkFolder};

    for at in [[Final, WorkFolder], [WorkFolder, WorkFolder]] {
        let crashed = Crashed::leaving(Folder::new(), "photo.jpg", at);
        fs::write(&crashed.waiting[RESULT], "an edit").unwrap();

        let ended = crashed.next_run();

        assert_eq!(ended.status.code(), Some(3), "{at:?}: {ended:?}");
        let original = fs::read(&crashed.places[ORIGINAL]).unwrap();
        assert_eq!(original, crashed.contents[ORIGINAL]);
        assert_eq!(fs::read(&crashed.waiting[RESULT]).unwrap(), b"an edit");
    }
}

#[test]
fn a_repair_waits_until_what_it_moved_is_on_the_disk() {
    use Place::{Nowhere, WorkFolder};

    const NOT_READABLE: u32 = 0o300;
    let crashed = Crashed::leaving(Folder::new(), "photo.jpg", [Nowhere, WorkFolder]);
    let holiday = crashed.folder.path("Holiday");
    let set_mode = |mode| fs::set_permissions(&holiday, Permissions::from_mode(mode)).unwrap();

    // A folder has to be opened to be flushed.
    set_mode(NOT_READABLE);
    let codes = [(); 2].map(|()| crashed.next_run().status.code());
    set_mode(0o700);

    assert_eq!(codes, [Some(3); 2]);
    let ended = crashed.next_run();
    assert_eq!(ended.status.code(), Some(0), "{ended:?}");
    crashed.assert_only_survivor(RESULT, "photo.jpg");
}

fn checked(result: &Path) -> Checked {
    let size = Dimensions {
        height: 1,
        width: 1,
    };
    let facts = Facts {
        animations: None,
        attributes_copied: Ok(()),
        colours: Likeness::Same,
        encoding_failure: None,
        has_added_xmp: true,
        original_dimensions: size,
        original_is_complete: true,
        original_is_unchanged: true,
        orientation: Likeness::Same,
        pixels: Likeness::Same,
        restored_jpeg: Likeness::Same,
        result_checksum: checksum(result).unwrap(),
        result_dimensions: Ok(Some(size)),
    };
    let size = fs::metadata(result).unwrap().len();
    Candidate::new(result, size, 100, Efficiency::Ordinary)
        .unwrap()
        .check(facts)
        .unwrap()
}

#[test]
fn an_original_about_to_be_deleted_stays_if_its_result_will_not_go_in_or_it_was_edited() {
    let folder = Folder::new();
    let root = fs::canonicalize(folder.0.path()).unwrap();
    let original = root.join("photo.jpg");

    for (last_version, destination) in [("original", "gone/photo.jxl"), ("edit", "photo.jxl")] {
        fs::write(&original, "original").unwrap();
        let opened = Opened::new(&original).unwrap();
        let work_folder = WorkFolder::open(&root, &root).unwrap();
        let unfinished = work_folder.create_unfinished().unwrap();
        fs::write(unfinished.path(), "result").unwrap();
        let checked = checked(unfinished.path());
        let original_checksum = opened.checksum().unwrap();
        if last_version == "edit" {
            fs::write(&original, last_version).unwrap();
        }

        let replaced = replace(
            &Removal::<Absent>::Delete,
            &checked,
            unfinished,
            opened,
            original_checksum,
            &root.join(destination),
        );
        drop(work_folder);

        assert_eq!(fs::read(&original).unwrap(), last_version.as_bytes());
        if last_version == "original" {
            assert!(replaced.is_err());
            assert_eq!(names(folder.0.path()), ["photo.jpg"]);
            continue;
        }
        // The edit may have been cut short, so the result could be the only whole copy.
        let Err(ReplaceError::Displaced(Displaced::Edited { result, .. })) = replaced else {
            panic!("{replaced:?}");
        };
        assert_eq!(fs::read(result).unwrap(), b"result");
    }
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
            [
                Event::Found(_),
                Event::Planned { .. },
                Event::Started { .. },
                Event::Ended {
                    outcome: Outcome::Failed(Failure::NotReplaced(ReplaceError::NotTrashed(_))),
                    ..
                },
                Event::Finished(_),
            ]
        ),
        "{events:?}"
    );
    assert_eq!(contents(&folder.path("Holiday")), before);
    assert!(!folder.path("Holiday/.converto").exists());
}

/// Puts another file in an original's place, but only while `cjxl` runs.
struct SwapsWhileEncoding {
    other: PathBuf,
    photo: PathBuf,
}

impl SwapsWhileEncoding {
    fn swap(&self) {
        let backup = self.photo.with_extension("backup");
        for (from, to) in [
            (&self.photo, &backup),
            (&self.other, &self.photo),
            (&backup, &self.other),
        ] {
            fs::rename(from, to).unwrap();
        }
    }
}

impl Exec for SwapsWhileEncoding {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let is_encoding = command.get_args().any(|arg| arg == self.photo);
        if !is_encoding {
            return Installed::default().run(command, on_output);
        }
        self.swap();
        let ending = Installed::default().run(command, on_output);
        self.swap();
        ending
    }
}

#[test]
fn a_photo_stays_if_another_had_its_place_while_it_was_encoded() {
    let folder = Folder::new();
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let photo = fs::canonicalize(folder.png(DETAILED, "Holiday/photo.png")).unwrap();
    let other = folder.png("mandelbrot=size=320x240:start_scale=0.2", "other.png");
    let before = fs::read(&photo).unwrap();
    let swaps = SwapsWhileEncoding {
        other,
        photo: photo.clone(),
    };

    let summary = summary(run_with(&swaps, &trash, &photo).unwrap());

    assert!(
        summary.contains("it changed while it was being converted"),
        "{summary}"
    );
    assert_eq!(names(&folder.path("Trash")), [""; 0]);
    assert_eq!(names(&folder.path("Holiday")), ["photo.png"]);
    assert_eq!(fs::read(&photo).unwrap(), before);
}

/// Does something else while the questions are open.
struct ChoosesAfter<F> {
    choices: Choices,
    meanwhile: F,
}

impl<F: Fn()> Choose for ChoosesAfter<F> {
    fn flags(&self) -> Flags {
        self.choices.flags()
    }

    fn choose(&mut self, offer: &Offer) -> Result<Option<Choices>, RunError> {
        (self.meanwhile)();
        self.choices.choose(offer)
    }
}

#[test]
fn a_folder_that_was_replaced_during_the_questions_loses_nothing() {
    for is_link in [false, true] {
        let folder = Folder::new();
        let trash = StandIn::new(folder.path("Trash"), |_| {});
        let photo = folder.png(DETAILED, "Holiday/June/photo.png");
        let copy = folder.path("Elsewhere/photo.png");
        fs::create_dir(folder.path("Elsewhere")).unwrap();
        fs::copy(&photo, &copy).unwrap();
        let written = fs::File::options().write(true).open(&copy).unwrap();
        let modified = fs::metadata(&photo).unwrap().modified().unwrap();
        written.set_modified(modified).unwrap();
        let june = folder.path("Holiday/June");
        let replace = || {
            fs::rename(&june, folder.path("July")).unwrap();
            if is_link {
                symlink(folder.path("Elsewhere"), &june).unwrap();
            } else {
                fs::rename(folder.path("Elsewhere"), &june).unwrap();
            }
        };

        let holiday = folder.path("Holiday");
        let choose = ChoosesAfter {
            choices: parse(TRASH, &holiday),
            meanwhile: replace,
        };

        let events = run_asking(choose, &Installed::default(), &trash, &holiday);

        let summary = summary(events.unwrap());
        assert!(
            summary.contains("it changed while it was being converted"),
            "{is_link}: {summary}"
        );
        assert_eq!(names(&folder.path("Trash")), [""; 0], "{is_link}");
        assert_eq!(names(&june), ["photo.png"], "{is_link}");
    }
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

    for (original, reason) in [
        // It's noticed sooner, because linking to a file changes it in the same way as moving it.
        (&photo, "it changed while it was being converted"),
        (&video, "it gained a hard link"),
    ] {
        let other = original.with_file_name("other");
        let link = MeanwhileOnce::new(|| fs::hard_link(original, &other).unwrap());

        let linked = summary(run_with(&link, &trash, original).unwrap());

        assert!(linked.contains(reason), "{linked}");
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
fn an_original_stays_if_a_link_takes_the_place_of_its_folder_as_it_is_converted() {
    let h264: Vec<_> = H264.split(' ').collect();

    for name in ["photo.png", "video.mov"] {
        let folder = Folder::new();
        let trash = StandIn::new(folder.path("Trash"), |_| {});
        folder.png(DETAILED, "Holiday/June/photo.png");
        folder.generate(CLIP, &h264, "Holiday/June/video.mov");
        let june = folder.path("Holiday/June");
        let library = folder.path("Photos.photoslibrary");
        let replace = MeanwhileOnce::new(|| {
            fs::rename(&june, &library).unwrap();
            symlink(&library, &june).unwrap();
        });

        let summary = summary(run_with(&replace, &trash, &june.join(name)).unwrap());

        assert!(
            summary.contains("it changed while it was being converted"),
            "{summary}"
        );
        assert_eq!(names(&folder.path("Trash")), [""; 0], "{name}");
        assert_eq!(names(&library), ["photo.png", "video.mov"], "{name}");
    }
}

#[test]
fn an_original_stays_if_the_other_half_of_its_live_photo_arrives_as_it_is_converted() {
    let folder = Folder::new();
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let photo = folder.png(DETAILED, "Holiday/IMG_1.png");
    let video = live_photo_video(&folder, "Holiday/IMG_2.mov", Some(IDENTIFIER));
    let half = live_photo_video(&folder, "half.mov", Some(IDENTIFIER));
    let ordinary = live_photo_video(&folder, "ordinary.mov", None);

    for originals_are_deleted in [false, true] {
        // The first look finds an ordinary video here, and then the half takes its place.
        fs::copy(&ordinary, photo.with_extension("mov")).unwrap();

        for (original, other, extension) in [
            (&photo, &half, "mov"),
            (&photo, &half, "qt"),
            (&video, &photo, "png"),
        ] {
            let arrived = original.with_extension(extension);
            let arrive = MeanwhileOnce::new(|| {
                fs::copy(other, &arrived).unwrap();
            });

            let events = if originals_are_deleted {
                run_choosing(DELETE, &arrive, &Absent, original)
            } else {
                run_with(&arrive, &trash, original)
            };

            let left_alone = summary(events.unwrap());
            assert!(left_alone.contains("half of a Live Photo"), "{left_alone}");
            assert!(original.exists());
            fs::remove_file(arrived).unwrap();
        }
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
            [
                Event::Found(_),
                Event::Planned { .. },
                Event::Started { .. },
                Event::Ended {
                    outcome: Outcome::Failed(Failure::NotReplaced(ReplaceError::ResultNotMoved(_))),
                    ..
                },
                Event::Finished(_),
            ]
        ),
        "{events:?}"
    );
    assert_eq!(fs::read(&photo).unwrap(), original);
    assert_eq!(fs::read(&taken).unwrap(), b"someone else's");
    assert_eq!(names(&folder.path("Holiday")), ["photo.jxl", "photo.png"]);
    assert_eq!(names(&trash.folder), [""; 0]);

    fs::remove_file(&taken).unwrap();
    let damages_the_result = StandIn::new(folder.path("Trash"), |_| {
        let left = contents(&folder.path("Holiday/.converto"));
        blank(&left.iter().find(|(path, _)| decodes(path)).unwrap().0);
    });

    let events = run_with(&Installed::default(), &damages_the_result, &photo).unwrap();

    assert_eq!(fs::read(&photo).unwrap(), original);
    // It could have someone's edits by now.
    let left_there = summary(events);
    assert!(left_there.contains(taken.to_str().unwrap()), "{left_there}");
    assert!(taken.exists());
}

/// Gives where the original and the result of a failed file are now.
fn displaced(events: &[Event]) -> (PathBuf, PathBuf) {
    events
        .iter()
        .find_map(|event| match event {
            Event::Ended {
                outcome:
                    Outcome::Failed(Failure::NotReplaced(ReplaceError::Displaced(
                        Displaced::NotPutBack {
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
        assert!(!summary.contains("left as they were"), "{summary}");
        assert!(!summary.contains("then empty the Trash"), "{summary}");
        let warns = summary.contains("take out any originals of the files that failed");
        assert_eq!(warns, summary.contains("1  converted"), "{summary}");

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
    let left: Vec<_> = contents(work_folder)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let [record, result] = left.as_slice() else {
        panic!("{left:?}");
    };
    assert!(record.ends_with("record"));
    assert!(decodes(result));
    result.clone()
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
    // The edit may have been cut short, so the result could be the only whole copy.
    only_result(&folder.path("Holiday/.converto"));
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
    let name = "trash::a_result_that_cannot_have_its_originals_acl_comes_back_out_and_neither_copy_is_lost";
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

        let printed = read(
            Command::new("sandbox-exec")
                .args(["-p", &refused])
                .arg(env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(ACL_REFUSED_FOR, &photo),
        );

        assert!(printed.contains("photo.png failed"), "{printed}");
        assert!(!result.exists());
        if !is_taken {
            assert_eq!(fs::read(&photo).unwrap(), original);
            assert_eq!(names(folder.0.path()), ["photo.png"]);
            continue;
        }
        assert_eq!(fs::read(folder.path("Trash/photo.png")).unwrap(), original);
        let result = only_result(&photo.with_file_name(".converto"));
        assert!(printed.contains(result.to_str().unwrap()));
    }
}

#[test]
fn the_trash_is_not_to_be_emptied_if_the_folder_was_replaced_after_its_last_file() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/photo.png");
    let holiday = folder.path("Holiday");
    let trash = StandIn::new(folder.path("Trash"), |_| {});

    let events = run_with(&Installed::default(), &trash, &holiday).unwrap();
    fs::rename(&holiday, folder.path("Trash/Holiday")).unwrap();
    fs::create_dir(&holiday).unwrap();

    let summary = summary(events);
    assert!(summary.contains("Don't empty the Trash until"), "{summary}");
}

#[test]
fn a_disk_lost_during_a_replacement_stops_the_run_which_says_where_both_copies_are() {
    for target in ["Holiday", "Holiday/photo.png"] {
        let folder = Folder::new();
        let original = fs::read(folder.png(DETAILED, "Disk/Holiday/photo.png")).unwrap();
        let disk = folder.path("Disk");
        let elsewhere = folder.path("Elsewhere");
        let trash = StandIn::new(disk.join("Trash"), |_| {
            fs::rename(&disk, &elsewhere).unwrap();
            // The disk under it can have the same folders and files.
            tool("cp", &["-pR", elsewhere.to_str().unwrap()], &disk);
        });
        let commands = Installed::default();

        let events = run_with(&commands, &trash, &disk.join(target)).unwrap();

        assert_eq!(
            commands.interruption(),
            Some(Interruption::Lost(Watched::Target))
        );
        assert_eq!(names(&disk), names(&elsewhere));
        let (trashed, result) = displaced(&events);
        let summary = summary(events);
        for copy in [&result, &trashed] {
            assert!(summary.contains(copy.to_str().unwrap()), "{summary}");
        }
        assert!(summary.contains("disappeared"), "{summary}");

        fs::remove_dir_all(&disk).unwrap();
        fs::rename(&elsewhere, &disk).unwrap();
        assert_eq!(fs::read(&trashed).unwrap(), original);
        assert!(decodes(&result));
        run_with(&Installed::default(), &trash, &disk.join(target)).unwrap();
        assert_eq!(names(&disk), ["Holiday/photo.jxl", "Trash/photo.png"]);
    }
}

/// Moves a folder away, as if its disk had gone, and then reports a failure.
struct LosesDisk {
    disk: PathBuf,
    elsewhere: PathBuf,
}

impl Trash for LosesDisk {
    fn is_available(&self, _: &Path) -> bool {
        true
    }

    fn put(&self, _: &Opened) -> io::Result<PathBuf> {
        fs::rename(&self.disk, &self.elsewhere)?;
        Err(ErrorKind::NotFound.into())
    }
}

#[test]
fn an_original_may_still_be_in_its_place_if_its_disk_went_before_it_moved() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let trash = LosesDisk {
        disk: folder.path("Holiday"),
        elsewhere: folder.path("Elsewhere"),
    };

    let events = run_with(&Installed::default(), &trash, &photo).unwrap();

    assert!(folder.path("Elsewhere/photo.png").exists());
    let summary = summary(events);
    assert!(summary.contains(photo.to_str().unwrap()), "{summary}");
}

/// Moves a folder away, as if its disk had gone, once an original is back in it.
struct LosesDiskAfterPuttingBack {
    disk: PathBuf,
    elsewhere: PathBuf,
    trashed: PathBuf,
}

impl Trash for LosesDiskAfterPuttingBack {
    fn is_available(&self, _: &Path) -> bool {
        true
    }

    fn put(&self, original: &Opened) -> io::Result<PathBuf> {
        fs::rename(original.path(), &self.trashed)?;
        // Its result can't go there now.
        fs::write(original.path().with_extension("jxl"), "someone else's")?;
        Ok(self.trashed.clone())
    }

    fn put_back(&self, trashed: &Path, original: &Path) -> io::Result<()> {
        fs::rename(trashed, original)?;
        fs::rename(&self.disk, &self.elsewhere)
    }
}

#[test]
fn an_original_may_be_in_its_place_again_if_its_disk_went_after_it_was_put_back() {
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/photo.png");
    let trash = LosesDiskAfterPuttingBack {
        disk: folder.path("Holiday"),
        elsewhere: folder.path("Elsewhere"),
        trashed: folder.path("trashed.png"),
    };

    let events = run_with(&Installed::default(), &trash, &photo).unwrap();

    assert!(folder.path("Elsewhere/photo.png").exists());
    let summary = summary(events);
    for place in [&photo, &trash.trashed] {
        assert!(summary.contains(place.to_str().unwrap()), "{summary}");
    }
}

/// Moves a folder away just before the first repair, and puts a copy of it in its place, as the
/// disk under it could have.
struct LosesDiskBeforeRepair {
    disk: PathBuf,
    elsewhere: PathBuf,
}

impl Exec for LosesDiskBeforeRepair {
    fn run(&self, _: Command, _: &mut dyn FnMut(&[u8]) -> ControlFlow<()>) -> io::Result<Ending> {
        unreachable!("a repair runs no commands")
    }

    fn interruption(&self) -> Option<Interruption> {
        if !self.elsewhere.exists() {
            fs::rename(&self.disk, &self.elsewhere).unwrap();
            tool("cp", &["-pR", self.elsewhere.to_str().unwrap()], &self.disk);
        }
        None
    }
}

#[test]
fn a_disk_lost_before_a_repair_is_repaired_once_it_is_back_and_no_other_is_touched() {
    use Place::{Nowhere, WorkFolder};

    for at in [[WorkFolder, WorkFolder], [Nowhere, WorkFolder]] {
        let crashed = Crashed::leaving(Folder::new(), "photo.jpg", at);
        let holiday = crashed.folder.path("Holiday");
        let elsewhere = crashed.folder.path("Elsewhere");
        let left = names(&holiday);
        let exec = LosesDiskBeforeRepair {
            disk: holiday.clone(),
            elsewhere: elsewhere.clone(),
        };

        let mut repairs = Vec::new();
        repair_left_in(&exec, &holiday, &[&holiday], |repair| repairs.push(repair)).unwrap();

        let slot = crashed.waiting[RESULT].parent().unwrap();
        assert!(
            matches!(repairs.as_slice(), [Repair::NotMade { kept, .. }] if kept == &[slot]),
            "{repairs:?}"
        );
        let untouched = names(&holiday);
        assert!(left.iter().all(|name| untouched.contains(name)));

        fs::remove_dir_all(&holiday).unwrap();
        fs::rename(&elsewhere, &holiday).unwrap();
        let ended = crashed.next_run();
        crashed.assert_only_survivor(RESULT, &format!("{at:?}: {ended:?}"));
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

/// Starts other runs before the first command of its own run, which checks a tool.
struct StartsOthers<'a> {
    outputs: OnceLock<Vec<Output>>,
    targets: &'a [&'a Path],
}

impl Exec for StartsOthers<'_> {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        self.outputs.get_or_init(|| {
            let others = self.targets.iter();
            others
                .map(|target| output(converto(target, KEEP)))
                .collect()
        });
        Installed::default().run(command, on_output)
    }
}

#[test]
fn a_second_run_is_refused_only_if_its_folder_is_the_same_or_above_or_below_whatever_it_chose() {
    let folder = Folder::new();
    let one = folder.png(DETAILED, "Holidays/Spain/one.png");
    let other = folder.png(DETAILED, "Holidays/Spain/other.png");
    let june = folder.png(DETAILED, "Holidays/Spain/June/beach.png");
    let [holidays, spain, italy] =
        ["Holidays", "Holidays/Spain", "Holidays/Italy"].map(|path| folder.path(path));
    fs::create_dir(&italy).unwrap();
    let trash = StandIn::new(folder.path("Trash"), |_| {});
    let exec = StartsOthers {
        outputs: OnceLock::new(),
        targets: &[&italy, &holidays, &spain, &other, june.parent().unwrap()],
    };

    run_with(&exec, &trash, &one).unwrap();

    let outputs = exec.outputs.into_inner().unwrap();
    let (elsewhere, overlapping) = outputs.split_first().unwrap();
    assert_eq!(elsewhere.status.code(), Some(0), "{elsewhere:?}");
    for second in overlapping {
        assert_eq!(second.status.code(), Some(1), "{second:?}");
        assert!(text(&second.stderr).contains("another run is using"));
    }
    assert_eq!(
        names(folder.0.path()),
        [
            "Holidays/Spain/June/beach.png",
            "Holidays/Spain/one.jxl",
            "Holidays/Spain/other.png",
            "Trash/one.png",
        ]
    );
}

#[test]
fn nothing_is_encoded_if_the_target_cannot_be_written_to_or_has_no_trash() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/photo.png");
    let holiday = folder.path("Holiday");
    let before = contents(&holiday);
    let trash = StandIn::new(folder.path("Trash"), |_| {});

    fs::set_permissions(&holiday, Permissions::from_mode(0o555)).unwrap();
    let not_writable = [
        run_with(&Installed::default(), &trash, &holiday).unwrap_err(),
        run_choosing(DELETE, &Installed::default(), &Absent, &holiday).unwrap_err(),
    ];
    fs::set_permissions(&holiday, Permissions::from_mode(0o755)).unwrap();
    let no_trash = run_with(&Installed::default(), &Absent, &holiday).unwrap_err();

    for error in not_writable {
        assert!(
            matches!(
                &error,
                RunError::WorkFolder(WorkFolderError::NotWritable { .. })
            ),
            "{error}"
        );
    }
    assert!(matches!(&no_trash, RunError::NoTrash(_)), "{no_trash}");
    assert_eq!(contents(&holiday), before);
}

#[cfg(target_os = "macos")]
#[test]
fn originals_on_another_disk_go_to_its_own_trash_and_a_locked_one_stays_put() {
    let folder = Folder::new();
    let stick = folder.path("Stick");
    let _disk = Disk::mount("APFS", &folder.path("stick.dmg"), &stick);
    let beach = fs::read(folder.png(DETAILED, "Stick/Holiday/beach.png")).unwrap();
    let locked = folder.png(DETAILED, "Stick/Holiday/locked.png");
    tool("chflags", &["uchg"], &locked);
    let holiday = folder.path("Stick/Holiday");

    let previewed = output(converto(&holiday, &format!("{TRASH} --dry-run")));

    assert_eq!(previewed.status.code(), Some(0), "{previewed:?}");
    // macOS creates it as soon as it's asked whether the disk has a Trash.
    assert!(!stick.join(".Trashes").exists());

    let ended = output(converto(&holiday, TRASH));

    assert_eq!(ended.status.code(), Some(3), "{ended:?}");
    assert_eq!(names(&holiday), ["beach.jxl", "locked.png"], "{ended:?}");
    let user = fs::metadata(&holiday).unwrap().uid();
    let trashed = stick.join(format!(".Trashes/{user}/beach.png"));
    assert_eq!(fs::read(trashed).unwrap(), beach);
    let summary = text(&ended.stdout);
    assert!(summary.contains("  locked.png: it couldn't be moved to the Trash"));
    assert!(
        summary.contains("then empty the Trash to free"),
        "{summary}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn runs_that_trash_files_with_the_same_name_at_once_overwrite_none_in_the_trash() {
    use std::sync::Arc;

    use converto::replace::SystemTrash;

    const FILES: usize = 100;
    const ORIGINALS_IN: &str = "CONVERTO_TEST_ORIGINALS_IN";
    const RUNS: usize = 4;

    let name =
        "trash::runs_that_trash_files_with_the_same_name_at_once_overwrite_none_in_the_trash";
    if let Some(originals) = env::var_os(ORIGINALS_IN) {
        for folder in fs::read_dir(fs::canonicalize(originals).unwrap()).unwrap() {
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
    let _disk = Disk::mount("APFS", &folder.path("stick.dmg"), &stick);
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
fn a_disk_with_no_trash_is_refused_unless_its_originals_can_be_deleted() {
    // exFAT can't refuse to overwrite a file.
    for format in ["APFS", "ExFAT"] {
        let folder = Folder::new();
        let stick = folder.path("Stick");
        let _disk = Disk::mount(format, &folder.path("stick.dmg"), &stick);
        // Where macOS would create the disk's Trash.
        fs::write(stick.join(".Trashes"), "").unwrap();
        folder.png(DETAILED, "Stick/Holiday/beach.png");
        let holiday = stick.join("Holiday");

        for choices in [&format!("{TRASH} --dry-run"), TRASH] {
            let refused = output(converto(&holiday, choices));

            assert_eq!(refused.status.code(), Some(2), "{refused:?}");
            assert!(text(&refused.stderr).contains("has no Trash"));
            assert!(holiday.join("beach.png").exists());
        }

        let deleted = output(converto(&holiday, DELETE));

        assert_eq!(deleted.status.code(), Some(0), "{format}: {deleted:?}");
        assert!(!holiday.join("beach.png").exists());
        assert!(!holiday.join(".converto").exists());
        assert!(decodes(&holiday.join("beach.jxl")));
    }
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
    read(Command::new("date").args(["--date", date]));
    assert_eq!(names(&trash).len(), 3);

    // The name of its description is longer than its own.
    let photo = folder.png(DETAILED, &format!("Holiday/{}.png", "é".repeat(125)));
    let mut command = converto(&photo, TRASH);
    command.env("XDG_DATA_HOME", &data_home);
    let ended = output(command);

    assert_eq!(ended.status.code(), Some(0), "{ended:?}");
    let shorter = format!("files/{}.png", "é".repeat(120));
    assert_eq!(fs::read(trash.join(shorter)).unwrap(), original);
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

    let mut command = converto(&photo, DELETE);
    command.env("XDG_DATA_HOME", data_home.path());
    let deleted = output(command);

    assert_eq!(deleted.status.code(), Some(0), "{deleted:?}");
    assert_eq!(names(folder.0.path()), ["photo.jxl"]);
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

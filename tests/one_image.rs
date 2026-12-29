use std::fs::{self, FileTimes, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use clap::Parser;
use converto::check::FailedCheck;
use converto::cli::Cli;
use converto::convert::{Failure, Outcome};
use converto::exec::{Ending, Exec, Installed};
use converto::run::{Event, RunError};
use tempfile::TempDir;

const CHOICES: [&str; 8] = [
    "--only",
    "images",
    "--images",
    "jxl",
    "--originals",
    "keep",
    "--mode",
    "fast",
];

/// A picture that shrinks most when it's encoded as lossy.
const DETAILED: &str = "mandelbrot=size=320x240:start_scale=0.3";
/// A picture that shrinks most when it's encoded as lossless.
const FLAT: &str = "testsrc2=size=320x240";

struct Folder(TempDir);

impl Folder {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn generate(&self, picture: &str, encoder_args: &[&str], name: &str) -> PathBuf {
        let path = self.path(name);
        let mut args = vec!["-v", "error", "-f", "lavfi", "-i", picture];
        args.extend(encoder_args);
        tool("ffmpeg", &args, &path);
        path
    }

    fn png(&self, picture: &str, name: &str) -> PathBuf {
        self.generate(
            picture,
            &["-frames:v", "1", "-c:v", "png", "-f", "image2"],
            name,
        )
    }

    fn jpeg(&self, quality: &str, name: &str) -> PathBuf {
        let args = [
            "-frames:v",
            "1",
            "-c:v",
            "mjpeg",
            "-q:v",
            quality,
            "-f",
            "image2",
        ];
        self.generate(DETAILED, &args, name)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.0.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn tool(name: &str, args: &[&str], last: &Path) {
    let output = Command::new(name)
        .args(args)
        .arg(last)
        .output()
        .unwrap_or_else(|error| panic!("{name} did not start: {error}"));
    assert!(
        output.status.success(),
        "{name} {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn converto(target: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_converto"))
        .arg(target)
        .args(CHOICES)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> &str {
    str::from_utf8(bytes).unwrap()
}

/// Reads the size from the header of a decoded PPM.
fn displayed_size(result: &Path) -> String {
    let decoded = result.with_extension("ppm");
    tool("djxl", &["--quiet", result.to_str().unwrap()], &decoded);
    let bytes = fs::read(&decoded).unwrap();
    fs::remove_file(decoded).unwrap();
    let size = bytes.split(|&byte| byte == b'\n').nth(1).unwrap();
    text(size).to_owned()
}

fn insert_after_start(jpeg: &Path, segment: &[u8]) {
    let mut bytes = fs::read(jpeg).unwrap();
    bytes.splice(2..2, segment.iter().copied());
    fs::write(jpeg, bytes).unwrap();
}

fn cut_short(path: &Path) {
    let bytes = fs::read(path).unwrap();
    fs::write(path, &bytes[..bytes.len() * 9 / 10]).unwrap();
}

#[test]
fn an_image_becomes_the_smaller_of_lossy_and_lossless_beside_an_untouched_original() {
    let folder = Folder::new();
    let originals = [
        (folder.png(DETAILED, "detailed.png"), "-j 0"),
        (folder.png(FLAT, "flat.png"), "-j 0"),
        (folder.jpeg("2", "photo.jpg"), "-j 1"),
    ];

    for (original, lossless_flag) in originals {
        let before = fs::read(&original).unwrap();
        let output = converto(&original);
        assert_eq!(output.status.code(), Some(0), "{output:?}");

        let stem = original.file_stem().unwrap().to_str().unwrap();
        let result = folder.path(&format!("{stem} (converted).jxl"));
        assert_eq!(displayed_size(&result), "320 240");
        assert_eq!(fs::read(&original).unwrap(), before);
        assert!(text(&output.stdout).contains(&format!("{stem} (converted).jxl")));
        assert_eq!(text(&output.stderr), "");

        let encoded_size = |settings: &str| {
            let encoded = folder.path("expected.jxl");
            let args: Vec<_> = settings
                .split(' ')
                .chain(["--quiet", original.to_str().unwrap()])
                .collect();
            tool("cjxl", &args, &encoded);
            fs::metadata(encoded).unwrap().len()
        };
        let lossy = encoded_size("-j 0 -q 90 -e 4");
        let lossless = encoded_size(&format!("{lossless_flag} -d 0 -e 7"));
        assert_eq!(fs::metadata(result).unwrap().len(), lossy.min(lossless));
    }
    assert!(!folder.path(".converto").exists());
}

#[test]
fn a_jpeg_that_cannot_be_encoded_as_lossy_is_repacked_exactly() {
    let folder = Folder::new();
    let original = folder.jpeg("16", "photo.jpg");
    // `cjxl` 0.13 refuses this start. 0.11 accepts it, but at this quality the repack is smaller.
    insert_after_start(&original, b"\xFF\xFE\x00\x05abc");

    assert_eq!(converto(&original).status.code(), Some(0));

    let restored = folder.path("restored.jpg");
    let result = folder.path("photo (converted).jxl");
    tool("djxl", &["--quiet", result.to_str().unwrap()], &restored);
    assert_eq!(fs::read(restored).unwrap(), fs::read(original).unwrap());
}

#[test]
fn a_rotated_jpeg_converts_the_right_way_up() {
    let folder = Folder::new();
    let original = folder.jpeg("2", "photo.jpg");
    insert_after_start(
        &original,
        b"\xFF\xE1\x00\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0",
    );

    let output = converto(&original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let result = folder.path("photo (converted).jxl");
    assert_eq!(displayed_size(&result), "240 320");
}

#[test]
fn contents_decide_the_type_whatever_the_extension() {
    let folder = Folder::new();
    folder.jpeg("2", "mislabelled.png");
    folder.jpeg("2", "bare");

    for name in ["mislabelled.png", "bare"] {
        let output = converto(&folder.path(name));
        assert_eq!(output.status.code(), Some(0), "{output:?}");
    }

    assert_eq!(
        folder.names(),
        [
            "bare",
            "bare (converted).jxl",
            "mislabelled (converted).jxl",
            "mislabelled.png",
        ]
    );
}

#[test]
fn files_that_cannot_be_converted_are_skipped_with_a_reason() {
    let folder = Folder::new();
    folder.generate(
        "testsrc2=duration=1:rate=5:size=64x64",
        &["-f", "apng"],
        "animated.png",
    );
    fs::write(folder.path("notes.txt"), "not a picture").unwrap();
    folder.jpeg("2", "photo.bak");
    // Only the header is read, so changing its number of colours is enough.
    let cmyk = folder.jpeg("2", "print.jpg");
    let mut bytes = fs::read(&cmyk).unwrap();
    let frame = bytes
        .windows(2)
        .position(|marker| marker == [0xFF, 0xC0])
        .unwrap();
    bytes[frame + 9] = 4;
    fs::write(&cmyk, bytes).unwrap();
    let names = folder.names();

    for (name, reason) in [
        ("animated.png", "animated"),
        ("notes.txt", "kind of file"),
        ("photo.bak", "extension"),
        ("print.jpg", "CMYK"),
    ] {
        let output = converto(&folder.path(name));
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let summary = text(&output.stdout);
        assert!(summary.contains("skipped"), "{summary}");
        assert!(summary.contains(reason), "{summary}");
    }
    assert_eq!(folder.names(), names);
}

#[test]
fn a_result_that_saves_too_little_is_dropped_even_if_its_original_is_damaged() {
    let folder = Folder::new();
    let original = folder.generate(
        FLAT,
        &["-frames:v", "1", "-q:v", "31", "-update", "1"],
        "photo.jpg",
    );
    cut_short(&original);

    let output = converto(&original);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(text(&output.stdout).contains("wasn't enough smaller"));
    assert_eq!(folder.names(), ["photo.jpg"]);
}

#[test]
fn a_jpeg_cut_short_fails() {
    let folder = Folder::new();
    let original = folder.jpeg("2", "photo.jpg");
    cut_short(&original);

    let output = converto(&original);

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(text(&output.stdout).contains("the end of the picture is missing"));
    assert_eq!(folder.names(), ["photo.jpg"]);
}

#[test]
fn dates_permissions_and_extended_attributes_carry_over() {
    #[cfg(target_os = "macos")]
    const ATTRIBUTE: &str = "com.apple.metadata:_kMDItemUserTags";
    #[cfg(not(target_os = "macos"))]
    const ATTRIBUTE: &str = "user.comment";

    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    xattr::set(&original, ATTRIBUTE, b"holiday").unwrap();
    let day = Duration::from_hours(24);
    let times = FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + 9000 * day);
    #[cfg(target_os = "macos")]
    let times =
        std::os::macos::fs::FileTimesExt::set_created(times, SystemTime::UNIX_EPOCH + 8000 * day);
    let file = fs::File::options().write(true).open(&original).unwrap();
    file.set_times(times).unwrap();
    // Read-only, because copying has to work before the result becomes read-only too.
    fs::set_permissions(&original, Permissions::from_mode(0o440)).unwrap();

    assert_eq!(converto(&original).status.code(), Some(0));

    let result = folder.path("photo (converted).jxl");
    let before = fs::metadata(&original).unwrap();
    let after = fs::metadata(&result).unwrap();
    assert_eq!(after.permissions(), before.permissions());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    #[cfg(target_os = "macos")]
    assert_eq!(after.created().unwrap(), before.created().unwrap());
    let attribute = xattr::get(&result, ATTRIBUTE).unwrap();
    assert_eq!(attribute.as_deref(), Some(&b"holiday"[..]));
}

#[test]
fn a_folder_that_cannot_be_written_to_stops_the_run() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let work_folder = folder.path(".converto");
    let stops = |locked: &Path| {
        fs::set_permissions(locked, Permissions::from_mode(0o555)).unwrap();
        let output = converto(&original);
        fs::set_permissions(locked, Permissions::from_mode(0o755)).unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(text(&output.stderr).contains(".converto"));
        assert_eq!(text(&output.stdout), "");
    };

    stops(folder.0.path());
    fs::create_dir(&work_folder).unwrap();
    stops(folder.0.path());
    stops(&work_folder);
}

#[cfg(target_os = "macos")]
#[test]
fn an_acl_that_forbids_deleting_carries_over_and_leaves_nothing_behind() {
    const RULE: &str = "group:everyone deny delete,writeattr,writeextattr";
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let result = folder.path("photo (converted).jxl");
    tool("chmod", &["+a", RULE], &original);

    let output = converto(&original);

    let listing = Command::new("ls").arg("-le").arg(&result).output().unwrap();
    // Otherwise the temporary folder couldn't be deleted either.
    for file in [&original, &result] {
        let _ = Command::new("chmod").arg("-N").arg(file).status();
    }
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let listing = text(&listing.stdout);
    assert!(listing.contains(RULE), "{listing}");
    assert_eq!(folder.names(), ["photo (converted).jxl", "photo.png"]);
}

#[test]
fn a_result_is_not_shared_with_people_its_original_is_not_shared_with() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    fs::set_permissions(&original, Permissions::from_mode(0o640)).unwrap();
    share_new_files_in(folder.0.path());

    assert_eq!(converto(&original).status.code(), Some(0));

    assert!(!has_acl(&folder.path("photo (converted).jxl")));
}

#[cfg(target_os = "macos")]
fn has_acl(file: &Path) -> bool {
    let listing = Command::new("ls").arg("-le").arg(file).output().unwrap();
    text(&listing.stdout).lines().count() > 1
}

#[cfg(target_os = "linux")]
fn has_acl(file: &Path) -> bool {
    xattr::get(file, "system.posix_acl_access")
        .unwrap()
        .is_some()
}

#[cfg(target_os = "macos")]
fn share_new_files_in(folder: &Path) {
    let rule = "group:everyone allow read,file_inherit,directory_inherit";
    tool("chmod", &["+a", rule], folder);
}

/// Sets `u::rw-,u:12345:r--,g::r--,m::r--,o::---` as the folder's default ACL.
#[cfg(target_os = "linux")]
fn share_new_files_in(folder: &Path) {
    const NO_ID: u32 = u32::MAX;
    const VERSION: u32 = 2;
    let entries: [(u16, u16, u32); 5] = [
        (0x01, 6, NO_ID),
        (0x02, 4, 12345),
        (0x04, 4, NO_ID),
        (0x10, 4, NO_ID),
        (0x20, 0, NO_ID),
    ];
    let mut acl = VERSION.to_le_bytes().to_vec();
    for (tag, permissions, id) in entries {
        acl.extend(tag.to_le_bytes());
        acl.extend(permissions.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    xattr::set(folder, "system.posix_acl_default", &acl).unwrap();
}

#[test]
fn a_file_already_in_the_work_folder_is_left_there() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let stranger = folder.path(".converto/stranger");
    fs::create_dir(folder.path(".converto")).unwrap();
    fs::write(&stranger, "someone else's").unwrap();

    assert_eq!(converto(&original).status.code(), Some(0));

    assert_eq!(fs::read(stranger).unwrap(), b"someone else's");
    let left = fs::read_dir(folder.path(".converto")).unwrap().count();
    assert_eq!(left, 1);
}

#[test]
fn a_missing_flag_is_reported_before_the_target_is_read() {
    let output = Command::new(env!("CARGO_BIN_EXE_converto"))
        .args(["no-such-file.png", "--images", "jxl", "--mode", "fast"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert_eq!(text(&output.stdout), "");
    let errors = text(&output.stderr);
    assert!(errors.contains("--videos, --originals"), "{errors}");
}

#[test]
fn a_target_that_does_not_exist_is_a_mistake_in_the_command() {
    let output = converto(Path::new("no-such-file.png"));

    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("no-such-file.png doesn't exist"));
}

/// Runs the real tools, then does some damage after `cjxl` has written its result.
struct DamagedAfterEncoding<F>(F);

impl<F: Fn(&Path) + Sync> Exec for DamagedAfterEncoding<F> {
    fn run(&self, command: Command, on_output: &mut dyn FnMut(&[u8])) -> io::Result<Ending> {
        let result = command
            .get_args()
            .map(PathBuf::from)
            .find(|path| {
                path.parent()
                    .is_some_and(|folder| folder.ends_with(".converto"))
            })
            .filter(|_| command.get_program() == "cjxl");
        let ending = Installed.run(command, on_output)?;
        if let Some(result) = result {
            self.0(&result);
        }
        Ok(ending)
    }
}

/// Answers `--version` with a line in the form libjxl's `CodecConfigString` gives it.
struct Reports(&'static str);

impl Exec for Reports {
    fn run(&self, command: Command, on_output: &mut dyn FnMut(&[u8])) -> io::Result<Ending> {
        if command.get_args().any(|arg| arg == "--version") {
            on_output(self.0.as_bytes());
            return Ok(Ending::Finished);
        }
        Installed.run(command, on_output)
    }
}

struct NothingInstalled;

impl Exec for NothingInstalled {
    fn run(&self, _: Command, _: &mut dyn FnMut(&[u8])) -> io::Result<Ending> {
        Err(io::ErrorKind::NotFound.into())
    }
}

fn run_with(exec: &impl Exec, original: &Path) -> Result<Outcome, RunError> {
    let args = ["converto", original.to_str().unwrap()];
    let cli = Cli::try_parse_from(args.into_iter().chain(CHOICES)).unwrap();
    let (events, received) = mpsc::channel();
    converto::run::run(exec, &cli.target, cli.choices().unwrap(), &events)?;
    let Event::Ended { outcome, .. } = received.recv().unwrap();
    Ok(outcome)
}

#[test]
fn a_result_cut_short_by_a_tool_that_reports_success_fails() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");

    let outcome = run_with(&DamagedAfterEncoding(cut_short), &original).unwrap();

    assert!(
        matches!(
            outcome,
            Outcome::Failed(Failure::Check(FailedCheck::Unreadable(_)))
        ),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), ["photo.png"]);
}

#[test]
fn an_original_that_changes_while_it_is_converted_fails() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let edit = |_: &Path| {
        let mut bytes = fs::read(&original).unwrap();
        bytes.push(0);
        fs::write(&original, bytes).unwrap();
    };

    let outcome = run_with(&DamagedAfterEncoding(edit), &original).unwrap();

    assert!(
        matches!(
            outcome,
            Outcome::Failed(Failure::Check(FailedCheck::OriginalChanged))
        ),
        "{outcome:?}"
    );
    assert_eq!(folder.names(), ["photo.png"]);
}

#[test]
fn a_file_that_takes_the_results_name_is_not_overwritten() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");
    let taken = folder.path("photo (converted).jxl");
    let take = |_: &Path| fs::write(&taken, "someone else's").unwrap();

    let outcome = run_with(&DamagedAfterEncoding(take), &original).unwrap();

    assert!(
        matches!(outcome, Outcome::Failed(Failure::NotPutInPlace(_))),
        "{outcome:?}"
    );
    assert_eq!(fs::read(&taken).unwrap(), b"someone else's");

    let output = converto(&original);
    assert!(text(&output.stdout).contains("already there"));
    assert_eq!(fs::read(&taken).unwrap(), b"someone else's");
}

#[test]
fn a_missing_or_outdated_tool_stops_the_run() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");

    let missing = run_with(&NothingInstalled, &original).unwrap_err();
    let outdated = Reports("cjxl v0.7.0 [AVX2,SSE4,SSSE3,SSE2]\n");
    let outdated = run_with(&outdated, &original).unwrap_err();

    assert!(matches!(missing, RunError::Tool(_)), "{missing}");
    assert!(missing.to_string().contains("isn't installed"));
    assert!(matches!(outdated, RunError::Tool(_)), "{outdated}");
    let message = outdated.to_string();
    assert!(
        message.contains("0.7") && message.contains("0.11"),
        "{message}"
    );
    assert_eq!(folder.names(), ["photo.png"]);
}

#[test]
fn a_tool_whose_version_cannot_be_read_is_used() {
    let folder = Folder::new();
    let original = folder.png(DETAILED, "photo.png");

    let outcome = run_with(&Reports("cjxl [NEON]\n"), &original).unwrap();

    assert!(matches!(outcome, Outcome::Converted { .. }), "{outcome:?}");
}

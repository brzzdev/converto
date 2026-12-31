use std::io::{self, ErrorKind};
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::{env, fs, mem, thread};

use clap::Parser;
use converto::cli::{Cli, Conversation};
use converto::exec::{Exec, Installed};
use converto::memory::Memory;
use converto::replace::{Opened, Trash};
use converto::run::run;
use converto::terminal::text::Paint;
use converto::terminal::{Key, Keyboard, Press, release_on_panic};

use super::interruption::{encoders_held, gives_way, hold_encoders, wait_until};
use super::set_mode;
use crate::files::{DETAILED, Folder};
use crate::one_image::tiff;
use crate::screen::{CTRL_C, DOWN, ENTER, LEFT, Screen, UP};
use crate::tools::installed;
use crate::videos::{CLIP, H264};

const WIDE: u16 = 200;

fn converto(target: &Path, flags: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_converto"));
    command.arg(target).args(flags.split_whitespace());
    command
}

fn last_line_starting<'a>(text: &'a str, start: &str) -> &'a str {
    let mut lines = text.lines().rev();
    lines
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starts with {start:?}:\n{text}"))
}

/// Runs a command that converto printed.
fn pasted(command: &str) -> Command {
    let mut pasted = Command::new("sh");
    pasted.args(["-c", command]);
    let program = Path::new(env!("CARGO_BIN_EXE_converto")).parent().unwrap();
    let path = env::var("PATH").unwrap();
    pasted.env("PATH", format!("{}:{path}", program.display()));
    pasted
}

#[test]
fn the_answers_start_a_run_that_can_be_pasted_to_repeat_it_without_questions() {
    let folder = Folder::new();
    folder.png(DETAILED, "Tom's holiday/beach.png");
    let unconvertible = "-c:v libx264 -pix_fmt yuv444p";
    let unconvertible: Vec<_> = unconvertible.split(' ').collect();
    folder.generate(CLIP, &unconvertible, "Tom's holiday/party.mp4");
    let mut screen = Screen::start(converto(&folder.path("Tom's holiday"), ""), WIDE);

    screen.wait_for("● Images and videos");
    screen.press(ENTER);
    screen.wait_for("● JPEG XL");
    screen.press(ENTER);
    // Files must never reach the real Trash, so nothing else may be highlighted on Enter.
    screen.wait_for("● Move to the Trash");
    screen.press(DOWN);
    screen.wait_for("● Keep the originals");
    screen.press(ENTER);
    screen.wait_for("● Fast");
    screen.press(LEFT);
    screen.wait_for("● Keep the originals");
    screen.press(LEFT);
    screen.wait_for("● JPEG XL");
    screen.press(DOWN);
    screen.wait_for("● WebP");
    screen.wait_for("A rough estimate, from only one image");
    screen.press(ENTER);
    screen.wait_for("● Keep the originals");
    screen.press(ENTER);
    screen.wait_for("● Fast");
    screen.press(DOWN);
    screen.wait_for("● Gentle");
    screen.press(ENTER);

    assert!(screen.end().success(), "{}", screen.text());
    let text = screen.text();
    assert!(text.contains("◇  Found 1 image ("), "{text}");
    assert!(text.contains("◇  Image             WebP, saves"), "{text}");
    assert!(text.contains("◇  Originals         Keep\n"), "{text}");
    assert!(text.contains("◇  Mode              Gentle\n"), "{text}");
    assert!(text.contains("◆  The result is "), "{text}");
    assert!(text.contains("1  converted"), "{text}");
    assert!(folder.path("Tom's holiday/beach.png").exists());
    assert!(folder.path("Tom's holiday (converted)/beach.webp").exists());

    let pasted = pasted(last_line_starting(&text, "converto "));
    fs::remove_dir_all(folder.path("Tom's holiday (converted)")).unwrap();
    let mut screen = Screen::start(pasted, WIDE);

    assert!(screen.end().success(), "{}", screen.text());
    let text = screen.text();
    assert!(text.contains("◇  Originals         Keep\n"), "{text}");
    assert!(!text.contains("--originals"), "{text}");
    assert!(folder.path("Tom's holiday (converted)/beach.webp").exists());
}

#[test]
fn tiffs_and_bmps_are_asked_about_after_other_photos_and_a_pasted_command_repeats_both_answers() {
    let folder = Folder::new();
    folder.jpeg("2", "Holiday/beach.jpg");
    folder.tiff(tiff::RGB, "raw", "Holiday/scan.tif");
    folder.bmp("Holiday/logo.bmp");
    let results = folder.path("Holiday (converted)");
    let flags = "--originals keep --mode fast";
    let mut screen = Screen::start(converto(&folder.path("Holiday"), flags), WIDE);

    screen.wait_for("● JPEG XL");
    screen.press(DOWN);
    screen.wait_for("● WebP");
    screen.press(ENTER);
    screen.wait_for("Which format for TIFFs and BMPs?");
    screen.wait_for("● JPEG XL lossless");
    screen.wait_for("A rough estimate, from only a few images");
    screen.press(ENTER);

    assert!(screen.end().success(), "{}", screen.text());
    let text = screen.text();
    assert!(text.contains("◇  Image             WebP"), "{text}");
    let answer = "◇  TIFFs and BMPs    JPEG XL lossless, saves";
    assert!(text.contains(answer), "{text}");
    let names = ["beach.webp", "logo.jxl", "scan.jxl"];
    let contents_in = |folder: &Path| names.map(|name| fs::read(folder.join(name)).unwrap());
    let contents = contents_in(&results);

    fs::remove_dir_all(&results).unwrap();
    let mut screen = Screen::start(pasted(last_line_starting(&text, "converto ")), WIDE);

    assert!(screen.end().success(), "{}", screen.text());
    let text = screen.text();
    assert!(!text.contains("Which format"), "{text}");
    assert!(contents_in(&results) == contents, "{text}");

    let moved = folder.path("Results");
    fs::rename(&results, &moved).unwrap();
    let mut screen = Screen::start(converto(&moved, flags), WIDE);

    screen.wait_for("Which format for the lossless JPEG XLs that were made from TIFFs or BMPs?");
    screen.wait_for("● JPEG XL lossless");
    screen.press(ENTER);

    assert!(screen.end().success(), "{}", screen.text());
    let text = screen.text();
    assert!(!text.contains("TIFFs and BMPs"), "{text}");
    assert!(contents_in(&moved) == contents, "{text}");
}

#[test]
fn a_tiff_is_asked_about_even_if_another_photo_could_take_the_name_of_its_result() {
    let folder = Folder::new();
    folder.jpeg("2", "Holiday/beach.jpg");
    folder.tiff(tiff::RGB_16, "raw", "Holiday/beach.tif");
    fs::write(folder.path("Holiday/beach.tif.jxl"), "something else").unwrap();
    let flags = "--originals trash --dry-run";
    let mut screen = Screen::start(converto(&folder.path("Holiday"), flags), WIDE);

    screen.wait_for("● JPEG XL");
    screen.press(DOWN);
    screen.wait_for("● WebP");
    screen.press(ENTER);
    screen.wait_for("● JPEG XL lossless");
    screen.press(ENTER);

    assert!(screen.end().success(), "{}", screen.text());
    let text = screen.text();
    let command = last_line_starting(&text, "converto ");
    assert!(command.contains("--tiffs-and-bmps jxl-lossless"), "{text}");
}

#[test]
fn a_tiff_or_bmp_without_a_chosen_format_never_stops_a_run_that_lacks_a_tool_for_it() {
    let folder = Folder::new();
    folder.jpeg("2", "Holiday/beach.jpg");
    folder.tiff(tiff::RGB, "raw", "Holiday/scan.tif");
    folder.bmp("Holiday/logo.bmp");
    let results = folder.path("Holiday (converted)");
    let flags = "--only images --images webp --originals keep --mode fast";
    for (name, present) in [
        (
            "without ffmpeg",
            ["cjxl", "cwebp", "djxl", "dwebp", "webpmux"],
        ),
        (
            "without cjxl",
            ["cwebp", "djxl", "dwebp", "ffmpeg", "webpmux"],
        ),
    ] {
        let tools = folder.path(name);
        fs::create_dir(&tools).unwrap();
        for tool in present {
            symlink(installed(tool), tools.join(tool)).unwrap();
        }
        let command = || {
            let mut command = converto(&folder.path("Holiday"), flags);
            command.env("PATH", &tools);
            command
        };

        let output = command().output().unwrap();
        assert!(output.status.success(), "{name}: {output:?}");
        assert!(results.join("beach.webp").exists(), "{name}");
        fs::remove_dir_all(&results).unwrap();

        let mut screen = Screen::start(command(), WIDE);
        assert!(screen.end().success(), "{name}: {}", screen.text());
        let text = screen.text();
        assert!(text.contains("2 in TIFF or BMP, with"), "{name}: {text}");
        assert!(results.join("beach.webp").exists(), "{name}");
        fs::remove_dir_all(&results).unwrap();
    }
}

#[test]
fn the_highlighted_answer_stays_in_sight_in_a_small_window() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    folder.png(DETAILED, "Holiday/pier.jpg");
    folder.bmp("Holiday/logo.bmp");
    let scan = folder.bmp("scan.bmp");
    let made = converto(
        &scan,
        "--only images --images jxl --originals keep --mode fast",
    );
    assert!({ made }.output().unwrap().status.success());
    let result = folder.path("scan (converted).jxl");
    fs::rename(result, folder.path("Holiday/scan.jxl")).unwrap();
    let h264: Vec<_> = H264.split(' ').collect();
    folder.generate(CLIP, &h264, "Holiday/party.mp4");
    for (columns, rows) in [(80, 8), (40, 12)] {
        let command = converto(&folder.path("Holiday"), "");
        let mut screen = Screen::start_in_window(command, columns, rows);
        for answers in [
            &["Images and videos", "Only images", "Only videos"][..],
            &["JPEG XL", "WebP", "JPEG XL lossless"],
            &["JPEG XL lossless", "JPEG XL", "WebP"],
            &["H.265", "AV1"],
            &["Move to the Trash", "Keep the originals"],
            &["Leave it", "Rename it"],
            &["Fast", "Gentle"],
        ] {
            for answer in answers {
                screen.wait_for(&format!("● {answer}"));
                if answers[0] == "JPEG XL lossless" && answer != &answers[0] {
                    screen.wait_for("become this.");
                }
                screen.press(DOWN);
            }
            for answer in answers.iter().rev() {
                screen.wait_for(&format!("● {answer}"));
                screen.press(UP);
            }
            if answers[0] != "Fast" {
                screen.press(ENTER);
            }
        }
        screen.press(CTRL_C);
        screen.end();
    }
}

#[test]
fn answering_gentle_makes_the_encoders_give_way() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let mut command = converto(&folder.path("Holiday"), "--images jxl --originals keep");
    command.env("PATH", hold_encoders(&folder));
    let mut screen = Screen::start(command, WIDE);

    screen.wait_for("● Fast");
    screen.press(DOWN);
    screen.wait_for("● Gentle");
    screen.press(ENTER);

    wait_until("the encoder gives way", || {
        encoders_held(&folder).into_iter().any(gives_way)
    });
}

#[test]
fn an_interruption_during_the_questions_changes_nothing_and_puts_the_terminal_back() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let mut screen = Screen::start(
        converto(&folder.path("Holiday"), "--images jxl --mode fast"),
        WIDE,
    );
    screen.wait_for("● Move to the Trash");
    assert!(!screen.has_its_own_modes());

    screen.press(CTRL_C);

    assert_eq!(screen.end().signal(), Some(libc::SIGINT));
    assert!(screen.has_its_own_modes());
    let text = screen.text();
    assert!(text.ends_with("└  Nothing was changed"), "{text}");
    assert!(!text.contains("choose"), "{text}");
    assert_eq!(fs::read_dir(folder.0.path()).unwrap().count(), 1);
}

#[test]
fn a_run_stops_if_another_folder_takes_the_place_of_the_one_for_results_during_the_questions() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let disk = folder.path("Disk");
    fs::create_dir(&disk).unwrap();
    symlink(&disk, folder.path("Holiday (converted)")).unwrap();
    let flags = "--images jxl --originals keep";
    let mut screen = Screen::start(converto(&folder.path("Holiday"), flags), WIDE);
    screen.wait_for("● Fast");

    fs::rename(&disk, folder.path("Elsewhere")).unwrap();
    fs::create_dir(&disk).unwrap();
    screen.press(ENTER);

    let ended = screen.end();
    let text = screen.text();
    assert_eq!(ended.code(), Some(1), "{text}");
    assert!(text.contains("Holiday (converted) disappeared"), "{text}");
    assert_eq!(fs::read_dir(&disk).unwrap().count(), 0);
}

#[test]
fn a_long_paste_answers_only_the_question_on_the_screen() {
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let h264: Vec<_> = H264.split(' ').collect();
    folder.generate(CLIP, &h264, "Holiday/party.mp4");
    let flags = "--originals keep --mode fast";
    let mut screen = Screen::start(converto(&folder.path("Holiday"), flags), WIDE);
    screen.wait_for("● Images and videos");

    screen.press(&format!("{ENTER}{}{ENTER}", "x".repeat(100)));

    screen.wait_for("● JPEG XL");
    screen.press(DOWN);
    screen.wait_for("● WebP");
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

#[test]
fn enter_deletes_nothing_where_originals_can_neither_be_kept_nor_trashed() {
    const HOLIDAY: &str = "CONVERTO_TEST_HOLIDAY";
    const THIS_TEST: &str = "folder::conversation::enter_deletes_nothing_where_originals_can_neither_be_kept_nor_trashed";
    if let Some(holiday) = env::var_os(HOLIDAY) {
        let cli = Cli::parse_from(["converto".into(), holiday.clone()]);
        let flags = cli.flags().unwrap();
        let conversation = Conversation::new(holiday.into(), flags, None, Paint::new(None), 0);
        let exec = Installed::default();
        let (events, _received) = mpsc::channel();
        run(
            &exec,
            &Absent,
            &cli.target,
            None,
            Memory::of_this_computer(),
            conversation,
            &events,
        )
        .unwrap();
        exec.interruption().unwrap().end_process();
    }
    let folder = Folder::new();
    let photo = folder.png(DETAILED, "Holiday/beach.png");
    set_mode(folder.0.path(), 0o555);
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", THIS_TEST, "--nocapture"]);
    command.env(HOLIDAY, folder.path("Holiday"));
    let mut screen = Screen::start(command, WIDE);
    screen.wait_for("● JPEG XL");
    screen.press(ENTER);
    screen.wait_for("Delete originals permanently");

    screen.press(ENTER);

    let ended = screen.end();
    set_mode(folder.0.path(), 0o755);
    let text = screen.text();
    assert_eq!(ended.signal(), Some(libc::SIGINT), "{text}");
    assert!(text.contains("└  Nothing was changed"), "{text}");
    assert_eq!(fs::read_dir(folder.path("Holiday")).unwrap().count(), 1);
    assert!(photo.exists());
}

#[test]
fn a_panic_puts_the_terminal_back_even_if_nothing_is_dropped() {
    const PANICS: &str = "CONVERTO_TEST_PANICS";
    const THIS_TEST: &str =
        "folder::conversation::a_panic_puts_the_terminal_back_even_if_nothing_is_dropped";
    if env::var_os(PANICS).is_some() {
        release_on_panic();
        let mut keyboard = Keyboard::hold().unwrap();
        keyboard.read().unwrap();
        println!("held");
        while keyboard.read().unwrap() != Press::Key(Key::Enter) {}
        let _ = thread::spawn(|| panic!("on another thread")).join();
        // A question can still be open while a panic is reported.
        keyboard.read().unwrap();
        mem::forget(keyboard);
        std::process::abort();
    }
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", THIS_TEST, "--nocapture"]);
    command.env(PANICS, "yes");
    let mut screen = Screen::start(command, WIDE);
    screen.wait_for("held");
    assert!(!screen.has_its_own_modes());

    screen.press(ENTER);

    assert!(!screen.end().success());
    assert!(screen.has_its_own_modes());
    assert!(screen.text().contains("on another thread"));
}

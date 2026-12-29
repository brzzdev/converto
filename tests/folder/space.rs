use std::fs::{self, File};
use std::io::Write;
use std::process::Command;
#[cfg(target_os = "macos")]
use std::{env, io, io::Read, os::unix::fs::MetadataExt, path::Path};

use converto::replace::WorkFolder;

#[cfg(target_os = "macos")]
use super::converto;
use super::{CHOICES, path_with_tools_after, tree};
#[cfg(target_os = "macos")]
use crate::disk::Disk;
use crate::files::{DETAILED, Folder, text};
use crate::videos::{CLIP, H264};

#[test]
fn files_that_do_not_fit_on_the_disk_are_skipped_by_name_and_the_rest_convert() {
    const TERABYTE: u64 = 1_000_000_000_000;
    let folder = Folder::new();
    folder.png(DETAILED, "Holiday/beach.png");
    let huge = folder.png(DETAILED, "Holiday/huge.png");
    // It takes up no space itself, because none of the rest is ever written.
    let huge = File::options().write(true).open(huge).unwrap();
    huge.set_len(10 * TERABYTE).unwrap();
    let h264: Vec<_> = H264.split(' ').collect();
    // A photo with this name would be read whole, to see if they're a Live Photo.
    let film = folder.generate(CLIP, &h264, "Holiday/film.mp4");
    let mut film = File::options().append(true).open(film).unwrap();
    // A box of unused space, whose length takes 64 bits.
    film.write_all(b"\0\0\0\x01free").unwrap();
    film.write_all(&(10 * TERABYTE).to_be_bytes()).unwrap();
    let end_of_header = film.metadata().unwrap().len();
    film.set_len(end_of_header - 16 + 10 * TERABYTE).unwrap();

    // Without this, trying to encode it would fill the memory.
    let refuse = r#"case "$1" in *huge.png) exit 1 ;; esac"#;

    let path = path_with_tools_after(refuse, &["cjxl"], &folder);
    let converto = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_converto"))
            .arg(folder.path("Holiday"))
            .args(CHOICES.split(' '))
            .args(flags)
            .env("PATH", &path)
            .output()
            .unwrap()
    };

    let previewed = converto(&["--dry-run"]);

    assert_eq!(previewed.status.code(), Some(0), "{previewed:?}");
    assert!(text(&previewed.stderr).contains("Converting the image saves"));
    assert_eq!(
        text(&previewed.stdout),
        "\
would convert   beach.png → beach.jxl
would skip      film.mp4, because there isn't enough free space to convert it
would skip      huge.png, because there isn't enough free space to convert it
"
    );

    let output = converto(&[]);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let warning = text(&output.stderr);
    assert!(
        warning.contains("the originals take up 20.0 TB"),
        "{warning}"
    );
    assert_eq!(warning.lines().count(), 2, "{warning}");
    let summary = text(&output.stdout);
    assert!(
        summary
            .contains("Skipped, because there wasn't enough free space\n  film.mp4\n  huge.png\n"),
        "{summary}"
    );
    assert!(
        summary.contains("1  converted\n  ○      2  skipped\n"),
        "{summary}"
    );
    assert_eq!(tree(&folder.path("Holiday (converted)")), ["beach.jxl"]);
}

#[cfg(target_os = "macos")]
#[test]
fn files_that_only_fit_a_few_at_a_time_all_convert() {
    const DECODED: u64 = 800 * 600 * 4;
    const PHOTOS: u64 = 6;
    let stick = Folder::new();
    let holiday = stick.path("Holiday");
    let _disk = Disk::mount("APFS", &stick.path("stick.dmg"), &holiday);
    let first = stick.png("mandelbrot=size=800x600:start_scale=0.3", "Holiday/0.png");
    for number in 1..PHOTOS {
        fs::copy(&first, holiday.join(format!("{number}.png"))).unwrap();
    }
    let needed = fs::metadata(&first).unwrap().len() + DECODED;
    // Their results are far smaller, so they all fit in the end.
    let disk = converto::space::Disk::around(&holiday).unwrap();
    take_up(
        disk.free - disk.size / 20 - needed * 5 / 2,
        &holiday.join("filler"),
    );

    let output = converto(&holiday);

    assert!(text(&output.stdout).contains("6  converted"), "{output:?}");
}

/// Takes up this much space on a disk image, or all of it if there's less.
#[cfg(target_os = "macos")]
pub fn take_up(bytes: u64, file: &Path) {
    let disk = |path: &Path| fs::metadata(path).unwrap().dev();
    assert_ne!(disk(file.parent().unwrap()), disk(&env::temp_dir()));
    let mut file = File::create(file).unwrap();
    if io::copy(&mut io::repeat(1).take(bytes), &mut file).is_ok() {
        file.sync_all().unwrap();
    }
}

#[test]
fn cleaning_up_after_a_lost_disk_deletes_nothing_on_the_disk_under_it() {
    let folder = Folder::new();
    let holiday = folder.path("Holiday");
    fs::create_dir(&holiday).unwrap();
    let work_folder = WorkFolder::open(&holiday, &holiday).unwrap();
    let unfinished = work_folder.create_unfinished().unwrap();
    fs::rename(&holiday, folder.path("Elsewhere")).unwrap();
    let others = [unfinished.path().to_owned(), holiday.join(".converto/lock")];
    fs::create_dir_all(others[0].parent().unwrap()).unwrap();
    for other in &others {
        fs::write(other, "someone else's").unwrap();
    }

    drop(unfinished);
    drop(work_folder);

    for other in others {
        assert_eq!(fs::read(other).unwrap(), b"someone else's");
    }
}

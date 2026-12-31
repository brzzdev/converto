use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use clap::ValueEnum;

use super::Flags;
use crate::offer::Found;
use crate::scan::{ImageGroup, Kind, Subfolders};
use crate::terminal::text::is_unprintable;

/// Writes a run as a command that a shell can take, which asks only for what its flags leave
/// open on the same target.
pub fn command(target: &Path, flags: Flags, found: &Found) -> String {
    // A format can be left open if none of what was found is converted, but it's asked for again
    // unless it's given.
    let settled = flags.settle();
    let needs = |kind| found.tally(kind).files > 0;
    let mut command = format!("converto {}", quoted(target.as_os_str()));
    if flags.subfolders == Subfolders::LeftOut {
        command += " --no-subfolders";
    }
    add(&mut command, "only", flags.only);
    add(&mut command, "cloud", flags.cloud);
    let images = settled.images;
    let images = images.filter(|_| flags.images.is_some() || needs(Kind::Image));
    add(&mut command, "images", images);
    let tiffs = settled.image_format(ImageGroup::TiffsAndBmps);
    let tiffs = tiffs.filter(|_| flags.tiffs_and_bmps.is_some() || found.tiffs_and_bmps.files > 0);
    add(&mut command, "tiffs-and-bmps", tiffs);
    let videos = settled.videos;
    let videos = videos.filter(|_| flags.videos.is_some() || needs(Kind::Video));
    add(&mut command, "videos", videos);
    add(&mut command, "originals", flags.originals);
    add(&mut command, "misnamed", flags.misnamed);
    add(&mut command, "mode", flags.mode);
    command
}

fn add(command: &mut String, flag: &str, value: Option<impl ValueEnum>) {
    if let Some(value) = value.and_then(|value| value.to_possible_value()) {
        let _ = write!(command, " --{flag} {}", value.get_name());
    }
}

/// Quotes a path only if it needs it.
pub fn quoted(path: &OsStr) -> String {
    let is_plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"%+,-./:@_".contains(byte);
    // It would be taken for a flag otherwise.
    let current = if path.as_bytes().starts_with(b"-") {
        "./"
    } else {
        ""
    };
    match path.to_str() {
        Some(text) if !text.is_empty() && text.bytes().all(|byte| is_plain(&byte)) => {
            format!("{current}{text}")
        }
        Some(text) if !text.contains(is_unprintable) => {
            format!("'{current}{}'", text.replace('\'', r"'\''"))
        }
        // Writing these as they are could change the terminal, or how the command reads.
        _ => {
            let mut quoted = format!("$'{current}");
            for &byte in path.as_bytes() {
                if is_plain(&byte) || byte == b' ' {
                    quoted.push(byte.into());
                } else {
                    let _ = write!(quoted, "\\{byte:03o}");
                }
            }
            quoted + "'"
        }
    }
}

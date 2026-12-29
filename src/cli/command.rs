use std::ffi::OsStr;
use std::fmt::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use clap::ValueEnum;

use super::Flags;
use crate::scan::{Kind, Subfolders};

/// Writes a run as a command that a shell can take, which asks nothing on the same target.
pub fn command(target: &Path, flags: Flags) -> String {
    let mut command = format!("converto {}", quoted(target.as_os_str()));
    if flags.subfolders == Subfolders::LeftOut {
        command += " --no-subfolders";
    }
    add(&mut command, "only", flags.only);
    let includes_images = flags.include(Kind::Image);
    add(
        &mut command,
        "images",
        flags.images.filter(|_| includes_images),
    );
    let includes_videos = flags.include(Kind::Video);
    add(
        &mut command,
        "videos",
        flags.videos.filter(|_| includes_videos),
    );
    add(&mut command, "originals", flags.originals);
    add(&mut command, "mode", flags.mode);
    command
}

fn add(command: &mut String, flag: &str, value: Option<impl ValueEnum>) {
    if let Some(value) = value.and_then(|value| value.to_possible_value()) {
        let _ = write!(command, " --{flag} {}", value.get_name());
    }
}

/// Quotes a path only if it needs it.
fn quoted(path: &OsStr) -> String {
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
        Some(text) if !text.contains(char::is_control) => {
            format!("'{current}{}'", text.replace('\'', r"'\''"))
        }
        // Writing these as they are could change the terminal.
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

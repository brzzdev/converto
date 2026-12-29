use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use super::{Tool, ToolFailure, run};
use crate::exec::Exec;
use crate::scan::Container;

pub const CONTENT_IDENTIFIER: &str = "com.apple.quicktime.content.identifier";

/// Whether a video carries the identifier that Apple gives to both halves of a Live Photo. Gives
/// nothing if `ffprobe` isn't installed.
pub fn is_half(
    exec: &impl Exec,
    container: Container,
    movie: &Path,
) -> Result<Option<bool>, ToolFailure> {
    let mut command = Command::new(Tool::Ffprobe.command());
    command
        .args(["-v", "error", "-f", container.format()])
        .arg("-show_entries")
        .arg(format!("format_tags={CONTENT_IDENTIFIER}"))
        .args(["-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(movie);
    let mut identifier = Vec::new();
    match run(exec, Tool::Ffprobe, command, &mut |bytes| {
        identifier.extend_from_slice(bytes);
    }) {
        Err(ToolFailure::NotRun { source, .. }) if source.kind() == ErrorKind::NotFound => Ok(None),
        ended => ended.map(|()| Some(!identifier.trim_ascii().is_empty())),
    }
}

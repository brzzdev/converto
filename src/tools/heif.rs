use std::path::Path;
use std::process::Command;

use super::{Tool, ToolError, ToolFailure, read_output, run};
use crate::exec::Exec;

/// Decodes the main picture to an upright PNG, with its metadata, and its colours only if they're in
/// a profile.
pub fn decode_to_png(exec: &impl Exec, source: &Path, png: &Path) -> Result<(), ToolFailure> {
    let mut command = Command::new(Tool::HeifDec.command());
    // Without `--strict`, it leaves gaps where tiles are damaged, and still succeeds.
    command
        .args(["--strict", "--quiet", "--png-compression-level", "1"])
        .args([source, png]);
    run(exec, Tool::HeifDec, command, &mut |_| {})
}

/// Whether `heif-dec` has a decoder for HEIC, which some systems package separately.
pub fn can_decode(exec: &impl Exec) -> Result<bool, ToolError> {
    let decoders = read_output(exec, Tool::HeifDec, "--list-decoders")?;
    Ok(decoders
        .lines()
        .skip_while(|line| *line != "HEIC decoders:")
        .nth(1)
        .is_some_and(|line| line.starts_with("- ")))
}

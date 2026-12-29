use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use thiserror::Error;

use crate::cli::Choices;
use crate::convert::{Outcome, convert};
use crate::exec::Exec;
use crate::plan::{Step, plan};
use crate::replace::{WorkFolder, WorkFolderError};
use crate::scan::{ScanError, scan};
use crate::tools::{ToolError, check_installed, jxl};

#[derive(Debug)]
pub enum Event {
    Ended { outcome: Outcome, path: PathBuf },
}

/// A problem that stops the run.
#[derive(Debug, Error)]
pub enum RunError {
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    WorkFolder(#[from] WorkFolderError),
}

/// Converts the target, and sends an event as each file ends.
pub fn run(
    exec: &impl Exec,
    target: &Path,
    choices: Choices,
    events: &Sender<Event>,
) -> Result<(), RunError> {
    let file = scan(target)?;
    let path = file.path.clone();
    let exists = |path: &Path| fs::symlink_metadata(path).is_ok();

    let outcome = match plan(file, choices, exists) {
        Step::Skip(reason) => Outcome::Skipped(reason),
        Step::Convert(conversion) => {
            check_installed(exec, &jxl::TOOLS)?;
            let folder = path.parent().unwrap_or(Path::new("/"));
            let work_folder = WorkFolder::open(folder)?;
            convert(exec, conversion, &work_folder)
        }
    };
    // Nobody is listening only if reporting has already failed.
    let _ = events.send(Event::Ended { outcome, path });
    Ok(())
}

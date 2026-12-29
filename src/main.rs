use std::env;
use std::io;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::thread;

use clap::Parser;
use converto::cli::Cli;
use converto::exec::{Exec, Installed, Signals};
use converto::replace::SystemTrash;
use converto::report::summarise;
use converto::run::{RunError, run};
use converto::scan::ScanError;
use converto::tools::ToolError;

const NEEDS_FIXING: u8 = 1;
const WRONG_COMMAND: u8 = 2;
const SOME_FILES_FAILED: u8 = 3;

fn main() -> ExitCode {
    let signals = Signals::hold_back();
    let cli = Cli::parse();
    let choices = cli.choices().unwrap_or_else(|error| error.exit());

    let commands = Arc::new(Installed::new(choices.mode));
    thread::spawn({
        let commands = Arc::clone(&commands);
        move || signals.pass_to(&commands)
    });

    let home = env::home_dir();
    let trash = SystemTrash::new(
        Arc::clone(&commands),
        home.as_deref(),
        env::var_os("XDG_DATA_HOME"),
    );
    let (events, received) = mpsc::channel();
    let (ended, summarised) = thread::scope(|scope| {
        let summary = scope.spawn(|| summarise(received, &mut io::stdout(), &mut io::stderr()));
        let ended = run(
            &*commands,
            &trash,
            &cli.target,
            home.as_deref(),
            choices,
            &events,
        );
        drop(events);
        (ended, summary.join().expect("reporting doesn't panic"))
    });

    if let Some(interruption) = commands.interruption() {
        interruption.end_process();
        return ExitCode::from(NEEDS_FIXING);
    }
    if let Err(error) = ended {
        eprintln!("error: {error}");
        return ExitCode::from(match error {
            RunError::Scan(ScanError::Unreadable { .. })
            | RunError::TargetLost(_)
            | RunError::Tool(
                ToolError::Missing { .. } | ToolError::TooOld { .. } | ToolError::Unusable { .. },
            )
            | RunError::WorkFolder(_) => NEEDS_FIXING,
            RunError::HasTrash(_)
            | RunError::NoTrash(_)
            | RunError::Scan(_)
            | RunError::Tool(ToolError::NoEncoder { .. }) => WRONG_COMMAND,
        });
    }
    match summarised {
        Ok(totals) if totals.failed == 0 => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(SOME_FILES_FAILED),
        Err(error) => {
            eprintln!("error: the summary couldn't be written: {error}");
            ExitCode::from(NEEDS_FIXING)
        }
    }
}

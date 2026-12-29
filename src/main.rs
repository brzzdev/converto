use std::env;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::thread;

use clap::Parser;
use converto::cli::{Cli, Conversation};
use converto::exec::{Exec, Installed, Signals};
use converto::offer::Choose;
use converto::replace::SystemTrash;
use converto::report::summarise;
use converto::run::{RunError, run};
use converto::scan::ScanError;
use converto::terminal::text::Paint;
use converto::terminal::{can_draw_on, release_on_panic, say};
use converto::tools::ToolError;

const NEEDS_FIXING: u8 = 1;
const WRONG_COMMAND: u8 = 2;
const SOME_FILES_FAILED: u8 = 3;

fn main() -> ExitCode {
    let signals = Signals::hold_back();
    release_on_panic();
    let cli = Cli::parse();
    let home = env::home_dir();
    let can_draw = can_draw_on(&io::stderr(), env::var_os("TERM").as_deref());
    let (choose, mut notices): (Box<dyn Choose>, Box<dyn Write + Send>) = if can_draw
        && io::stdin().is_terminal()
    {
        let flags = cli.flags().unwrap_or_else(|error| error.exit());
        // The standard library draws new keys for each run.
        let seed = RandomState::new().hash_one(());
        let paint = Paint::new(env::var_os("NO_COLOR").as_deref());
        let conversation = Conversation::new(cli.target.clone(), flags, home.clone(), paint, seed);
        // The conversation shows them itself.
        (Box::new(conversation), Box::new(io::sink()))
    } else {
        let choices = cli.choices().unwrap_or_else(|error| error.exit());
        (Box::new(choices), Box::new(io::stderr()))
    };

    let commands = Arc::new(Installed::default());
    thread::spawn({
        let commands = Arc::clone(&commands);
        move || signals.pass_to(&commands)
    });

    let trash = SystemTrash::new(
        Arc::clone(&commands),
        home.as_deref(),
        env::var_os("XDG_DATA_HOME"),
    );
    let (events, received) = mpsc::channel();
    let (ended, summarised) = thread::scope(|scope| {
        let summary = scope.spawn(|| summarise(received, &mut io::stdout(), &mut notices));
        let ended = run(
            &*commands,
            &trash,
            &cli.target,
            home.as_deref(),
            choose,
            &events,
        );
        drop(events);
        (ended, summary.join().expect("reporting doesn't panic"))
    });

    if let Some(interruption) = commands.interruption() {
        if let Err(stopped @ RunError::Stopped) = ended {
            say(&format!("\n{stopped}"));
        }
        interruption.end_process();
        return ExitCode::from(NEEDS_FIXING);
    }
    if let Err(error) = ended {
        eprintln!("error: {error}");
        return ExitCode::from(match error {
            RunError::NoImageFormat(_)
            | RunError::NoVideoFormat
            | RunError::Scan(ScanError::Unreadable { .. })
            | RunError::Stopped
            | RunError::TargetLost(_)
            | RunError::Terminal(_)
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

use std::env;
use std::ffi::OsStr;
use std::fmt::Display;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::thread;

use clap::Parser;
use converto::cli::{Cli, Conversation};
use converto::exec::{Exec, Installed, Signals};
use converto::memory::Memory;
use converto::offer::Choose;
use converto::replace::SystemTrash;
use converto::report::{Canvas, Look, Totals, conclude, describe_notice, list, summarise};
use converto::run::{RunError, preview, run};
use converto::scan::ScanError;
use converto::terminal::text::{Paint, printable};
use converto::terminal::{ImpatientStderr, Region, Size, can_draw_on, release_on_panic, say};
use converto::tools::ToolError;

const NEEDS_FIXING: u8 = 1;
const WRONG_COMMAND: u8 = 2;
const SOME_FILES_FAILED: u8 = 3;

fn main() -> ExitCode {
    let signals = Signals::hold_back();
    release_on_panic();
    let cli = Cli::parse();
    let home = env::home_dir();
    let term = env::var_os("TERM");
    let can_draw = can_draw_on(&io::stderr(), term.as_deref());
    // The standard library draws new keys for each run.
    let seed = RandomState::new().hash_one(());
    let paint = Paint::new(env::var_os("NO_COLOR").as_deref());
    let (choose, notices): (Box<dyn Choose>, Box<dyn Write + Send>) = if can_draw
        && io::stdin().is_terminal()
    {
        let flags = cli.flags().unwrap_or_else(|error| error.exit());
        let conversation = Conversation::new(cli.target.clone(), flags, home.clone(), paint, seed);
        // The conversation shows them itself.
        (Box::new(conversation), Box::new(io::sink()))
    } else {
        let choices = cli.choices().unwrap_or_else(|error| error.exit());
        let notices: Box<dyn Write + Send> = if can_draw {
            Box::new(ImpatientStderr)
        } else {
            Box::new(io::stderr())
        };
        (Box::new(choices), notices)
    };

    let commands = Arc::new(Installed::default());
    thread::spawn({
        let commands = Arc::clone(&commands);
        move || signals.pass_to(&commands)
    });

    let start = Start {
        choose,
        commands: &commands,
        home: home.as_deref(),
        notices,
        paint,
        target: &cli.target,
        term: term.as_deref(),
        trash: SystemTrash::new(
            Arc::clone(&commands),
            home.as_deref(),
            env::var_os("XDG_DATA_HOME"),
        ),
    };
    let (ended, reported) = if cli.dry_run {
        start.preview(can_draw, seed)
    } else {
        let canvas = can_draw.then(|| Canvas {
            is_shared: io::stdout().is_terminal(),
            paint,
            terminal: io::stderr(),
        });
        start.run(canvas)
    };

    if let Some(interruption) = commands.interruption() {
        if let Err(stopped @ RunError::Stopped) = ended {
            say(&format!("\n{stopped}"));
        }
        interruption.end_process();
        return ExitCode::from(NEEDS_FIXING);
    }
    if let Err(error) = ended {
        report_error(&error);
        return ExitCode::from(match error {
            RunError::Lost(_)
            | RunError::NoImageFormat(_)
            | RunError::NoVideoFormat
            | RunError::Scan(ScanError::Unreadable { .. })
            | RunError::Stopped
            | RunError::Terminal(_)
            | RunError::Tool(
                ToolError::Missing { .. } | ToolError::TooOld { .. } | ToolError::Unusable { .. },
            )
            | RunError::WorkFolder(_) => NEEDS_FIXING,
            RunError::CloudNotChosen(_)
            | RunError::HasTrash(_)
            | RunError::NoTrash(_)
            | RunError::Scan(_)
            | RunError::Tool(ToolError::NoEncoder { .. }) => WRONG_COMMAND,
        });
    }
    match reported {
        Ok(totals) if totals.has_lost_folder => ExitCode::from(NEEDS_FIXING),
        Ok(totals) if totals.failed == 0 => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(SOME_FILES_FAILED),
        Err(error) => {
            report_error(format_args!("the output couldn't be written: {error}"));
            ExitCode::from(NEEDS_FIXING)
        }
    }
}

struct Start<'a> {
    choose: Box<dyn Choose>,
    commands: &'a Installed,
    home: Option<&'a Path>,
    notices: Box<dyn Write + Send>,
    paint: Paint,
    target: &'a Path,
    term: Option<&'a OsStr>,
    trash: SystemTrash,
}

type Ended = (Result<(), RunError>, io::Result<Totals>);

impl Start<'_> {
    fn run(mut self, canvas: Option<Canvas>) -> Ended {
        let (events, received) = mpsc::channel();
        thread::scope(|scope| {
            let summary = scope.spawn(move || {
                let look = || look_on(&io::stdout(), self.term, self.paint);
                summarise(
                    &received,
                    &mut io::stdout(),
                    &mut self.notices,
                    canvas,
                    look,
                )
            });
            let ended = run(
                self.commands,
                &self.trash,
                self.target,
                self.home,
                Memory::of_this_computer(),
                self.choose,
                &events,
            );
            drop(events);
            (ended, summary.join().expect("reporting doesn't panic"))
        })
    }

    /// Counts no file as failed, because none was tried.
    fn preview(mut self, can_draw: bool, seed: u64) -> Ended {
        let previewed = preview(
            self.commands,
            &self.trash,
            self.target,
            self.home,
            Memory::of_this_computer(),
            self.choose,
            // Losing one is better than losing the list.
            |notice| drop(writeln!(self.notices, "{}", describe_notice(&notice))),
        );
        let preview = match previewed {
            Ok(Some(preview)) => preview,
            Ok(None) => return (Ok(()), Ok(Totals::default())),
            Err(error) => return (Err(error), Ok(Totals::default())),
        };
        let listed = list(&preview.listing, &mut io::stdout());

        let mut screen = io::stderr();
        let mut waiting = Region::default();
        if can_draw && preview.listing.has_images() {
            let images = preview.listing.images.iter();
            let trying = match images.map(|images| images.files).sum() {
                1 => "Trying the image to see how much converting it saves",
                _ => "Trying a few images to see how much converting them saves",
            };
            let lines = [trying.to_owned()];
            let _ = waiting.draw(&mut screen, &lines, Size::of(io::stderr()));
        }
        let estimates = preview.estimate_images(seed);
        if can_draw {
            let _ = waiting.erase(&mut screen, Size::of(io::stderr()));
        }
        let estimates = match estimates {
            Ok(estimates) => estimates,
            Err(error) => return (Err(error), Ok(Totals::default())),
        };
        if self.commands.interruption().is_none() {
            // The list matters more than what it adds up to.
            let look = look_on(&screen, self.term, self.paint);
            let _ = conclude(&preview.listing, estimates, look, &mut screen);
        }
        (Ok(()), listed.map(|()| Totals::default()))
    }
}

fn look_on(stream: &(impl AsFd + IsTerminal), term: Option<&OsStr>, paint: Paint) -> Look {
    if !can_draw_on(stream, term) {
        return Look::Plain;
    }
    let columns = Size::of(stream).columns;
    Look::Terminal { columns, paint }
}

fn report_error(error: impl Display) {
    let error = printable(&error.to_string());
    if io::stderr().is_terminal() {
        say(&format!("error: {error}"));
        return;
    }
    // Unlike `eprintln!`, doesn't panic if nothing reads it, which would change the exit code.
    let _ = writeln!(io::stderr(), "error: {error}");
}

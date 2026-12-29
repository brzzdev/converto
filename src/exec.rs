use std::convert::Infallible;
use std::io::{self, ErrorKind, Read, Write};
use std::ops::ControlFlow;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};

use crate::cli::Mode;
use group::Group;

#[cfg_attr(target_os = "linux", path = "exec/gentle/linux.rs")]
#[cfg_attr(target_os = "macos", path = "exec/gentle/macos.rs")]
mod gentle;
mod group;
mod signals;
mod stop;

pub use signals::Signals;
pub use stop::Stop;

const READ_SIZE: usize = 64 * 1024;

pub trait Exec: Sync {
    /// Runs a command to its end, passing on its standard output as it arrives. Kills it if that
    /// breaks off.
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending>;

    /// As [`Self::run`], but always at full speed, with some input, and not started once it's stopped.
    fn run_with_input(
        &self,
        _: Command,
        _input: &[u8],
        _: &Stop,
        _on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        Err(ErrorKind::Unsupported.into())
    }

    /// As [`Self::run`], but always at full speed, and kills the command once it has run for longer
    /// than a limit. Hardly any of the time that the run is paused for counts.
    fn run_within(&self, _limit: Duration, _: Command) -> io::Result<Ending> {
        Err(ErrorKind::Unsupported.into())
    }

    /// Chooses how the commands that start from then on share the computer with other work.
    fn set_mode(&self, _: Mode) {}

    /// Called before a run changes files, which it does without waiting for the user. From then on,
    /// an interruption waits for the run to tidy up, rather than end the process at once.
    fn begin_changes(&self) {}

    /// Called if a run will read for a while, or wait for the user, before it changes files again.
    /// Until then, an interruption ends the process at once, unless it's left to the run anyway.
    fn end_changes(&self) {}

    /// Called before a run waits for the user. From then on, an interruption waits for the run,
    /// rather than end the process at once.
    fn leave_interruptions_to_run(&self) {}

    /// Kills every running command, with whatever those started. More can start afterwards.
    fn kill_running(&self) {}

    /// Kills every running command, and starts no more.
    fn interrupt(&self, _: Interruption) {}

    /// Why the whole run has to stop, if it does. No command starts from then on.
    fn interruption(&self) -> Option<Interruption> {
        None
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Ending {
    Failed {
        /// What the command wrote to standard error, or how it ended if that was nothing.
        errors: String,
    },
    Finished {
        /// What the command wrote to standard error, which some tools do for a damaged file while
        /// still succeeding.
        errors: String,
    },
    /// Killed before its end.
    Stopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Interruption {
    AskedToQuit,
    CtrlC,
    Lost(Watched),
    TerminalClosed,
}

/// What ends a run if it's lost.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Watched {
    /// The folder for results, if originals are kept.
    Results,
    Target,
}

/// Runs the tools installed on this computer.
#[derive(Default)]
pub struct Installed {
    /// Locked while a command starts, so that an interruption or a pause can't miss one.
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Started with the first command.
    group: Option<Group>,
    has_changed_files: bool,
    interruption: Option<Interruption>,
    is_changing_files: bool,
    leaves_interruptions_to_run: bool,
    mode: Mode,
}

impl State {
    fn group(&mut self) -> io::Result<&mut Group> {
        if self.group.is_none() {
            // Any other kind of error would be taken for the command's own.
            let group = Group::start().map_err(|error| {
                io::Error::other(format!(
                    "the shell that watches over it didn't start: {error}"
                ))
            })?;
            self.group = Some(group);
        }
        Ok(self.group.as_mut().expect("it was just started"))
    }
}

impl Installed {
    /// Pauses every running command until `pause` returns.
    fn pause_around(&self, pause: impl FnOnce()) {
        let state = self.state();
        if let Some(group) = &state.group {
            group.pause();
        }
        pause();
        if let Some(group) = &state.group {
            group.resume();
        }
    }

    fn has_changed_files(&self) -> bool {
        self.state().has_changed_files
    }

    fn is_changing_files(&self) -> bool {
        self.state().is_changing_files
    }

    fn leaves_interruptions_to_run(&self) -> bool {
        let state = self.state();
        state.is_changing_files || state.leaves_interruptions_to_run
    }

    fn run_unless_stopped(
        &self,
        mut command: Command,
        input: Option<&[u8]>,
        mode: Mode,
        stop: &Stop,
        limit: Option<Duration>,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        // It would have `ffmpeg` and `ffprobe` write a report, over any file that's already there.
        command.env_remove("FFREPORT");
        if mode == Mode::Gentle {
            gentle::give_way(&mut command);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.stdin(match input {
            Some(_) => Stdio::piped(),
            None => Stdio::null(),
        });
        let mut child = {
            let mut state = self.state();
            if state.interruption.is_some() || stop.is_stopped() {
                return Ok(Ending::Stopped);
            }
            state.group()?.spawn(&mut command)?
        };
        let output = child.stdout.take().expect("standard output is piped");
        let mut errors = child.stderr.take().expect("standard error is piped");
        let feed = child.stdin.take().zip(input);
        let process = Pid::from_child(&child);
        let (ended, has_ended) = mpsc::channel();

        let (passed_on, errors, is_too_slow) = thread::scope(|scope| {
            let limiter = limit.map(|limit| {
                scope.spawn(move || {
                    let is_too_slow = is_reached(limit, &has_ended);
                    if is_too_slow {
                        // It isn't waited for until later, so no other process has its ID.
                        let _ = kill_process(process, Signal::KILL);
                    }
                    is_too_slow
                })
            });
            let errors = scope.spawn(move || {
                let mut text = Vec::new();
                errors.read_to_end(&mut text).map(|_| text)
            });
            if let Some((mut pipe, input)) = feed {
                // It fails only if the command ends without reading everything, and how that ended
                // says more.
                scope.spawn(move || pipe.write_all(input));
            }
            let mut passed_on = pass_on(output, on_output);
            if let Ok(ControlFlow::Break(())) = passed_on {
                passed_on = child.kill().map(ControlFlow::Break);
            }
            let errors = errors.join().expect("reading doesn't panic");
            drop(ended);
            let is_too_slow =
                limiter.is_some_and(|limiter| limiter.join().expect("waiting doesn't panic"));
            (passed_on, errors, is_too_slow)
        });
        let status = child.wait()?;
        if passed_on?.is_break() {
            return Ok(Ending::Stopped);
        }

        let errors = String::from_utf8_lossy(&errors?).trim().to_owned();
        if status.success() {
            return Ok(Ending::Finished { errors });
        }
        if is_too_slow || self.interruption().is_some() || stop.is_stopped() {
            return Ok(Ending::Stopped);
        }
        Ok(Ending::Failed {
            errors: if errors.is_empty() {
                status.to_string()
            } else {
                errors
            },
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("nothing panics while holding it")
    }
}

impl Exec for Installed {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let mode = self.state().mode;
        self.run_unless_stopped(command, None, mode, &Stop::default(), None, on_output)
    }

    fn run_with_input(
        &self,
        command: Command,
        input: &[u8],
        stop: &Stop,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        self.run_unless_stopped(command, Some(input), Mode::Fast, stop, None, on_output)
    }

    fn run_within(&self, limit: Duration, command: Command) -> io::Result<Ending> {
        let stop = Stop::default();
        self.run_unless_stopped(command, None, Mode::Fast, &stop, Some(limit), &mut |_| {
            ControlFlow::Continue(())
        })
    }

    fn set_mode(&self, mode: Mode) {
        self.state().mode = mode;
    }

    fn begin_changes(&self) {
        let mut state = self.state();
        if state.is_changing_files {
            return;
        }
        state.has_changed_files = true;
        state.is_changing_files = true;
        #[cfg(target_os = "macos")]
        if state.interruption.is_none()
            && let Ok(group) = state.group()
        {
            group.keep_awake();
        }
    }

    fn end_changes(&self) {
        let mut state = self.state();
        state.is_changing_files = false;
        #[cfg(target_os = "macos")]
        if let Some(group) = &mut state.group {
            group.let_sleep();
        }
    }

    fn leave_interruptions_to_run(&self) {
        self.state().leaves_interruptions_to_run = true;
    }

    fn kill_running(&self) {
        self.state().group = None;
    }

    fn interrupt(&self, interruption: Interruption) {
        let mut state = self.state();
        state.interruption.get_or_insert(interruption);
        if let Some(group) = &state.group {
            group.kill();
        }
    }

    fn interruption(&self) -> Option<Interruption> {
        self.state().interruption
    }
}

/// Waits until a command has ended or reached its time limit, and gives whether it was the limit.
fn is_reached(limit: Duration, has_ended: &Receiver<Infallible>) -> bool {
    // A step that a pause falls into ends as soon as the run goes on.
    const LONGEST_STEP: Duration = Duration::from_secs(1);
    let mut left = limit;
    while !left.is_zero() {
        let step = left.min(LONGEST_STEP);
        if has_ended.recv_timeout(step) != Err(RecvTimeoutError::Timeout) {
            return false;
        }
        left -= step;
    }
    true
}

fn pass_on(
    mut output: impl Read,
    on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
) -> io::Result<ControlFlow<()>> {
    let mut buffer = vec![0; READ_SIZE];
    loop {
        match output.read(&mut buffer) {
            Ok(0) => return Ok(ControlFlow::Continue(())),
            Ok(length) => {
                if on_output(&buffer[..length]).is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            }
            // Pausing can interrupt it.
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn breaking_off_kills_the_command() {
        const LEFT_RUNNING: Duration = Duration::from_secs(30);

        let mut command = Command::new("sh");
        command.args(["-c", "echo started; exec sleep 30"]);
        let started = Instant::now();
        let ending = Installed::default().run(command, &mut |_| ControlFlow::Break(()));

        assert_eq!(ending.unwrap(), Ending::Stopped);
        assert!(started.elapsed() < LEFT_RUNNING);
    }
}

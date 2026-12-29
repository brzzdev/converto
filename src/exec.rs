use std::io::{self, Read};
use std::ops::ControlFlow;
use std::process::{Command, Stdio};
use std::thread;

const READ_SIZE: usize = 64 * 1024;

pub trait Exec: Sync {
    /// Runs a command to its end, passing on its standard output as it arrives. Kills it if that
    /// breaks off.
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending>;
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
    Stopped,
}

pub struct Installed;

impl Exec for Installed {
    fn run(
        &self,
        mut command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let output = child.stdout.take().expect("standard output is piped");
        let mut errors = child.stderr.take().expect("standard error is piped");

        let (passed_on, errors) = thread::scope(|scope| {
            let errors = scope.spawn(move || {
                let mut text = Vec::new();
                errors.read_to_end(&mut text).map(|_| text)
            });
            let mut passed_on = pass_on(output, on_output);
            if let Ok(ControlFlow::Break(())) = passed_on {
                passed_on = child.kill().map(ControlFlow::Break);
            }
            (passed_on, errors.join().expect("reading doesn't panic"))
        });
        let status = child.wait()?;
        if passed_on?.is_break() {
            return Ok(Ending::Stopped);
        }

        let errors = String::from_utf8_lossy(&errors?).trim().to_owned();
        if status.success() {
            return Ok(Ending::Finished { errors });
        }
        Ok(Ending::Failed {
            errors: if errors.is_empty() {
                status.to_string()
            } else {
                errors
            },
        })
    }
}

fn pass_on(
    mut output: impl Read,
    on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
) -> io::Result<ControlFlow<()>> {
    let mut buffer = vec![0; READ_SIZE];
    loop {
        let length = output.read(&mut buffer)?;
        if length == 0 {
            return Ok(ControlFlow::Continue(()));
        }
        if on_output(&buffer[..length]).is_break() {
            return Ok(ControlFlow::Break(()));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn breaking_off_kills_the_command() {
        const LEFT_RUNNING: Duration = Duration::from_secs(30);

        let mut command = Command::new("sh");
        command.args(["-c", "echo started; exec sleep 30"]);
        let started = Instant::now();
        let ending = Installed.run(command, &mut |_| ControlFlow::Break(()));

        assert_eq!(ending.unwrap(), Ending::Stopped);
        assert!(started.elapsed() < LEFT_RUNNING);
    }
}

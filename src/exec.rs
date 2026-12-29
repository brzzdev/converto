use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::thread;

const READ_SIZE: usize = 64 * 1024;

pub trait Exec: Sync {
    /// Runs a command to its end, passing on its standard output as it arrives.
    fn run(&self, command: Command, on_output: &mut dyn FnMut(&[u8])) -> io::Result<Ending>;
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
}

pub struct Installed;

impl Exec for Installed {
    fn run(&self, mut command: Command, on_output: &mut dyn FnMut(&[u8])) -> io::Result<Ending> {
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
            let passed_on = pass_on(output, on_output);
            (passed_on, errors.join().expect("reading doesn't panic"))
        });
        let status = child.wait()?;
        passed_on?;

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

fn pass_on(mut output: impl Read, on_output: &mut dyn FnMut(&[u8])) -> io::Result<()> {
    let mut buffer = vec![0; READ_SIZE];
    loop {
        match output.read(&mut buffer)? {
            0 => return Ok(()),
            length => on_output(&buffer[..length]),
        }
    }
}

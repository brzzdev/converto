use std::io;
use std::ops::ControlFlow;
use std::process::Command;

use converto::exec::{Ending, Exec, Installed};

/// Runs the real tools, except for one that isn't installed.
pub struct Without(pub &'static str);

impl Exec for Without {
    fn run(
        &self,
        command: Command,
        on_output: &mut dyn FnMut(&[u8]) -> ControlFlow<()>,
    ) -> io::Result<Ending> {
        if command.get_program() == self.0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        Installed::default().run(command, on_output)
    }
}

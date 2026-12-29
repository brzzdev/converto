use std::fs::File;

use rustix::process::Signal;

use super::interruption::{Run, wait_until};
use crate::files::Folder;
use crate::terminal::Terminal;

#[test]
fn progress_gives_way_to_the_summary_and_a_bell_even_if_the_run_is_interrupted() {
    for (interruption, count) in [
        (None, "4  converted"),
        (Some(Signal::INT), "4  not reached"),
    ] {
        let mut terminal = Terminal::new();
        let mut run =
            Run::start_showing_on(terminal.user(), terminal.user(), Folder::new(), &[], "fast");
        wait_until("progress shows", || {
            let screen = terminal.screen();
            screen.contains("0 of 3") && screen.contains("clip.mp4") && screen.contains("0%")
        });

        match interruption {
            None => run.let_encoders_through(),
            Some(signal) => run.send(signal),
        }
        run.end_while(|| terminal.read());

        let screen = terminal.screen();
        assert!(screen.contains(count), "{screen}");
        assert!(!screen.contains("Converting"), "{screen}");
        assert_eq!(terminal.bells(), 1);
    }
}

#[test]
fn a_terminal_that_takes_no_output_holds_up_neither_a_file_nor_the_end() {
    let terminal = Terminal::new();
    terminal.fill();
    let folder = Folder::new();
    let output = File::create(folder.path("screen")).unwrap();
    let mut run = Run::start_showing_on(output, terminal.user(), folder, &[], "fast");

    run.let_encoders_through();

    assert!(run.end().success());
    assert!(run.screen().contains("4  converted"));
}

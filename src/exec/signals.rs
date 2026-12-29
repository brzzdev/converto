use std::mem::MaybeUninit;
use std::process;
use std::ptr;
use std::thread;

use libc::{
    SIG_BLOCK, SIG_IGN, SIG_UNBLOCK, SIGHUP, SIGINT, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU, c_int,
    sigset_t,
};

use super::{Exec, Installed, Interruption};
use crate::terminal;

/// What shells add to a signal's number to report that it ended a command.
const ENDED_BY_SIGNAL: c_int = 128;

/// The signals that interrupt or pause a run, held back until they're waited for.
pub struct Signals(sigset_t);

impl Signals {
    /// Holds them back from this thread and any it starts, so call this before starting any.
    /// Leaves out those that converto was started to ignore, as `nohup` does.
    #[must_use]
    pub fn hold_back() -> Self {
        let signals = [SIGHUP, SIGINT, SIGTERM, SIGTSTP];
        let signals = set(signals.into_iter().filter(|&signal| !is_ignored(signal)));
        change_held_back(SIG_BLOCK, &signals);
        // Using the terminal after `bg` would otherwise stop converto, even as it ends.
        change_held_back(SIG_BLOCK, &set([SIGTTIN, SIGTTOU]));
        Self(signals)
    }

    /// Interrupts or pauses a run as each signal arrives. Ends the process too, unless that's left to
    /// the run.
    pub fn pass_to(&self, commands: &Installed) {
        while let Some(signal) = self.wait() {
            let interruption = match signal {
                SIGHUP => Interruption::TerminalClosed,
                SIGINT => Interruption::CtrlC,
                SIGTERM => Interruption::AskedToQuit,
                SIGTSTP => {
                    commands.pause_around(|| {
                        terminal::release_around(|| let_through(SIGTSTP));
                    });
                    continue;
                }
                // macOS may not say which it was if another comes just after, but then gives that.
                _ => continue,
            };
            commands.interrupt(interruption);
            if commands.leaves_interruptions_to_run() {
                // The run ends by itself, unless it's stuck writing to the terminal.
                thread::sleep(terminal::LONGEST_WAIT);
                if !commands.is_changing_files() {
                    interruption.end_process();
                }
            } else {
                if signal == SIGINT {
                    let what = if commands.has_changed_files() {
                        "Nothing else"
                    } else {
                        "Nothing"
                    };
                    terminal::say(&format!("\n{what} was changed"));
                }
                interruption.end_process();
            }
        }
    }

    /// Gives nothing if there are none to wait for.
    fn wait(&self) -> Option<c_int> {
        let mut signal = 0;
        loop {
            // SAFETY: both pointers are valid.
            match unsafe { libc::sigwait(&raw const self.0, &raw mut signal) } {
                0 => return Some(signal),
                libc::EINTR => {}
                _ => return None,
            }
        }
    }
}

impl Interruption {
    /// Ends converto through the signal that interrupted it, so that a shell sees why. Returns only
    /// if no signal did.
    pub fn end_process(self) {
        let signal = match self {
            Self::AskedToQuit => SIGTERM,
            Self::CtrlC => SIGINT,
            Self::TargetLost => return,
            Self::TerminalClosed => SIGHUP,
        };
        terminal::release();
        let_through(signal);
        process::exit(ENDED_BY_SIGNAL + signal);
    }
}

/// Lets a signal do what it does by default, which for Ctrl+Z is to return only once continued.
fn let_through(signal: c_int) {
    let only = set([signal]);
    // SAFETY: raising a signal has no requirements.
    unsafe { libc::raise(signal) };
    change_held_back(SIG_UNBLOCK, &only);
    change_held_back(SIG_BLOCK, &only);
}

fn change_held_back(how: c_int, signals: &sigset_t) {
    // SAFETY: the set is valid, and the previous one isn't asked for.
    unsafe { libc::pthread_sigmask(how, signals, ptr::null_mut()) };
}

fn is_ignored(signal: c_int) -> bool {
    let mut current = MaybeUninit::<libc::sigaction>::uninit();
    // SAFETY: a null action changes nothing, and `current` is filled in if the call succeeds.
    unsafe {
        libc::sigaction(signal, ptr::null(), current.as_mut_ptr()) == 0
            && current.assume_init().sa_sigaction == SIG_IGN
    }
}

fn set(signals: impl IntoIterator<Item = c_int>) -> sigset_t {
    let mut set = MaybeUninit::uninit();
    // SAFETY: `sigemptyset` fills the set in, and can't fail for a valid pointer.
    let mut set = unsafe {
        libc::sigemptyset(set.as_mut_ptr());
        set.assume_init()
    };
    for signal in signals {
        // SAFETY: the set is valid.
        unsafe { libc::sigaddset(&raw mut set, signal) };
    }
    set
}

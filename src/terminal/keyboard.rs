use std::io::{self, IsTerminal, Stdin};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use std::{panic, thread};

use rustix::io::{Errno, ioctl_fionread, read, write};
use rustix::process::getpgrp;
use rustix::termios::{
    LocalModes, OptionalActions, QueueSelector, SpecialCodeIndex, Termios, tcflush, tcgetattr,
    tcgetpgrp, tcsetattr,
};

use super::clock::stop_clocks_around;

/// The modes to put back once keys are no longer read.
static CHANGED_FROM: Mutex<Option<Termios>> = Mutex::new(None);
static HAS_PANICKED: AtomicBool = AtomicBool::new(false);
static PAUSES: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Down,
    Enter,
    Left,
    Up,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Press {
    /// Nothing more will come, because the terminal is gone.
    Closed,
    Key(Key),
    /// No key that means anything was pressed for a moment.
    Nothing,
}

/// Reads single keys from standard input without showing them, until it's dropped. Ctrl+C and Ctrl+Z
/// still send their signals.
pub struct Keyboard {
    input: Stdin,
    /// What was read of a key so far.
    pending: Vec<u8>,
}

impl Keyboard {
    pub fn hold() -> io::Result<Self> {
        let input = io::stdin();
        if !input.is_terminal() {
            return Err(Errno::NOTTY.into());
        }
        Ok(Self {
            input,
            pending: Vec::new(),
        })
    }

    /// Whether keys go to converto now. They go to the shell after Ctrl+Z and `bg`.
    #[must_use]
    pub fn is_in_front(&self) -> bool {
        // It fails if the terminal doesn't control converto, which nothing else can then be using.
        tcgetpgrp(&self.input).map_or(true, |front| front == getpgrp())
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        // macOS keeps answering for the modes of a terminal that's gone, but refuses even an empty
        // write.
        tcgetattr(&self.input).is_err() || write(io::stderr(), &[]) == Err(Errno::IO)
    }

    /// Gets ready for a new question. Forgets what was typed so far, which can't have been meant for
    /// it.
    pub fn listen(&mut self) -> io::Result<()> {
        self.pending.clear();
        if self.is_in_front() && !self.is_closed() {
            self.change_modes()?;
            let _ = tcflush(&self.input, QueueSelector::IFlush);
        }
        Ok(())
    }

    pub fn read(&mut self) -> io::Result<Press> {
        const MOMENT: Duration = Duration::from_millis(20);

        if !self.is_in_front() {
            thread::sleep(MOMENT);
            return Ok(Press::Nothing);
        }
        if let Some(key) = take_key(&mut self.pending) {
            return Ok(Press::Key(key));
        }
        if self.is_closed() {
            return Ok(Press::Closed);
        }
        self.change_modes()?;
        // Never waits in a read, because a shell can change the modes back during one.
        if ioctl_fionread(&self.input)? == 0 {
            thread::sleep(MOMENT);
            return Ok(Press::Nothing);
        }
        let mut bytes = [0; 64];
        // Read directly, because the standard library keeps more in a buffer that can't be flushed.
        let read = match read(&self.input, &mut bytes) {
            // `bg` can come just before it.
            Err(Errno::IO) if !self.is_in_front() => 0,
            read => read?,
        };
        self.pending.extend_from_slice(&bytes[..read]);
        Ok(take_key(&mut self.pending).map_or(Press::Nothing, Press::Key))
    }

    /// Does nothing if they're still changed, or have to stay as they were because a panic is ending
    /// converto. A shell can put its own back just after `fg`.
    fn change_modes(&self) -> io::Result<()> {
        let mut changed_from = changed_from();
        if HAS_PANICKED.load(Ordering::SeqCst) {
            return Ok(());
        }
        let now = tcgetattr(&self.input)?;
        if !now.local_modes.contains(LocalModes::ICANON) && changed_from.is_some() {
            return Ok(());
        }
        let mut modes = now.clone();
        modes.local_modes -= LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN;
        // Without it, Ctrl+C would only be a key.
        modes.local_modes |= LocalModes::ISIG;
        // Its signal would end converto without putting the terminal back.
        modes.special_codes[SpecialCodeIndex::VQUIT] = libc::_POSIX_VDISABLE;
        modes.special_codes[SpecialCodeIndex::VMIN] = 0;
        modes.special_codes[SpecialCodeIndex::VTIME] = 0;
        changed_from.get_or_insert(now);
        set_modes(&modes)
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        release();
    }
}

/// Puts the terminal back as it was. Does nothing if that's already done.
pub fn release() {
    if let Some(before) = changed_from().take() {
        let _ = set_modes(&before);
    }
}

/// Puts the terminal back as it was before converto is paused. Reading a key changes it again, once
/// converto is in front.
pub fn release_around(pause: impl FnOnce()) {
    // Counted first, because everything else can continue before this does.
    PAUSES.fetch_add(1, Ordering::SeqCst);
    let mut changed_from = changed_from();
    if let Some(before) = changed_from.take() {
        let _ = set_modes(&before);
    }
    stop_clocks_around(pause);
}

/// How often converto was paused. A shell writes on the terminal each time.
#[must_use]
pub fn pauses() -> usize {
    PAUSES.load(Ordering::SeqCst)
}

/// Puts the terminal back before a panic is reported, since a panic can end converto without
/// dropping anything.
pub fn release_on_panic() {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |panic| {
        HAS_PANICKED.store(true, Ordering::SeqCst);
        release();
        report(panic);
        // Its message is below whatever was drawn, as a shell's is after a pause.
        PAUSES.fetch_add(1, Ordering::SeqCst);
    }));
}

fn changed_from() -> MutexGuard<'static, Option<Termios>> {
    CHANGED_FROM.lock().unwrap_or_else(PoisonError::into_inner)
}

fn set_modes(modes: &Termios) -> io::Result<()> {
    loop {
        match tcsetattr(io::stdin(), OptionalActions::Now, modes) {
            // Continuing after a pause can interrupt it.
            Err(Errno::INTR) => {}
            changed => return Ok(changed?),
        }
    }
}

/// Takes the first key out of what was read, along with anything before it that isn't one. Leaves
/// the start of a key whose rest hasn't arrived.
fn take_key(pending: &mut Vec<u8>) -> Option<Key> {
    const ESCAPE: u8 = b'\x1b';

    loop {
        let (length, key) = match pending.as_slice() {
            [] | [ESCAPE] | [ESCAPE, b'O'] => return None,
            [b'\n' | b'\r', ..] => (1, Some(Key::Enter)),
            [ESCAPE, b'O', name, ..] => (3, arrow(*name)),
            [ESCAPE, b'[', rest @ ..] => {
                let end = rest.iter().position(|byte| (b'@'..=b'~').contains(byte))?;
                (end + 3, arrow(rest[end]))
            }
            _ => (1, None),
        };
        pending.drain(..length);
        if key.is_some() {
            return key;
        }
    }
}

const fn arrow(name: u8) -> Option<Key> {
    match name {
        b'A' => Some(Key::Up),
        b'B' => Some(Key::Down),
        b'D' => Some(Key::Left),
        _ => None,
    }
}

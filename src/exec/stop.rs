use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Once stopped, keeps the commands that were given it from starting, without interrupting the run.
#[derive(Default)]
pub struct Stop {
    state: Mutex<State>,
    stopped: Condvar,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum State {
    CutShort,
    Finished,
    #[default]
    Going,
}

impl Stop {
    /// Stops the work before its own end, unless it has already ended.
    pub fn cut_short(&self) {
        self.end(State::CutShort);
    }

    /// Stops because there's nothing left to do.
    pub fn finish(&self) {
        self.end(State::Finished);
    }

    #[must_use]
    pub fn is_stopped(&self) -> bool {
        *self.lock() != State::Going
    }

    #[must_use]
    pub fn was_cut_short(&self) -> bool {
        *self.lock() == State::CutShort
    }

    /// Waits until it's stopped, or finishes once a time limit is up.
    pub fn finish_within(&self, limit: Duration) {
        let waited = self
            .stopped
            .wait_timeout_while(self.lock(), limit, |state| *state == State::Going);
        drop(waited.unwrap_or_else(PoisonError::into_inner));
        self.finish();
    }

    fn end(&self, how: State) {
        let mut state = self.lock();
        if *state == State::Going {
            *state = how;
        }
        self.stopped.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

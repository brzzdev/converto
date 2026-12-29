use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

static PAUSED: Mutex<Paused> = Mutex::new(Paused {
    before: Duration::ZERO,
    since: None,
});

/// How long converto has been paused for.
struct Paused {
    /// By every pause that's over.
    before: Duration,
    /// When the current pause began.
    since: Option<Instant>,
}

impl Paused {
    fn until(&self, now: Instant) -> Duration {
        let current = self.since.map(|since| now.saturating_duration_since(since));
        self.before + current.unwrap_or_default()
    }
}

/// Measures time from when it's started, leaving out any that converto is paused for.
pub struct Clock {
    paused_before: Duration,
    started: Instant,
}

impl Clock {
    #[must_use]
    pub fn start() -> Self {
        let paused = paused();
        let started = Instant::now();
        Self {
            paused_before: paused.until(started),
            started,
        }
    }

    #[must_use]
    pub fn elapsed(&self) -> Duration {
        // A pause can't begin while this is held, so none falls between reading the two.
        let paused = paused();
        let now = Instant::now();
        let paused = paused.until(now).saturating_sub(self.paused_before);
        now.duration_since(self.started).saturating_sub(paused)
    }
}

pub(super) fn stop_clocks_around(pause: impl FnOnce()) {
    // Set first, because everything else can continue before this does.
    paused().since = Some(Instant::now());
    pause();
    let mut paused = paused();
    paused.before = paused.until(Instant::now());
    paused.since = None;
}

fn paused() -> MutexGuard<'static, Paused> {
    PAUSED.lock().unwrap_or_else(PoisonError::into_inner)
}

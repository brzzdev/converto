use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use crate::exec::Exec;
use crate::tools::jxl;

/// As many pixels as three screenshots of a 6K display have. Looking for patches in all of them takes
/// about 6 GB of memory.
const MOST_PIXELS_AT_ONCE: u64 = 63_000_000;

/// Keeps the pictures that are searched for patches at the same time from filling the memory.
#[derive(Default)]
pub struct PatchSearches {
    ended: Condvar,
    /// Whether the installed `cjxl` finds patches in little enough memory.
    is_cheap: OnceLock<bool>,
    pixels: Mutex<u64>,
}

impl PatchSearches {
    /// Waits for other searches to end if need be. Gives nothing if `cjxl` would take too much memory.
    pub(super) fn start(&self, exec: &impl Exec, pixels: u64) -> Option<PatchSearch<'_>> {
        if !self
            .is_cheap
            .get_or_init(|| jxl::finds_patches_cheaply(exec))
        {
            return None;
        }
        let mut searched = self
            .ended
            .wait_while(self.pixels(), |searched| {
                *searched > 0 && *searched + pixels > MOST_PIXELS_AT_ONCE
            })
            .expect("nothing panics while holding it");
        *searched += pixels;
        Some(PatchSearch {
            pixels,
            searches: self,
        })
    }

    fn pixels(&self) -> MutexGuard<'_, u64> {
        self.pixels.lock().expect("nothing panics while holding it")
    }
}

pub(super) struct PatchSearch<'a> {
    pixels: u64,
    searches: &'a PatchSearches,
}

impl Drop for PatchSearch<'_> {
    fn drop(&mut self) {
        *self.searches.pixels() -= self.pixels;
        self.searches.ended.notify_all();
    }
}

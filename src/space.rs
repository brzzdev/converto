use std::io;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};

/// How much of any disk is never used.
const LARGEST_RESERVE: u64 = 1_000_000_000;
/// Smaller disks keep one part in this many instead.
const SMALLER_RESERVE_PARTS: u64 = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Disk {
    pub free: u64,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Room {
    Enough,
    Never,
    /// There may be once another file ends, because it may give back what it has written too.
    NotYet,
}

impl Disk {
    /// Reads the disk that a folder is on. Gives nothing if there's no telling, as on some network
    /// disks.
    #[must_use]
    pub fn around(folder: &Path) -> Option<Self> {
        read(folder).ok().filter(|disk| disk.size > 0)
    }

    /// Finds whether a file fits, given how much is set aside for others.
    #[must_use]
    pub fn room_for(self, needed: u64, set_aside: u64) -> Room {
        let reserve = LARGEST_RESERVE.min(self.size / SMALLER_RESERVE_PARTS);
        let wanted = needed.saturating_add(set_aside).saturating_add(reserve);
        if wanted <= self.free {
            Room::Enough
        } else if set_aside == 0 {
            Room::Never
        } else {
            Room::NotYet
        }
    }
}

#[cfg(target_os = "macos")]
fn read(folder: &Path) -> io::Result<Disk> {
    // `statvfs` counts blocks in 32 bits here, too few for the largest disks.
    let disk = rustix::fs::statfs(folder)?;
    let block = u64::from(disk.f_bsize);
    Ok(Disk {
        free: disk.f_bavail.saturating_mul(block),
        size: disk.f_blocks.saturating_mul(block),
    })
}

#[cfg(not(target_os = "macos"))]
fn read(folder: &Path) -> io::Result<Disk> {
    let disk = rustix::fs::statvfs(folder)?;
    Ok(Disk {
        free: disk.f_bavail.saturating_mul(disk.f_frsize),
        size: disk.f_blocks.saturating_mul(disk.f_frsize),
    })
}

/// Shares out the space on the disk that a folder is on.
pub struct Space<'a> {
    folder: &'a Path,
    freed: Condvar,
    set_aside: Mutex<u64>,
}

impl<'a> Space<'a> {
    #[must_use]
    pub fn new(folder: &'a Path) -> Self {
        Self {
            folder,
            freed: Condvar::new(),
            set_aside: Mutex::default(),
        }
    }

    /// Sets space aside for a file until what this gives is dropped, waiting for other files to end
    /// if need be. Gives nothing if the file doesn't fit even then.
    pub fn set_aside(&self, needed: u64) -> Option<SetAside<'_>> {
        let mut set_aside = self.lock();
        loop {
            let disk = Disk::around(self.folder);
            match disk.map_or(Room::Enough, |disk| disk.room_for(needed, *set_aside)) {
                Room::Enough => {
                    *set_aside += needed;
                    return Some(SetAside {
                        needed,
                        space: self,
                    });
                }
                Room::Never => return None,
                Room::NotYet => set_aside = self.wait_for_another_to_end(set_aside),
            }
        }
    }

    fn wait_for_another_to_end<'s>(&self, set_aside: MutexGuard<'s, u64>) -> MutexGuard<'s, u64> {
        self.freed
            .wait(set_aside)
            .expect("nothing panics while holding it")
    }

    fn lock(&self) -> MutexGuard<'_, u64> {
        self.set_aside
            .lock()
            .expect("nothing panics while holding it")
    }
}

pub struct SetAside<'a> {
    needed: u64,
    space: &'a Space<'a>,
}

impl Drop for SetAside<'_> {
    fn drop(&mut self) {
        *self.space.lock() -= self.needed;
        self.space.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;

    #[test]
    fn a_file_fits_only_beside_the_reserve_and_what_others_have_set_aside() {
        let large = |free| Disk {
            free,
            size: 1000 * GB,
        };
        let small = |free| Disk { free, size: 2 * GB };
        let reserve_of_small = GB / 10;

        for (disk, needed, set_aside, room) in [
            (large(4 * GB), 3 * GB, 0, Room::Enough),
            (large(4 * GB - 1), 3 * GB, 0, Room::Never),
            (large(6 * GB), 3 * GB, 2 * GB, Room::Enough),
            (large(6 * GB - 1), 3 * GB, 2 * GB, Room::NotYet),
            (large(GB), 3 * GB, 2 * GB, Room::NotYet),
            (small(GB + reserve_of_small), GB, 0, Room::Enough),
            (small(GB + reserve_of_small - 1), GB, 0, Room::Never),
        ] {
            assert_eq!(
                disk.room_for(needed, set_aside),
                room,
                "{needed} and {set_aside} on {disk:?}"
            );
        }
    }
}

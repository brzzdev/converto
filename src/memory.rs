use crate::cli::VideoFormat;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
/// The most to leave for the system and other programs.
const LARGEST_RESERVE: u64 = 3 * GIB;
/// The most that each image took in tests, with several converting at once.
const PER_IMAGE: u64 = GIB / 2;

/// What an encoder writes, and how much memory it does that with, which never changes the result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Encoder {
    pub format: VideoFormat,
    pub memory_use: MemoryUse,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryUse {
    /// Uses as much memory as makes it fastest.
    Ample,
    /// Uses less memory, but takes longer.
    Sparing,
}

impl Encoder {
    /// Works out the most memory it takes, with how `ffmpeg` is run here. Fitted to measurements from
    /// 720p to 4K. The source's bit depth barely matters, because the result always has 10 bits.
    const fn memory_needed(self, pixels: u64) -> u64 {
        let (fixed, per_pixel) = match (self.format, self.memory_use) {
            (VideoFormat::Av1, MemoryUse::Ample) => (320 * MIB, 980),
            (VideoFormat::Av1, MemoryUse::Sparing) => (320 * MIB, 440),
            (VideoFormat::H265, MemoryUse::Ample) => (640 * MIB, 920),
            (VideoFormat::H265, MemoryUse::Sparing) => (640 * MIB, 880),
        };
        pixels.saturating_mul(per_pixel).saturating_add(fixed)
    }
}

/// The memory of a computer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Memory {
    /// In bytes, whether or not it's in use.
    pub installed: u64,
}

impl Memory {
    /// Gives as much as there could be if there's no telling.
    #[must_use]
    pub fn of_this_computer() -> Self {
        // SAFETY: it only reads a number.
        let read = |name| u64::try_from(unsafe { libc::sysconf(name) }).ok();
        let installed = read(libc::_SC_PHYS_PAGES)
            .zip(read(libc::_SC_PAGESIZE))
            .map(|(pages, size)| pages.saturating_mul(size));
        Self {
            installed: installed.unwrap_or(u64::MAX),
        }
    }

    /// Chooses how to write a format, given how many pixels are in each frame.
    #[must_use]
    pub fn encoder(self, format: VideoFormat, pixels: u64) -> Encoder {
        let fastest = Encoder {
            format,
            memory_use: MemoryUse::Ample,
        };
        if self.fits(fastest.memory_needed(pixels)) {
            return fastest;
        }
        Encoder {
            format,
            memory_use: MemoryUse::Sparing,
        }
    }

    /// Whether a video leaves enough for some images to be converted beside it, without having to
    /// save memory itself.
    #[must_use]
    pub fn fits_images_beside(self, format: VideoFormat, pixels: u64, images: usize) -> bool {
        let fastest = Encoder {
            format,
            memory_use: MemoryUse::Ample,
        };
        let images = PER_IMAGE.saturating_mul(images as u64);
        self.fits(fastest.memory_needed(pixels).saturating_add(images))
    }

    /// Finds whether a video probably takes more memory than there is for it, even on its own.
    #[must_use]
    pub fn shortage(self, format: VideoFormat, pixels: u64) -> Option<LowMemory> {
        let needed_by = |format| self.encoder(format, pixels).memory_needed(pixels);
        let needed = needed_by(format);
        if self.fits(needed) {
            return None;
        }
        let needed_by_av1 = needed_by(VideoFormat::Av1);
        Some(LowMemory {
            format,
            installed: self.installed,
            needed,
            needed_by_av1: self.fits(needed_by_av1).then_some(needed_by_av1),
        })
    }

    fn fits(self, needed: u64) -> bool {
        // With less than 8 GB, they have to make do with the same share of it.
        let reserve = LARGEST_RESERVE.min(self.installed / 8 * 3);
        needed.saturating_add(reserve) <= self.installed
    }
}

/// The largest video probably takes more memory than there is for it. All sizes are in bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LowMemory {
    pub format: VideoFormat,
    pub installed: u64,
    pub needed: u64,
    /// Nothing if that wouldn't fit either, or `ffmpeg` can't write it.
    pub needed_by_av1: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_4k_video_is_too_large_for_h265_with_8_gb_but_a_1080p_one_leaves_room_for_images() {
        use MemoryUse::{Ample, Sparing};
        use VideoFormat::{Av1, H265};

        const IMAGES: usize = 2;
        const HD: u64 = 1280 * 720;
        const FULL_HD: u64 = 1920 * 1080;
        const UHD: u64 = 3840 * 2160;

        for (gb, format, pixels, is_low, memory_use, leaves_room) in [
            (4, H265, HD, false, Ample, true),
            (8, H265, UHD, true, Sparing, false),
            (8, Av1, UHD, false, Sparing, false),
            (8, H265, FULL_HD, false, Ample, true),
            (8, Av1, FULL_HD, false, Ample, true),
            (16, H265, UHD, false, Ample, true),
            (16, Av1, UHD, false, Ample, true),
        ] {
            let memory = Memory {
                installed: gb * GIB,
            };
            let encoder = memory.encoder(format, pixels);
            let low = memory.shortage(format, pixels);
            let case = format!("{gb} GB, {format:?}, {pixels}: {low:?}");

            assert_eq!(low.is_some(), is_low, "{case}");
            assert!(low.is_none_or(|low| low.needed_by_av1.is_some()), "{case}");
            assert_eq!(encoder.memory_use, memory_use, "{case}");
            let fits = memory.fits_images_beside(format, pixels, IMAGES);
            assert_eq!(fits, leaves_room, "{case}");
        }
    }
}

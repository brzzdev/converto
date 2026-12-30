use std::ffi::CStr;
use std::fs::Metadata;
use std::io;
use std::os::macos::fs::MetadataExt;
use std::path::Path;

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSNumber, NSURL, NSURLIsPackageKey};
use rustix::fs::statfs;

// From `sys/stat.h`.
const SF_DATALESS: u32 = 0x4000_0000;
const UF_HIDDEN: u32 = 0x8000;

pub fn is_hidden(metadata: &Metadata) -> bool {
    metadata.st_flags() & UF_HIDDEN != 0
}

pub fn is_only_in_cloud(metadata: &Metadata) -> bool {
    metadata.st_flags() & SF_DATALESS != 0
}

/// Whether the disk that a file is on never gives it another number while it stays there.
pub fn keeps_identities(file: &Path) -> io::Result<bool> {
    let disk = statfs(file)?;
    // SAFETY: the system ends it with a null.
    let format = unsafe { CStr::from_ptr(disk.f_fstypename.as_ptr()) };
    Ok([c"apfs", c"hfs"].contains(&format))
}

/// Whether macOS shows a folder as if it were a single file.
pub fn is_package(folder: &Path) -> bool {
    autoreleasepool(|_| {
        let url = NSURL::from_directory_path(folder)?;
        let mut value = None;
        // SAFETY: Foundation sets `value` to an object that it hands over, whose type is checked.
        unsafe { url.getResourceValue_forKey_error(&mut value, NSURLIsPackageKey) }.ok()?;
        Some(value?.downcast::<NSNumber>().ok()?.as_bool())
    })
    .unwrap_or(false)
}

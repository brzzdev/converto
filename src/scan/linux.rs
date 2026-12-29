use std::fs::Metadata;
use std::io;
use std::path::Path;

use rustix::fs::statfs;

const ZFS_SUPER_MAGIC: i64 = 0x2FC1_2FC1;

/// Whether the disk that a file is on never gives it another number while it stays there.
pub fn keeps_identities(file: &Path) -> io::Result<bool> {
    let disk = statfs(file)?;
    Ok([
        libc::BTRFS_SUPER_MAGIC,
        libc::EXT4_SUPER_MAGIC,
        libc::F2FS_SUPER_MAGIC,
        libc::OVERLAYFS_SUPER_MAGIC,
        libc::TMPFS_MAGIC,
        libc::XFS_SUPER_MAGIC,
        ZFS_SUPER_MAGIC,
    ]
    .contains(&disk.f_type))
}

pub const fn is_hidden(_: &Metadata) -> bool {
    false
}

pub const fn is_only_in_cloud(_: &Metadata) -> bool {
    false
}

pub const fn is_package(_: &Path) -> bool {
    false
}

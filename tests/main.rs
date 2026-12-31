//! Every test in one program, which compiles once and keeps all the processors busy to the end. Cargo runs
//! no other file in this folder, so a new one needs a `mod` line here.

#![expect(
    clippy::disallowed_methods,
    reason = "the tests delete folders of their own, and only converto has to outlive a disk"
)]

mod completions;
#[cfg(target_os = "macos")]
#[path = "support/disk.rs"]
mod disk;
#[path = "support/files.rs"]
mod files;
mod folder;
mod installed_tools;
#[path = "support/lettering.rs"]
mod lettering;
#[path = "support/live_photos.rs"]
mod live_photos;
#[path = "support/missing.rs"]
mod missing;
mod one_image;
mod one_video;
#[path = "support/screen.rs"]
mod screen;
#[path = "support/terminal.rs"]
mod terminal;
#[path = "support/tools.rs"]
mod tools;
mod trash;
#[path = "support/videos.rs"]
mod videos;
mod warnings;

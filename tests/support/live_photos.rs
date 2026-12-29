use std::path::PathBuf;

use crate::files::Folder;
use crate::videos::{CLIP, H264};

pub const IDENTIFIER: &str = "0E4C2F5B-6A1D-4B7E-9C3F-8D2A1B0C9E7F";

/// Generates a video, with the identifier of a Live Photo if there's one given.
pub fn live_photo_video(folder: &Folder, name: &str, identifier: Option<&str>) -> PathBuf {
    let identifier =
        identifier.map(|identifier| format!("com.apple.quicktime.content.identifier={identifier}"));
    let mut args: Vec<_> = H264.split(' ').collect();
    args.extend(["-movflags", "use_metadata_tags"]);
    if let Some(identifier) = &identifier {
        args.extend(["-metadata", identifier]);
    }
    folder.generate(CLIP, &args, name)
}

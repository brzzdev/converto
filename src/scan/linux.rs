use std::fs::Metadata;
use std::path::Path;

pub const fn is_hidden(_: &Metadata) -> bool {
    false
}

pub const fn is_only_in_cloud(_: &Metadata) -> bool {
    false
}

pub const fn is_package(_: &Path) -> bool {
    false
}

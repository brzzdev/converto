use std::io::{self, BufWriter, ErrorKind, Write};
use std::path::Path;

use super::{
    describe_found, describe_left_behind, describe_low_space, file_name, files, kinds, name_in,
    write_not_opened, write_unreadable_folders,
};
use crate::cli::Originals;
use crate::cli::estimating::{Estimating, LITTLE_OR_NOTHING, Shown};
use crate::estimate::Estimates;
use crate::run::{Fate, Listing, Notice};
use crate::terminal::text::printable;

#[must_use]
pub fn describe_notice(notice: &Notice) -> String {
    match notice {
        Notice::Found(found) => format!("{}.", describe_found(found)),
        Notice::LeftBehind(left) => describe_left_behind(left),
        Notice::SpaceIsLow(low) => describe_low_space(low),
    }
}

/// Writes what would happen to each file, one to a line. Whoever reads the list can stop partway,
/// as `head` does.
pub fn list(listing: &Listing, output: &mut impl Write) -> io::Result<()> {
    let mut output = BufWriter::new(output);
    let written = listing
        .files
        .iter()
        .try_for_each(|(path, fate)| {
            let line = describe_fate(listing, path, fate);
            writeln!(output, "{}", printable(&line))
        })
        .and_then(|()| output.flush());
    // Dropping it instead would try to write what's left again.
    drop(output.into_parts());
    match written {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        written => written,
    }
}

fn describe_fate(listing: &Listing, path: &Path, fate: &Fate) -> String {
    let name = |path: &Path| match &listing.folder {
        Some(folder) => {
            let path = path.strip_prefix(&folder.results).unwrap_or(path);
            name_in(&folder.path, path).to_string()
        }
        None => file_name(path),
    };
    let (what, why) = match fate {
        Fate::Become(result) => ("convert", format!(" → {}", name(result))),
        Fate::Fail(failure) => ("fail", format!(", because {failure}")),
        Fate::Skip(reason) => ("skip", format!(", because {reason}")),
    };
    format!("would {what:7}  {}{why}", name(path))
}

/// Writes what the list adds up to, with an estimate if any images would be converted.
pub fn conclude(
    listing: &Listing,
    estimates: Option<Estimates>,
    output: &mut impl Write,
) -> io::Result<()> {
    writeln!(output)?;
    if let Some(folder) = &listing.folder {
        write_not_opened(folder, output)?;
        write_unreadable_folders(folder, output)?;
    }
    writeln!(output, "{}", count(listing))?;
    if listing.images.files > 0 {
        writeln!(output, "{}", describe_saving(listing, estimates))?;
    }
    if listing.videos > 0 {
        writeln!(output, "There's no estimate for videos.")?;
    }
    let mut fates = listing.files.iter().map(|(_, fate)| fate);
    if fates.any(|fate| matches!(fate, Fate::Become(_))) {
        let mut folder = listing.folder.iter();
        if let Some(folder) = folder.find(|folder| folder.choices.originals == Originals::Keep) {
            let results = printable(&file_name(&folder.results));
            writeln!(output, "The results would go in “{results}”.")?;
        }
        writeln!(
            output,
            "converto can't tell which results will be too large to keep until it converts them."
        )?;
    }
    writeln!(output, "Nothing was changed.")
}

fn count(listing: &Listing) -> String {
    if let (Some(folder), []) = (&listing.folder, listing.files.as_slice()) {
        return format!("No {} here.", kinds(folder.choices));
    }
    let (mut converted, mut failed, mut skipped) = (0, 0, 0);
    for (_, fate) in &listing.files {
        match fate {
            Fate::Become(_) => converted += 1,
            Fate::Fail(_) => failed += 1,
            Fate::Skip(_) => skipped += 1,
        }
    }
    let counts = [
        (converted, "would be converted"),
        (skipped, "would be skipped"),
        (failed, "would fail"),
    ];
    let counts = counts.into_iter().filter(|&(count, _)| count > 0);
    let counts: Vec<_> = counts
        .map(|(count, what)| format!("{} {what}", files(count, "file")))
        .collect();
    format!("{}.", counts.join(", "))
}

fn describe_saving(listing: &Listing, estimates: Option<Estimates>) -> String {
    let images = listing.images;
    let estimating = Estimating::Done(estimates);
    let about = estimating.describe(images);
    let what = if images.files == 1 {
        "the image"
    } else {
        "the images"
    };
    match listing
        .choices
        .images
        .and_then(|format| estimating.beside(format))
    {
        Some(Shown::Range { saving, size }) => {
            format!("Converting {what} {saving}, and leaves {size}. {about}")
        }
        Some(Shown::LittleOrNothing) => {
            format!("Converting {what} {LITTLE_OR_NOTHING}. {about}")
        }
        Some(Shown::Measuring) | None => about,
    }
}

use std::io::{self, BufWriter, ErrorKind, Write};
use std::path::Path;

use super::page::{Look, Page, RAIL_END};
use super::summary::{
    LOSSLESS_BY_DEFAULT, NOTHING, not_opened, nothing_found, one_or_many, write_not_opened,
    write_unreadable_folders,
};
use super::{
    describe_format, describe_found, describe_left_behind, describe_low_memory, describe_low_space,
    file_name, files, name_in, on_one_line,
};
use crate::cli::Originals;
use crate::cli::estimating::{Estimating, LITTLE_OR_NOTHING, Shown};
use crate::estimate::Estimates;
use crate::plan::SkipReason;
use crate::run::{Fate, Listing, Notice};
use crate::scan::ImageGroup;
use crate::terminal::text::{Style, printable};

#[must_use]
pub fn describe_notice(notice: &Notice) -> String {
    match notice {
        Notice::Found(found) => format!("{}.", describe_found(found)),
        Notice::LeftBehind(left) => on_one_line(describe_left_behind(left), left.waiting()),
        Notice::MemoryIsLow(low) => describe_low_memory(low),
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
    let really = match (fate, listing.misnamed.get(path)) {
        (Fate::Skip(reason), Some(&format)) if reason.reports_misnamed() => {
            format!(" (really {})", describe_format(format, 1))
        }
        _ => String::new(),
    };
    let (what, why) = match fate {
        Fate::Become(result) => ("convert", format!(" → {}", name(result))),
        Fate::Download => ("download", ", and then convert if it can be".to_owned()),
        Fate::Fail(failure) => ("fail", format!(", because {failure}")),
        Fate::Leave => ("leave", format!(", because {}", SkipReason::OnlyInCloud)),
        Fate::Skip(reason) => ("skip", format!(", because {reason}")),
    };
    let renamed = match (fate, listing.renames.get(path)) {
        (Fate::Skip(_), Some(Ok(renamed))) => {
            format!(". It would be renamed to “{}”", file_name(renamed))
        }
        (Fate::Skip(_), Some(Err(reason))) => format!(". It would keep its name, because {reason}"),
        (Fate::Become(_), Some(Ok(renamed))) => format!(
            ". If its result isn't kept, it would be renamed to “{}”",
            file_name(renamed)
        ),
        _ => String::new(),
    };
    format!("would {what:8}  {}{really}{why}{renamed}", name(path))
}

/// Writes what the list adds up to, with an estimate if any images would be converted.
pub fn conclude(
    listing: &Listing,
    estimates: [Option<Estimates>; ImageGroup::ALL.len()],
    look: Look,
    output: &mut impl Write,
) -> io::Result<()> {
    let mut page = Page::new(look);
    if let Some(folder) = &listing.folder {
        write_unreadable_folders(&mut page, folder);
    }
    page.say_at(NOTHING, Some(Style::Bold), &count(listing));
    let skipped = listing.files.iter();
    let skipped = skipped.filter(|(_, fate)| matches!(fate, Fate::Skip(_)));
    let renamed = skipped
        .filter(|(path, _)| matches!(listing.renames.get(path), Some(Ok(_))))
        .count();
    if renamed > 0 {
        let renamed = files(renamed, "file");
        page.say_wrapped(0, None, &format!("{renamed} would be renamed."));
    }
    if listing.lossless_by_default > 0 {
        let pictures = one_or_many(
            listing.lossless_by_default,
            "The TIFF or BMP",
            "TIFFs and BMPs",
        );
        let would = format!("{pictures} would become {LOSSLESS_BY_DEFAULT}.");
        page.say_wrapped(0, None, &would);
    }
    for (group, estimates) in ImageGroup::ALL.into_iter().zip(estimates) {
        if listing.images[group as usize].files > 0 {
            page.say_wrapped(0, None, &describe_saving(listing, group, estimates));
        }
    }
    if listing.videos > 0 {
        let videos = one_or_many(listing.videos, "the video", "videos");
        page.say_wrapped(0, None, &format!("There's no estimate for {videos}."));
    }
    let fates = || listing.files.iter().map(|(_, fate)| fate);
    let downloads = fates()
        .filter(|fate| matches!(fate, Fate::Download))
        .count();
    if downloads > 0 {
        let files = one_or_many(downloads, "the file that's", "files that are");
        let unknown = format!("There's no estimate for {files} only in the cloud.");
        page.say_wrapped(0, None, &unknown);
    }
    let results = downloads
        + fates()
            .filter(|fate| matches!(fate, Fate::Become(_)))
            .count();
    if results > 0 {
        let mut folder = listing.folder.iter();
        if let Some(folder) = folder.find(|folder| folder.choices.originals == Originals::Keep) {
            let noun = one_or_many(results, "result", "results");
            let place = format!("The {noun} would go in “{}”.", file_name(&folder.results));
            page.say_wrapped(0, None, &place);
        }
        let unknown = one_or_many(
            results,
            "converto can't tell if the result will be too large to keep until it converts the file.",
            "converto can't tell which results will be too large to keep until it converts them.",
        );
        page.say_wrapped(0, None, unknown);
    }
    if let Some(folder) = &listing.folder
        && not_opened(folder) > 0
    {
        page.leave_a_line();
        write_not_opened(&mut page, folder);
    }
    page.leave_a_line();
    page.say_at((Style::Grey, RAIL_END), None, "Nothing was changed.");
    writeln!(output, "\n{}", page.lines.join("\n"))
}

fn count(listing: &Listing) -> String {
    if let (Some(folder), []) = (&listing.folder, listing.files.as_slice()) {
        return nothing_found(folder);
    }
    let (mut converted, mut downloaded, mut failed, mut left, mut skipped) = (0, 0, 0, 0, 0);
    for (_, fate) in &listing.files {
        match fate {
            Fate::Become(_) => converted += 1,
            Fate::Download => downloaded += 1,
            Fate::Fail(_) => failed += 1,
            Fate::Leave => left += 1,
            Fate::Skip(_) => skipped += 1,
        }
    }
    let counts = [
        (converted, "would be converted"),
        (downloaded, "would be downloaded"),
        (left, "would be left in the cloud"),
        (skipped, "would be skipped"),
        (failed, "would fail"),
    ];
    let counts = counts.into_iter().filter(|&(count, _)| count > 0);
    let counts: Vec<_> = counts
        .map(|(count, what)| format!("{} {what}", files(count, "file")))
        .collect();
    counts.join(", ")
}

/// Names the images in the group of TIFFs and BMPs, which can hold nothing but marked results.
const fn describe_tiffs_and_bmps(listing: &Listing) -> &'static str {
    let files = listing.images[ImageGroup::TiffsAndBmps as usize].files;
    if listing.marked_results == files {
        return one_or_many(
            files,
            "the lossless JPEG XL made from a TIFF or BMP",
            "the lossless JPEG XLs made from TIFFs or BMPs",
        );
    }
    one_or_many(files, "the TIFF or BMP", "the TIFFs and BMPs")
}

fn describe_saving(listing: &Listing, group: ImageGroup, estimates: Option<Estimates>) -> String {
    let images = listing.images[group as usize];
    let estimating = Estimating::Done(estimates);
    let about = estimating.describe(images);
    let is_only_group = listing
        .images
        .iter()
        .filter(|images| images.files > 0)
        .count()
        == 1;
    let image = one_or_many(images.files, "the image", "the images");
    let what = match group {
        _ if is_only_group => image.to_owned(),
        ImageGroup::Others => format!("{image} apart from {}", describe_tiffs_and_bmps(listing)),
        ImageGroup::TiffsAndBmps => describe_tiffs_and_bmps(listing).to_owned(),
    };
    let format = listing.choices.image_format(group);
    match format.and_then(|format| estimating.beside(format)) {
        Some(Shown::Range { saving, size }) => {
            format!("Converting {what} {saving}, and leaves {size}. {about}")
        }
        Some(Shown::LittleOrNothing) => {
            format!("Converting {what} {LITTLE_OR_NOTHING}. {about}")
        }
        Some(Shown::Measuring) | None => about,
    }
}

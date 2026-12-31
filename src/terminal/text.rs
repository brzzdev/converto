use std::ffi::OsStr;
use std::mem;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const ESCAPE: char = '\x1b';
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Style {
    Blue,
    Bold,
    BoldBlue,
    BoldGreen,
    Cyan,
    Green,
    Grey,
    Magenta,
    Red,
    Yellow,
}

impl Style {
    const fn code(self) -> &'static str {
        match self {
            Self::Blue => "34",
            Self::Bold => "1",
            Self::BoldBlue => "1;34",
            Self::BoldGreen => "1;32",
            Self::Cyan => "36",
            Self::Green => "32",
            Self::Grey => "90",
            Self::Magenta => "35",
            Self::Red => "31",
            Self::Yellow => "33",
        }
    }
}

/// Styles text with the terminal's own colours, or leaves it plain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Paint {
    Coloured,
    Plain,
}

impl Paint {
    /// Chooses by the environment's `NO_COLOR`, for a terminal that can be drawn on.
    #[must_use]
    pub fn new(no_color: Option<&OsStr>) -> Self {
        if no_color.is_some_and(|value| !value.is_empty()) {
            Self::Plain
        } else {
            Self::Coloured
        }
    }

    #[must_use]
    pub fn paint(self, style: Style, text: &str) -> String {
        if self == Self::Plain || text.is_empty() {
            return text.to_owned();
        }
        format!("{ESCAPE}[{}m{text}{ESCAPE}[0m", style.code())
    }
}

/// What turns while something is happening, given how many times it has been drawn.
#[must_use]
pub const fn spinner(frame: usize) -> &'static str {
    SPINNER[frame % SPINNER.len()]
}

/// How many columns some text takes up, leaving out its colours. Terminals disagree about joined
/// characters, so it gives the most that any would use.
#[must_use]
pub fn width(text: &str) -> usize {
    let plain = without_styles(text);
    let apart = plain.chars().filter_map(UnicodeWidthChar::width).sum();
    plain.width().max(apart)
}

fn without_styles(text: &str) -> String {
    let mut pieces = text.split(ESCAPE);
    let mut plain = pieces.next().unwrap_or_default().to_owned();
    for piece in pieces {
        plain += piece.split_once('m').map_or(piece, |(_, rest)| rest);
    }
    plain
}

/// Breaks text into printable lines between its words, and inside a word only if it's too long for a
/// line of its own.
#[must_use]
pub fn wrap(text: &str, columns: usize) -> Vec<String> {
    let columns = columns.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in printable(text).split(' ') {
        if line.is_empty() {
            word.clone_into(&mut line);
        } else if width(&line) + 1 + width(word) <= columns {
            line += " ";
            line += word;
        } else {
            lines.push(mem::replace(&mut line, word.to_owned()));
        }
        while let Some(rest) = split_off(&mut line, columns) {
            lines.push(mem::replace(&mut line, rest));
        }
    }
    lines.push(line);
    lines
}

/// Takes what doesn't fit off the end of a line.
fn split_off(line: &mut String, columns: usize) -> Option<String> {
    if width(line) <= columns {
        return None;
    }
    let start = start_that_fits(line, columns).len();
    let first = line.chars().next().map_or(0, char::len_utf8);
    Some(line.split_off(start.max(first))).filter(|rest| !rest.is_empty())
}

fn start_that_fits(text: &str, columns: usize) -> &str {
    let ends = text.char_indices().map(|(start, _)| start);
    let end = ends
        .take_while(|&end| width(&text[..end]) <= columns)
        .last();
    &text[..end.unwrap_or(0)]
}

/// Shortens a name in the middle until it fits, which keeps its extension.
#[must_use]
pub fn fit(name: &str, columns: usize) -> String {
    const LONGEST_END: usize = 9;
    const SHORTEST_WITH_AN_END: usize = 8;

    let name = printable(name);
    if width(&name) <= columns {
        return name;
    }
    let end = if columns < SHORTEST_WITH_AN_END {
        0
    } else {
        LONGEST_END.min(columns / 3)
    };
    let end = name
        .char_indices()
        .map(|(start, _)| &name[start..])
        .find(|rest| width(rest) <= end)
        .unwrap_or_default();
    let start = start_that_fits(&name, columns.saturating_sub(width(end) + 1));
    format!("{start}…{end}")
}

/// Replaces characters in a name that would move the cursor, change the terminal, or reorder text.
#[must_use]
pub fn printable(name: &str) -> String {
    name.replace(is_unprintable, "\u{fffd}")
}

#[must_use]
pub fn is_unprintable(character: char) -> bool {
    character.is_control() || reorders_text(character)
}

/// Whether Unicode gives it the property `Bidi_Control`.
const fn reorders_text(character: char) -> bool {
    matches!(
        character,
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_wraps_and_names_shorten_by_the_columns_they_take_up() {
        assert_eq!(
            wrap("Looks the same. Opens almost everywhere", 16),
            ["Looks the same.", "Opens almost", "everywhere"]
        );
        assert_eq!(wrap("旅行の写真 a", 4), ["旅行", "の写", "真 a"]);
        assert_eq!(
            wrap("two\nlines\x1b[2J", 16),
            ["two\u{fffd}lines\u{fffd}[2J"]
        );
        // Shown as it is, the end of this one would read `exe.jpg`.
        assert_eq!(printable("beach\u{202e}gpj.exe"), "beach\u{fffd}gpj.exe");

        for (name, columns, fitted) in [
            ("IMG_1.jpg", 9, "IMG_1.jpg"),
            ("a-long-name-for-a-photo.jpg", 18, "a-long-name…to.jpg"),
            ("旅行の写真.jpg", 10, "旅行の…jpg"),
            (
                "two\nlines\x1b[2J.jpg",
                30,
                "two\u{fffd}lines\u{fffd}[2J.jpg",
            ),
        ] {
            let shortened = fit(name, columns);
            assert_eq!(shortened, fitted);
            assert!(width(&shortened) <= columns, "{shortened}");
        }
    }
}

use crate::terminal::text::{Paint, Style, printable, width, wrap};

const RAIL: &str = "│";
pub const RAIL_END: &str = "└";
const RAIL_COLUMNS: usize = 3;
const WIDEST: usize = 96;
/// In anything narrower, what goes on the right moves to a line of its own.
pub const NARROWEST_FOR_TWO_SIDES: usize = 60;

/// How lines suit what they're written to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Look {
    /// Lines of any length without a rail, for a file or another program.
    Plain,
    Terminal {
        columns: usize,
        paint: Paint,
    },
}

/// Something to put in place of the rail, such as `◆`.
pub type Mark = (Style, &'static str);

/// Lines beside a rail.
#[derive(Debug)]
pub struct Page {
    /// How many there are beside the rail.
    pub columns: usize,
    pub lines: Vec<String>,
    pub look: Look,
    pub paint: Paint,
}

impl Page {
    pub fn new(look: Look) -> Self {
        let (columns, paint) = match look {
            Look::Plain => (usize::MAX, Paint::Plain),
            Look::Terminal { columns, paint } => {
                let columns = columns.min(WIDEST).saturating_sub(RAIL_COLUMNS).max(1);
                (columns, paint)
            }
        };
        Self {
            columns,
            lines: Vec::new(),
            look,
            paint,
        }
    }

    /// Writes one line that fits.
    pub fn say(&mut self, line: &str) {
        let rail = match self.look {
            Look::Plain => " ".to_owned(),
            Look::Terminal { .. } => format!("{} ", self.paint.paint(Style::Grey, RAIL)),
        };
        self.lines.push(format!("{rail} {line}"));
    }

    pub fn say_on_both_sides(&mut self, left: &str, right: &str) {
        let between = self.columns.saturating_sub(width(left) + width(right));
        self.say(&format!("{left}{}{right}", " ".repeat(between)));
    }

    /// Writes plain text on as many lines as it takes.
    pub fn say_wrapped(&mut self, indent: usize, style: Option<Style>, text: &str) {
        for line in self.wrapped(indent, style, text) {
            self.say(&format!("{}{line}", " ".repeat(indent)));
        }
    }

    pub fn leave_a_line(&mut self) {
        let empty = self.empty_line();
        self.lines.push(empty);
    }

    pub fn take_out_empty_lines(&mut self) {
        let empty = self.empty_line();
        self.lines.retain(|line| *line != empty);
    }

    fn empty_line(&self) -> String {
        match self.look {
            Look::Plain => String::new(),
            Look::Terminal { .. } => self.paint.paint(Style::Grey, RAIL),
        }
    }

    pub fn say_at(&mut self, mark: Mark, style: Option<Style>, text: &str) {
        let lines = self.wrapped(0, style, text);
        self.say_lines_at(mark, &lines);
    }

    /// Writes plain text as one sentence with a mark in place of the rail. Its pieces have their own
    /// colours if they fit on one line.
    pub fn say_pieces_at(&mut self, mark: Mark, pieces: &[(Style, &str)]) {
        let texts: Vec<_> = pieces.iter().map(|&(_, text)| text).collect();
        let sentence = texts.join(" ");
        if width(&sentence) > self.columns {
            self.say_at(mark, Some(Style::Bold), &sentence);
            return;
        }
        let pieces = pieces.iter();
        let painted: Vec<_> = pieces
            .map(|(style, text)| self.paint.paint(*style, text))
            .collect();
        self.say_lines_at(mark, &[painted.join(" ")]);
    }

    pub fn end_rail(&mut self) {
        if let Look::Terminal { .. } = self.look {
            self.lines.push(self.paint.paint(Style::Grey, RAIL_END));
        }
    }

    /// Wraps plain text to lines that leave room for an indent.
    pub fn wrapped(&self, indent: usize, style: Option<Style>, text: &str) -> Vec<String> {
        let lines = match self.look {
            Look::Plain => vec![printable(text)],
            Look::Terminal { .. } => wrap(text, self.columns.saturating_sub(indent)),
        };
        let Some(style) = style else {
            return lines;
        };
        let lines = lines.iter();
        lines.map(|line| self.paint.paint(style, line)).collect()
    }

    fn say_lines_at(&mut self, (style, mark): Mark, lines: &[String]) {
        let Some((first, rest)) = lines.split_first() else {
            return;
        };
        self.lines.push(match self.look {
            Look::Plain => first.clone(),
            Look::Terminal { .. } => format!("{}  {first}", self.paint.paint(style, mark)),
        });
        for line in rest {
            self.say(line);
        }
    }
}

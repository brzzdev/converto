use super::estimating::{LITTLE_OR_NOTHING, Shown};
use super::questions::{Choice, Question};
use crate::terminal::Size;
use crate::terminal::text::{Paint, Style, fit, width, wrap};

const WIDEST: usize = 96;
/// Terminals narrower than this have no room for a column of subjects.
const NARROWEST_WITH_SUBJECTS: usize = 53;
/// Terminals narrower than this have no room for an estimate beside its format.
const NARROWEST_WITH_ESTIMATES: usize = 70;
/// Terminals narrower than this have no room for a saving beside an answer.
const NARROWEST_WITH_SAVINGS: usize = 64;
const SUBJECT_WIDTH: usize = 18;
const RAIL: &str = "│";
const RAIL_WIDTH: usize = 3;

/// Whether there's an earlier question to go back to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WayBack {
    None,
    Open,
}

/// Lays out lines for how wide the terminal is.
#[derive(Clone, Copy)]
pub struct Page {
    /// How many columns there are beside the rail.
    columns: usize,
    paint: Paint,
}

impl Page {
    pub fn new(size: Size, paint: Paint) -> Self {
        Self {
            columns: size.columns.min(WIDEST).saturating_sub(RAIL_WIDTH).max(1),
            paint,
        }
    }

    pub fn header(&self, target: &str) -> Vec<String> {
        const NAME: &str = "converto";
        const GAP: &str = "  ";
        vec![
            String::new(),
            format!(
                "{}{GAP}{}{GAP}{}",
                self.paint.paint(Style::Grey, "┌"),
                self.paint.paint(Style::BoldBlue, NAME),
                self.paint.paint(
                    Style::Grey,
                    &fit(target, self.columns.saturating_sub(NAME.len() + GAP.len()))
                ),
            ),
            self.rail(),
        ]
    }

    pub fn rail(&self) -> String {
        self.paint.paint(Style::Grey, RAIL)
    }

    fn beside_rail(&self, text: &str) -> String {
        format!("{}  {text}", self.rail())
    }

    pub fn end(&self, text: &str) -> String {
        let end = self.paint.paint(Style::Grey, "└");
        if text.is_empty() {
            return end;
        }
        format!("{end}  {text}")
    }

    /// Wraps some text after a mark.
    pub fn node(&self, mark: &str, text: &str, style: Option<Style>) -> Vec<String> {
        let lines = wrap(text, self.columns).into_iter().enumerate();
        lines
            .map(|(number, line)| {
                let line =
                    style.map_or_else(|| line.clone(), |style| self.paint.paint(style, &line));
                if number == 0 {
                    format!("{mark}  {line}")
                } else {
                    self.beside_rail(&line)
                }
            })
            .collect()
    }

    /// Says what takes a while.
    pub fn wait(&self, text: &str) -> Vec<String> {
        let mark = self.paint.paint(Style::Grey, "◇");
        self.node(&mark, text, Some(Style::Grey))
    }

    pub fn answer(
        &self,
        subject: &str,
        answer: &str,
        saving: Option<&str>,
        notes: &[String],
    ) -> Vec<String> {
        let has_column = self.columns + RAIL_WIDTH >= NARROWEST_WITH_SUBJECTS;
        let (subject, indent) = if has_column {
            (format!("{subject:SUBJECT_WIDTH$}"), SUBJECT_WIDTH)
        } else {
            (format!("{subject}:"), 0)
        };
        let gap = if has_column { "" } else { " " };
        let mark = self.paint.paint(Style::Green, "◇");
        let mut lines = self.node(&mark, &format!("{subject}{gap}{answer}"), None);
        lines[0] = lines[0].replacen(&subject, &self.paint.paint(Style::Grey, &subject), 1);
        if let Some(saving) = saving
            && self.columns + RAIL_WIDTH >= NARROWEST_WITH_SAVINGS
        {
            lines[0] += &self.paint.paint(Style::Grey, &format!(", {saving}"));
        }
        for note in notes {
            lines.extend(
                wrap(note, self.columns.saturating_sub(indent))
                    .iter()
                    .map(|line| {
                        let line = self.paint.paint(Style::Yellow, line);
                        self.beside_rail(&format!("{:indent$}{line}", ""))
                    }),
            );
        }
        lines
    }

    /// Gives the lines of a question, and which of them the highlighted choice starts on.
    pub fn question(
        &self,
        question: &Question,
        highlighted: usize,
        way_back: WayBack,
    ) -> (Vec<String>, usize) {
        const INDENT: &str = "  ";
        let mark = self.paint.paint(Style::Blue, "◆");
        let mut lines = self.node(&mark, &question.title, Some(Style::Bold));
        let columns = self.columns.saturating_sub(width(INDENT));
        let has_room_beside = self.columns + RAIL_WIDTH >= NARROWEST_WITH_ESTIMATES;
        let label_widths = question.choices.iter().map(|choice| width(&choice.label));
        let widest_label = label_widths.max().unwrap_or(0);
        let savings = question
            .choices
            .iter()
            .map(|choice| match &choice.estimate {
                Some(Shown::Range { saving, .. }) if has_room_beside => width(saving),
                _ => 0,
            });
        let widest_saving = savings.max().unwrap_or(0);
        let mut highlighted_line = 0;
        for (number, choice) in question.choices.iter().enumerate() {
            if number == highlighted {
                highlighted_line = lines.len();
            }
            let estimate = choice
                .estimate
                .as_ref()
                .map(|shown| self.estimate(shown, widest_saving));
            let estimate = estimate.unwrap_or_default();
            let labels = wrap(&choice.label, columns);
            for (line, label) in labels.iter().enumerate() {
                let bullet = match (line, number == highlighted) {
                    (0, true) => self.paint.paint(tone(choice), "●"),
                    (0, false) => self.paint.paint(Style::Grey, "○"),
                    _ => " ".to_owned(),
                };
                let label = if number == highlighted {
                    self.paint.paint(tone(choice), label)
                } else {
                    label.clone()
                };
                let mut choice_line = format!("{bullet} {label}");
                if has_room_beside && line == 0 && !estimate.is_empty() {
                    let gap = widest_label.saturating_sub(width(&label)) + 3;
                    choice_line = format!("{choice_line}{:gap$}{}", "", estimate.join("  "));
                }
                lines.push(self.beside_rail(&choice_line));
            }
            if !has_room_beside {
                let estimate = estimate.iter();
                lines.extend(estimate.map(|part| self.beside_rail(&format!("{INDENT}{part}"))));
            }
            lines.extend(wrap(&choice.detail, columns).iter().map(|line| {
                let line = self.paint.paint(Style::Grey, line);
                self.beside_rail(&format!("{INDENT}{line}"))
            }));
            if number != highlighted {
                continue;
            }
            for line in choice.warning.iter().flat_map(|it| wrap(it, columns)) {
                let line = self.paint.paint(Style::Yellow, &line);
                lines.push(self.beside_rail(&format!("{INDENT}{line}")));
            }
        }
        for note in &question.notes {
            lines.push(self.rail());
            let note = wrap(note, self.columns);
            let note = note
                .iter()
                .map(|line| self.beside_rail(&self.paint.paint(Style::Yellow, line)));
            lines.extend(note);
        }
        if let Some(note) = &question.about_estimates {
            lines.push(self.rail());
            let note = wrap(note, self.columns);
            let note = note
                .iter()
                .map(|line| self.beside_rail(&self.paint.paint(Style::Grey, line)));
            lines.extend(note);
        }
        let hint = match way_back {
            WayBack::Open => "↑↓ choose   ⏎ next   ← back",
            WayBack::None => "↑↓ choose   ⏎ next",
        };
        lines.push(self.end(&self.paint.paint(Style::Grey, hint)));
        (lines, highlighted_line)
    }

    /// Gives the parts of an estimate, which can go on lines of their own, and fills out the first.
    fn estimate(&self, shown: &Shown, widest_saving: usize) -> Vec<String> {
        match shown {
            Shown::LittleOrNothing => {
                vec![self.paint.paint(Style::Grey, LITTLE_OR_NOTHING)]
            }
            Shown::Measuring => vec![self.paint.paint(Style::Grey, "measuring…")],
            Shown::Range { saving, size } => vec![
                self.paint
                    .paint(Style::Green, &format!("{saving:widest_saving$}")),
                self.paint.paint(Style::Grey, size),
            ],
        }
    }
}

fn tone(choice: &Choice) -> Style {
    if choice.is_permanent() {
        Style::Red
    } else {
        Style::BoldBlue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::questions::Answer;
    use crate::cli::{ImageFormat, Originals};

    const NARROWEST: Size = Size {
        columns: 36,
        rows: 24,
    };

    #[test]
    fn estimates_go_below_their_choices_in_a_narrow_terminal() {
        let choice = |format, label: &str, estimate| Choice {
            answer: Some(Answer::Images(format)),
            detail: "Smallest, and opens in Safari".to_owned(),
            estimate: Some(estimate),
            label: label.to_owned(),
            warning: None,
        };
        let range = Shown::Range {
            saving: "saves 75 to 85%".to_owned(),
            size: "about 390 to 650 MB".to_owned(),
        };
        let question = Question {
            about_estimates: Some("The images take up 2.6 GB now.".to_owned()),
            choices: vec![
                choice(ImageFormat::Jxl, "JPEG XL", range),
                choice(ImageFormat::Webp, "WebP", Shown::LittleOrNothing),
            ],
            downloads: 0,
            notes: Vec::new(),
            subject: "Images",
            title: "What should images become?".to_owned(),
        };

        let page = Page::new(NARROWEST, Paint::Plain);
        let (lines, _) = page.question(&question, 0, WayBack::None);

        assert_eq!(
            lines.join("\n"),
            "
◆  What should images become?
│  ● JPEG XL
│    saves 75 to 85%
│    about 390 to 650 MB
│    Smallest, and opens in Safari
│  ○ WebP
│    saves little or nothing
│    Smallest, and opens in Safari
│
│  The images take up 2.6 GB now.
└  ↑↓ choose   ⏎ next"
                .trim_start()
        );
    }

    #[test]
    fn a_narrow_terminal_without_colours_still_shows_every_answer_and_choice() {
        let choice = |originals, label: &str, detail: &str| Choice {
            answer: Some(Answer::Originals(originals)),
            detail: detail.to_owned(),
            estimate: None,
            label: label.to_owned(),
            warning: None,
        };
        let question = Question {
            about_estimates: None,
            choices: vec![
                choice(
                    Originals::Keep,
                    "Keep the originals",
                    "Results go beside this folder, in “Holiday in Lisbon (converted)”",
                ),
                choice(
                    Originals::Delete,
                    "Delete originals permanently (this disk has no Trash)",
                    "Each one goes once its result passes every check",
                ),
            ],
            downloads: 0,
            notes: vec!["Something isn't offered, because of a long reason".to_owned()],
            subject: "Originals",
            title: "What should happen to the originals?".to_owned(),
        };
        let page = Page::new(NARROWEST, Paint::Plain);

        let mut lines = page.header("~/Pictures/Holiday in Lisbon");
        let notes = ["AV1 isn't offered, because it can't be written".to_owned()];
        lines.extend(page.answer("What to convert", "Images and videos", None, &[]));
        lines.extend(page.answer("Videos", "H.265", None, &notes));
        lines.extend(page.question(&question, 1, WayBack::Open).0);

        assert_eq!(
            lines.join("\n"),
            "
┌  converto  ~/Pictures/Holi… Lisbon
│
◇  What to convert: Images and
│  videos
◇  Videos: H.265
│  AV1 isn't offered, because it
│  can't be written
◆  What should happen to the
│  originals?
│  ○ Keep the originals
│    Results go beside this folder,
│    in “Holiday in Lisbon
│    (converted)”
│  ● Delete originals permanently
│    (this disk has no Trash)
│    Each one goes once its result
│    passes every check
│
│  Something isn't offered, because
│  of a long reason
└  ↑↓ choose   ⏎ next   ← back"
        );
        for line in lines {
            assert!(width(&line) <= NARROWEST.columns, "{line}");
        }
    }
}

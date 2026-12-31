use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::thread::{self, ScopedJoinHandle};

use super::estimating::Estimating;
use super::page::{Page, WayBack};
use super::questions::{Answer, Answered, Next, Question, Topic, next, reads_videos};
use super::{Flags, ImageFormat};
use crate::estimate::Estimates;
use crate::exec::{Interruption, Stop};
use crate::offer::Offer;
use crate::run::RunError;
use crate::scan::ImageGroup;
use crate::terminal::text::Paint;
use crate::terminal::{Key, Keyboard, Press, Region, Size, pauses};

/// Reading a key gives up often enough to stop quickly, which is too often to draw.
const WAKES_PER_FRAME: usize = 5;

/// Goes through the questions, with the answers so far above the current one.
pub struct Asking<'a> {
    answered: Vec<Answered>,
    /// How much the formats save on each group of images, once that has been measured.
    estimated: [Option<Estimating>; ImageGroup::ALL.len()],
    offer: &'a Offer<'a>,
    paint: Paint,
    region: Region,
    /// Standard error itself, which the standard library's own hides some failures of.
    screen: File,
    /// Decides which images are tried for the estimates.
    seed: u64,
}

struct Asked {
    answers_before: usize,
    so_far: Flags,
    topic: usize,
}

pub enum Ended {
    Answered { flags: Flags, was_asked: bool },
    Interrupted,
}

type Measuring<'scope> = ScopedJoinHandle<'scope, Option<Estimates>>;

enum Reply {
    Back,
    Chosen(usize),
    Interrupted,
}

impl<'a> Asking<'a> {
    pub fn new(offer: &'a Offer<'a>, paint: Paint, seed: u64) -> io::Result<Self> {
        Ok(Self {
            answered: Vec::new(),
            estimated: Default::default(),
            offer,
            paint,
            region: Region::default(),
            screen: io::stderr().as_fd().try_clone_to_owned()?.into(),
            seed,
        })
    }

    /// Asks for what's still open, and leaves the answers on the screen above some last lines.
    pub fn ask_all(
        mut self,
        flags: Flags,
        last_lines: impl FnOnce(&Page, &Result<Ended, RunError>) -> Vec<String>,
    ) -> Result<Ended, RunError> {
        let ended = self.go_through(flags);
        let size = Size::of(&self.screen);
        let page = Page::new(size, self.paint);
        let mut lines = self.answers(page);
        lines.extend(last_lines(&page, &ended));
        // If the terminal is gone, there's nobody to show them to.
        let _ = self.region.finish(&mut self.screen, &lines, size);
        ended
    }

    fn go_through(&mut self, flags: Flags) -> Result<Ended, RunError> {
        let mut keyboard = None;
        let mut asked: Vec<Asked> = Vec::new();
        let mut so_far = flags;
        let mut topic = 0;
        // What to highlight again after going back.
        let mut chosen_before = [None; Topic::ALL.len()];
        while let Some(&about) = Topic::ALL.get(topic) {
            if reads_videos(about, so_far, self.offer) {
                self.show_wait("Reading the videos");
            }
            let next = next(about, so_far, self.offer);
            if self.offer.exec.interruption().is_some() {
                return Ok(Ended::Interrupted);
            }
            let answered = match next? {
                Next::LeaveOut => {
                    topic += 1;
                    continue;
                }
                Next::Answered(answered) => answered,
                Next::Ask(mut question) => {
                    let keyboard = match &mut keyboard {
                        Some(keyboard) => keyboard,
                        none => none.insert(Keyboard::hold().map_err(RunError::Terminal)?),
                    };
                    let way_back = if asked.is_empty() {
                        WayBack::None
                    } else {
                        WayBack::Open
                    };
                    let chosen = match self.ask_and_measure(
                        &mut question,
                        chosen_before[topic],
                        way_back,
                        keyboard,
                    )? {
                        Reply::Back => {
                            if let Some(last) = asked.pop() {
                                self.answered.truncate(last.answers_before);
                                so_far = last.so_far;
                                topic = last.topic;
                            }
                            continue;
                        }
                        Reply::Chosen(chosen) => chosen,
                        Reply::Interrupted => return Ok(Ended::Interrupted),
                    };
                    let Some(answer) = question.choices[chosen].answer else {
                        self.offer.exec.interrupt(Interruption::CtrlC);
                        return Ok(Ended::Interrupted);
                    };
                    asked.push(Asked {
                        answers_before: self.answered.len(),
                        so_far,
                        topic,
                    });
                    if about == Topic::Kinds && chosen_before[topic] != Some(answer) {
                        // Agreeing to some downloads isn't agreeing to others.
                        chosen_before[Topic::Cloud as usize] = None;
                    }
                    chosen_before[topic] = Some(answer);
                    question.answered(answer)
                }
            };
            so_far = answered.answer.apply_to(so_far);
            self.answered.push(answered);
            topic += 1;
        }
        // Reading the videos can come after the last question that's asked, and take a while.
        if keyboard.as_ref().is_some_and(Keyboard::is_closed) {
            self.lose_terminal();
            return Ok(Ended::Interrupted);
        }
        Ok(Ended::Answered {
            flags: so_far,
            was_asked: !asked.is_empty(),
        })
    }

    /// Asks a question, while measuring how much the choices save if it's about image formats. The
    /// measuring has ended by the time there's a reply, whatever it is.
    fn ask_and_measure(
        &mut self,
        question: &mut Question,
        chosen_before: Option<Answer>,
        way_back: WayBack,
        keyboard: &mut Keyboard,
    ) -> Result<Reply, RunError> {
        let to_estimate = self.to_estimate(question);
        let offer = self.offer;
        let seed = self.seed;
        let stop = Stop::default();
        thread::scope(|scope| {
            let measuring = to_estimate
                .as_ref()
                .filter(|(group, _)| self.estimated[*group as usize].is_none())
                .map(|(group, formats)| {
                    scope.spawn(|| (offer.estimate_images)(*group, formats, seed, &stop))
                });
            let reply = self.ask(question, chosen_before, way_back, keyboard, measuring);
            stop.cut_short();
            reply
        })
    }

    fn ask(
        &mut self,
        question: &mut Question,
        chosen_before: Option<Answer>,
        way_back: WayBack,
        keyboard: &mut Keyboard,
        mut measuring: Option<Measuring<'_>>,
    ) -> Result<Reply, RunError> {
        let mut choices = question.choices.iter();
        let mut highlighted = choices
            .position(|choice| choice.answer == chosen_before)
            .unwrap_or(0);
        let estimated_group = self.to_estimate(question).map(|(group, _)| group);
        let mut drawn = None;
        keyboard.listen().map_err(RunError::Terminal)?;
        let mut wakes = 0;
        loop {
            wakes += 1;
            let estimating = estimated_group.map(|group| {
                let known = &mut self.estimated[group as usize];
                if let Some(measured) = measuring.take_if(|measuring| measuring.is_finished()) {
                    let estimates = measured.join().expect("measuring doesn't panic");
                    *known = Some(Estimating::Done(estimates));
                }
                let estimating = known.clone().unwrap_or(Estimating::Measuring {
                    frame: wakes / WAKES_PER_FRAME,
                });
                (group, estimating)
            });
            let size = Size::of(&self.screen);
            let view = Some((highlighted, size, pauses(), estimating));
            if drawn != view && keyboard.is_in_front() {
                if let Some((.., Some((group, estimating)))) = &view {
                    question.show_estimates(estimating, self.offer.found.tally_in_group(*group));
                }
                let page = Page::new(size, self.paint);
                let mut lines = self.answers(page);
                let (asked, highlighted_line) = page.question(question, highlighted, way_back);
                let in_sight = lines.len() + highlighted_line;
                lines.extend(asked);
                let screen = &mut self.screen;
                match self.region.draw_around(screen, &lines, in_sight, size) {
                    Ok(()) => drawn = view,
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => {
                        return Ok(self.lose_terminal());
                    }
                    // Nobody can answer what they can't see.
                    Err(error) => return Err(RunError::Terminal(error)),
                }
            }

            let press = keyboard.read().map_err(RunError::Terminal)?;
            if self.offer.exec.interruption().is_some() {
                return Ok(Reply::Interrupted);
            }
            match press {
                Press::Closed => return Ok(self.lose_terminal()),
                Press::Key(Key::Down) => {
                    highlighted = (highlighted + 1).min(question.choices.len() - 1);
                }
                Press::Key(Key::Enter) => return Ok(Reply::Chosen(highlighted)),
                Press::Key(Key::Left) if way_back == WayBack::Open => return Ok(Reply::Back),
                Press::Key(Key::Left) | Press::Nothing => {}
                Press::Key(Key::Up) => highlighted = highlighted.saturating_sub(1),
            }
        }
    }

    /// The formats to choose between for a group of images, unless there's no image here to try them on.
    fn to_estimate(&self, question: &Question) -> Option<(ImageGroup, Vec<ImageFormat>)> {
        let to_estimate = question.image_formats();
        to_estimate.filter(|(group, _)| self.offer.found.tally_in_group(*group).files > 0)
    }

    fn lose_terminal(&self) -> Reply {
        self.offer.exec.interrupt(Interruption::TerminalClosed);
        Reply::Interrupted
    }

    /// Shows the answers so far above what takes a while.
    fn show_wait(&mut self, text: &str) {
        let size = Size::of(&self.screen);
        let page = Page::new(size, self.paint);
        let mut lines = self.answers(page);
        lines.extend(page.wait(text));
        // If the terminal is gone, the next question finds out.
        let _ = self.region.draw(&mut self.screen, &lines, size);
    }

    /// The answers so far, with a gap below them if there are any.
    fn answers(&self, page: Page) -> Vec<String> {
        let answered = self.answered.iter();
        let mut lines: Vec<_> = answered
            .flat_map(|given| {
                let saving = given.saving.as_deref();
                page.answer(given.subject, given.answer.name(), saving, &given.notes)
            })
            .collect();
        if !lines.is_empty() {
            lines.push(page.rail());
        }
        lines
    }
}

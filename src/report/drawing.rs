use std::io::{self, ErrorKind, Stderr, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::getpgrp;
use rustix::termios::{QueueSelector, tcflush, tcgetpgrp};

use super::progress::{ActiveFile, BatchProgress, Progress, share};
use super::{bytes, file_name};
use crate::convert::Stage;
use crate::run::Event;
use crate::scan::Kind;
use crate::terminal::text::{Paint, Style, fit, width, wrap};
use crate::terminal::{LONGEST_WAIT, Region, Size, pauses};

const BETWEEN_FLUSHES: Duration = Duration::from_millis(100);
const BETWEEN_FRAMES: Duration = Duration::from_millis(100);
const MOST_FLUSHES: usize = 10;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const RAIL: &str = "│";
const RAIL_COLUMNS: usize = 3;
const WIDEST: usize = 96;
/// In anything narrower, what goes on the right moves to a line of its own.
const NARROWEST_FOR_TWO_SIDES: usize = 60;

#[derive(Debug)]
pub struct Canvas {
    /// Whether the summary goes to a terminal too, so that clearing progress late could clear it.
    pub is_shared: bool,
    pub paint: Paint,
    pub terminal: Stderr,
}

impl Canvas {
    /// Whether the shell has left the terminal to converto. It hasn't after `bg`.
    fn is_ours(&self) -> bool {
        tcgetpgrp(&self.terminal).map_or(true, |group| group == getpgrp())
    }

    fn ring(&self) {
        const BELL: &[u8] = b"\x07";

        let _ = (&*self).write_all(BELL);
    }
}

impl Write for &Canvas {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        const MOMENT: Duration = Duration::from_millis(10);

        loop {
            match (&self.terminal).write(bytes) {
                // Another program can leave the terminal like this. Half a frame would stay on it.
                Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(MOMENT),
                written => return written,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Frame {
    lines: Vec<String>,
    size: Size,
}

/// Draws on a terminal from a thread of its own, because one that takes no output, as after Ctrl+S,
/// would hold up everything else.
struct Painter {
    /// Closed once the terminal is clear.
    cleared: Receiver<()>,
    frames: SyncSender<Frame>,
    is_given_up_on: Arc<AtomicBool>,
}

impl Painter {
    fn start(canvas: Arc<Canvas>) -> Self {
        // Without room for any to wait, a slow terminal misses frames rather than falling behind.
        let (frames, received) = mpsc::sync_channel::<Frame>(0);
        let (clearing, cleared) = mpsc::channel();
        let is_given_up_on = Arc::new(AtomicBool::new(false));
        let is_left = Arc::clone(&is_given_up_on);
        // If it can't start, both channels close, and the run goes on without progress.
        let _ = thread::Builder::new().spawn(move || {
            let mut region = Region::default();
            for Frame { lines, size } in received {
                let is_drawn = canvas.is_ours() && region.draw(&mut &*canvas, &lines, size).is_ok();
                // What's there now isn't known to be the last frame, so it can't be drawn over.
                if !is_drawn {
                    region.leave();
                }
            }
            if !is_left.load(Ordering::SeqCst) {
                if canvas.is_ours() {
                    let _ = region.erase(&mut &*canvas, Size::of(&canvas.terminal));
                }
                canvas.ring();
            }
            drop(clearing);
        });
        Self {
            cleared,
            frames,
            is_given_up_on,
        }
    }

    /// Clears the terminal and rings the bell. Gives up on one that takes no output, unless the
    /// summary has to wait for it anyway.
    fn finish(self, canvas: &Canvas) {
        drop(self.frames);
        if canvas.is_shared {
            let _ = self.cleared.recv();
            return;
        }
        let is_stuck = |wait| self.cleared.recv_timeout(wait) == Err(RecvTimeoutError::Timeout);
        if !is_stuck(LONGEST_WAIT) {
            return;
        }
        self.is_given_up_on.store(true, Ordering::SeqCst);
        // Makes room for the rest of a frame, or whatever comes next would be in its colours. Each
        // flush may make room for only part of it.
        for _ in 0..MOST_FLUSHES {
            let _ = tcflush(&canvas.terminal, QueueSelector::OFlush);
            if !is_stuck(BETWEEN_FLUSHES) {
                return;
            }
        }
    }
}

pub struct Drawing {
    canvas: Arc<Canvas>,
    clock: Clock,
    next_frame: Instant,
    /// Nothing until the run starts to convert.
    started: Option<(Painter, Progress)>,
}

impl Drawing {
    pub fn new(canvas: Canvas) -> Self {
        Self {
            canvas: Arc::new(canvas),
            clock: Clock::start(),
            next_frame: Instant::now(),
            started: None,
        }
    }

    /// Waits for the next event, drawing in the meantime.
    pub fn wait_for_event(&mut self, events: &Receiver<Event>) -> Option<Event> {
        loop {
            if self.started.is_none() {
                return events.recv().ok();
            }
            let wait = self.next_frame.saturating_duration_since(Instant::now());
            match events.recv_timeout(wait) {
                Ok(event) => return Some(event),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => self.draw(),
            }
        }
    }

    pub fn follow(&mut self, event: &Event) {
        let now = self.clock.now();
        if let &Event::Planned { images, videos } = event {
            let painter = Painter::start(Arc::clone(&self.canvas));
            // Leaves out any time spent on questions.
            self.clock = Clock::start();
            self.started = Some((painter, Progress::new(images, videos)));
        }
        let Some((_, progress)) = &mut self.started else {
            return;
        };
        match event {
            Event::Ended { outcome, path } => progress.end(path, outcome, now),
            Event::Progressed { path, stage } => progress.move_on(path, *stage, now),
            Event::Started { kind, path, size } => {
                progress.start(*kind, path.clone(), *size, now);
            }
            _ => {}
        }
    }

    /// Makes way for the summary. Rings the bell if the run started to convert.
    pub fn finish(&mut self) {
        if let Some((painter, _)) = self.started.take() {
            painter.finish(&self.canvas);
        }
    }

    fn draw(&mut self) {
        let now = self.clock.now();
        if let Some((painter, progress)) = &self.started {
            let size = Size::of(&self.canvas.terminal);
            let lines = lines(progress, now, size, self.canvas.paint);
            let _ = painter.frames.try_send(Frame { lines, size });
        }
        self.next_frame = Instant::now() + BETWEEN_FRAMES;
    }
}

/// Measures how long a run has been working, leaving out its pauses.
struct Clock {
    pauses: usize,
    read_at: Instant,
    working: Duration,
}

impl Clock {
    fn start() -> Self {
        Self {
            pauses: pauses(),
            read_at: Instant::now(),
            working: Duration::ZERO,
        }
    }

    fn now(&mut self) -> Duration {
        let now = Instant::now();
        let pauses = pauses();
        if pauses == self.pauses {
            self.working += now - self.read_at;
        }
        self.pauses = pauses;
        self.read_at = now;
        self.working
    }
}

fn lines(progress: &Progress, now: Duration, size: Size, paint: Paint) -> Vec<String> {
    let mut page = Page {
        columns: size.columns.min(WIDEST).saturating_sub(RAIL_COLUMNS).max(1),
        lines: Vec::new(),
        paint,
    };
    page.write_heading(progress, now);
    for batch in [&progress.images, &progress.videos] {
        if batch.planned.files > 0 {
            page.write_batch(batch, now);
        }
    }
    page.write_hint();

    let mut lines = page.lines;
    if lines.len() >= size.rows {
        let blank = paint.paint(Style::Grey, RAIL);
        lines.retain(|line| *line != blank);
    }
    lines
}

struct Page {
    /// How many there are beside the rail.
    columns: usize,
    lines: Vec<String>,
    paint: Paint,
}

impl Page {
    fn write_heading(&mut self, progress: &Progress, now: Duration) {
        const TITLE: &str = "Converting";

        let frame = usize::try_from(now.as_millis() / BETWEEN_FRAMES.as_millis());
        let spinner = SPINNER[frame.unwrap_or_default() % SPINNER.len()];
        let mut heading = format!(
            "{}  {}",
            self.paint.paint(Style::Blue, spinner),
            self.paint.paint(Style::Bold, TITLE)
        );
        let time = progress.time_left(now).map_or_else(
            || "working out how long this will take".to_owned(),
            time_left,
        );
        if width(TITLE) + 2 + width(&time) <= self.columns {
            heading += "  ";
            heading += &self.paint.paint(Style::Grey, &time);
            self.lines.push(heading);
            return;
        }
        self.lines.push(heading);
        for line in wrap(&time, self.columns) {
            self.say(&self.paint.paint(Style::Grey, &line));
        }
    }

    fn write_batch(&mut self, batch: &BatchProgress, now: Duration) {
        self.lines.push(self.paint.paint(Style::Grey, RAIL));
        self.write_counts(batch);
        self.write_bar(batch);
        let Some(file) = batch.active.first() else {
            return;
        };
        match batch.kind {
            Kind::Image => {
                let others = match batch.active.len() - 1 {
                    0 => String::new(),
                    others => format!(" and {} more", grouped(others)),
                };
                let time = batch.time_left(now).map_or_else(String::new, time_left);
                self.write_file(file, &others, &time);
            }
            Kind::Video => self.write_file(file, "", &describe_stage(file.stage)),
        }
    }

    fn write_counts(&mut self, batch: &BatchProgress) {
        let label = match (batch.kind, batch.planned.files) {
            (Kind::Image, 1) => "Image",
            (Kind::Image, _) => "Images",
            (Kind::Video, 1) => "Video",
            (Kind::Video, _) => "Videos",
        };
        let label = self.paint.paint(Style::Bold, label);
        let count = match batch.planned.files {
            _ if batch.is_over() => format!("{} done", self.paint.paint(Style::Green, "✓")),
            1 => String::new(),
            files => format!("{} of {}", grouped(batch.ended), grouped(files)),
        };
        let mut details = Vec::new();
        if batch.failed > 0 {
            let failed = format!("{} failed", grouped(batch.failed));
            details.push(self.paint.paint(Style::Red, &failed));
        }
        if batch.saved > 0 {
            details.push(format!(
                "{} {}",
                self.paint.paint(Style::Grey, "saved"),
                self.paint.paint(Style::Green, &bytes(batch.saved))
            ));
        }
        let details = details.join("  ");
        let right = if count.is_empty() || details.is_empty() {
            format!("{count}{details}")
        } else {
            format!("{count}  {details}")
        };
        if width(&label) + 2 + width(&right) <= self.columns {
            self.say_on_both_sides(&label, &right);
            return;
        }
        self.say_on_both_sides(&label, &count);
        self.say(&details);
    }

    fn write_bar(&mut self, batch: &BatchProgress) {
        let all = self.columns * 2;
        let halves = if batch.is_over() {
            all
        } else {
            let halves = u64::try_from(all).unwrap_or_default();
            let filled = share(halves, batch.bytes_behind(), batch.planned.bytes);
            usize::try_from(filled).unwrap_or(all)
        };
        let filled = "━".repeat(halves / 2) + if halves % 2 == 1 { "╸" } else { "" };
        let rest = "─".repeat(self.columns - halves.div_ceil(2));
        let style = match (batch.is_over(), batch.kind) {
            (true, _) => Style::Green,
            (false, Kind::Image) => Style::Blue,
            (false, Kind::Video) => Style::Magenta,
        };
        self.say(&format!(
            "{}{}",
            self.paint.paint(style, &filled),
            self.paint.paint(Style::Grey, &rest)
        ));
    }

    /// Writes a file's name, shortened to leave room for the rest.
    fn write_file(&mut self, file: &ActiveFile, others: &str, state: &str) {
        let has_two_sides = self.columns >= NARROWEST_FOR_TWO_SIDES && !state.is_empty();
        let room = if has_two_sides {
            self.columns.saturating_sub(width(state) + 2)
        } else {
            self.columns
        };
        let name = fit(&file_name(&file.path), room.saturating_sub(width(others)));
        let name = self.paint.paint(Style::Grey, &(name + others));
        let state = self.paint.paint(Style::Grey, state);
        if has_two_sides {
            self.say_on_both_sides(&name, &state);
            return;
        }
        self.say(&name);
        if !state.is_empty() {
            self.say(&state);
        }
    }

    fn write_hint(&mut self) {
        const LONG: &str = "Ctrl+C stops now and keeps everything finished so far";
        const SHORT: &str = "Ctrl+C stops";

        let hint = if width(LONG) <= self.columns {
            LONG
        } else {
            SHORT
        };
        self.lines.push(self.paint.paint(Style::Grey, RAIL));
        self.lines
            .push(self.paint.paint(Style::Grey, &format!("└  {hint}")));
    }

    fn say(&mut self, text: &str) {
        let rail = self.paint.paint(Style::Grey, RAIL);
        self.lines.push(format!("{rail}  {text}"));
    }

    fn say_on_both_sides(&mut self, left: &str, right: &str) {
        let between = self.columns.saturating_sub(width(left) + width(right));
        self.say(&format!("{left}{}{right}", " ".repeat(between)));
    }
}

fn describe_stage(stage: Option<Stage>) -> String {
    match stage {
        // Reading an original through, before anything else, finds out if it's damaged.
        None | Some(Stage::Checking) => "checking".to_owned(),
        Some(Stage::Encoding {
            encoded_frames,
            frames,
            length,
        }) => format!(
            "{}%   {} of {}",
            share(100, encoded_frames, frames),
            clock_time(share(length.as_secs(), encoded_frames, frames)),
            clock_time(length.as_secs())
        ),
        Some(Stage::Sampling) => "trying short samples".to_owned(),
    }
}

/// Writes a time as a video player does, such as `7:17` or `1:02:45`.
fn clock_time(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn time_left(time: Duration) -> String {
    const STEP: u64 = 5;

    let seconds = (time.as_secs().div_ceil(STEP) * STEP).max(STEP);
    let minutes = (time.as_secs() + 30) / 60;
    let hours = (minutes + 30) / 60;
    let time = if seconds < 60 {
        format!("{seconds} s")
    } else if minutes < 60 {
        format!("{} min", minutes.max(1))
    } else if minutes < 24 * 60 {
        format!("{} h {} min", minutes / 60, minutes % 60)
    } else {
        let days = hours / 24;
        let unit = if days == 1 { "day" } else { "days" };
        format!("{days} {unit} {} h", hours % 24)
    };
    format!("about {time} left")
}

fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::convert::{Failure, OriginalPlace, Outcome, SideEffects};
    use crate::offer::Tally;

    const MB: u64 = 1_000_000;

    #[test]
    fn both_batches_show_at_once_and_details_get_their_own_lines_in_a_narrow_terminal() {
        let started = Duration::ZERO;
        let images = Tally {
            bytes: 100 * MB,
            files: 1428,
        };
        let videos = Tally {
            bytes: 800 * MB,
            files: 12,
        };
        let mut progress = Progress::new(images, videos);
        for (name, size) in [
            ("large.png", 50 * MB),
            ("cut-short.png", 0),
            ("azulejo-courtyard.jpg", MB),
            ("tram.jpg", MB),
        ] {
            progress.start(Kind::Image, Path::new(name).into(), size, started);
        }
        progress.end(
            Path::new("large.png"),
            &Outcome::Converted {
                original_place: OriginalPlace::Trash,
                original_size: 50 * MB,
                result: "large.jxl".into(),
                result_size: 10 * MB,
                side_effects: SideEffects::default(),
            },
            Duration::from_secs(10),
        );
        progress.end(
            Path::new("cut-short.png"),
            &Outcome::Failed(Failure::File(ErrorKind::PermissionDenied.into())),
            started,
        );
        let video = Path::new("ferry-crossing.mov");
        progress.start(Kind::Video, video.into(), 400 * MB, started);
        let encoding = Stage::Encoding {
            encoded_frames: 5_475,
            frames: 10_950,
            length: Duration::from_secs(438),
        };
        progress.move_on(video, encoding, started);

        let page = |columns, now| {
            let size = Size { columns, rows: 24 };
            lines(&progress, now, size, Paint::Plain).join("\n")
        };

        assert_eq!(
            page(200, Duration::from_secs(10)),
            "\
⠋  Converting  working out how long this will take
│
│  Images                                                    2 of 1,428  1 failed  saved 40.0 MB
│  ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━╸──────────────────────────────────────────────
│  azulejo-courtyard.jpg and 1 more                                               about 5 s left
│
│  Videos                                                                                0 of 12
│  ━━━━━━━━━━━━━━━━━━━━━━━──────────────────────────────────────────────────────────────────────
│  ferry-crossing.mov                                                         50%   3:39 of 7:18
│
└  Ctrl+C stops now and keeps everything finished so far"
        );
        assert_eq!(
            page(36, Duration::from_secs(3600)),
            "\
⠋  Converting  about 3 h 0 min left
│
│  Images                 2 of 1,428
│  1 failed  saved 40.0 MB
│  ━━━━━━━━━━━━━━━━╸────────────────
│  azulejo-courtyard.jpg and 1 more
│  about 5 s left
│
│  Videos                    0 of 12
│  ━━━━━━━━─────────────────────────
│  ferry-crossing.mov
│  50%   3:39 of 7:18
│
└  Ctrl+C stops"
        );
    }
}

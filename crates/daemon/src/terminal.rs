//! A program in a pseudo-terminal, with its screen and history kept here.

use std::{
    hash::{BuildHasher as _, BuildHasherDefault, DefaultHasher},
    io::{Read as _, Write as _},
    path::Path,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Sender, channel},
    },
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::{Dimensions, Grid},
    index::{Column, Line as GridLine},
    term::{Config, Term, TermMode, cell::Cell},
    vte::ansi::{Color, Processor, Timeout},
};
use anyhow::{Context as _, Result};
use mustercode_protocol::{Frame, Line, TerminalSize};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::{environment::Environment, history::History, lock, platform, runs};

/// Rows the terminal library may hold until we move them to our own history.
const WAITING: usize = 10_000;
const PIECE: usize = 4096;
/// Output is handled this many lines at a time. Then the same few rows are used
/// again and again, which is fast because they stay in the processor's cache.
const LINES: usize = 32;
/// Once a terminal has had no output for this long, it is made smaller.
const QUIET: Duration = Duration::from_secs(1);
/// The longest that a program can keep an unfinished update hidden.
const UPDATE: Duration = Duration::from_millis(100);

/// Time for the last output to arrive after the program has ended.
const DRAIN: Duration = Duration::from_millis(100);

pub enum TerminalEvent {
    /// `first` since the screen was last read.
    Output {
        first: bool,
    },
    Title(Option<String>),
    Exited(Option<i32>),
}

pub enum Trim {
    Nothing,
    Done,
    /// Try again then.
    At(Instant),
}

pub struct Launch<'a> {
    pub command: &'a [String],
    pub cwd: &'a Path,
    pub environment: &'a Environment,
    pub extra: &'a [(&'a str, String)],
    pub size: TerminalSize,
}

pub struct Terminal {
    buffer: Arc<Mutex<Buffer>>,
    /// An update that the program had announced is complete.
    updated: Arc<Condvar>,
    /// There was output since the last [`Self::trim`].
    active: Arc<AtomicBool>,
    input: Sender<Vec<u8>>,
    /// Closed when the program ends.
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    /// Set by output, cleared when the state has been read from the screen.
    pub changed: Arc<AtomicBool>,
    pub pid: Option<u32>,
    alive: Arc<AtomicBool>,
}

/// The screen, and what has scrolled off it.
struct Buffer<L: EventListener = Listener> {
    term: Term<L>,
    parser: Processor<Unheld>,
    finder: Finder,
    history: History,
    /// Rows the user has scrolled up.
    offset: usize,
    /// The screen has a few rows to spare, which makes scrolling cheap.
    spare: bool,
    /// The library may have set aside many rows for the other screen.
    resized: bool,
    active: Option<Instant>,
    /// When the program announced an update that is not complete yet.
    updating: Option<Instant>,
    scratch: String,
}

/// Keeps the library from holding back up to 2 MB of output during an update.
/// We hold back the frames instead, in [`Terminal::frame`].
#[derive(Default)]
struct Unheld;

impl Timeout for Unheld {
    fn set_timeout(&mut self, _: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

type Notify = Arc<dyn Fn(TerminalEvent) + Send + Sync>;

struct Listener {
    input: Sender<Vec<u8>>,
    notify: Notify,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            // Answers to queries such as the cursor position. Programs wait for them.
            Event::PtyWrite(text) => drop(self.input.send(text.into_bytes())),
            Event::Title(title) => (self.notify)(TerminalEvent::Title(Some(title))),
            Event::ResetTitle => (self.notify)(TerminalEvent::Title(None)),
            _ => {}
        }
    }
}

struct GridSize(TerminalSize);

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        self.0.rows.into()
    }
    fn columns(&self) -> usize {
        self.0.cols.into()
    }
}

fn pty_size(size: TerminalSize) -> PtySize {
    PtySize { rows: size.rows, cols: size.cols, pixel_width: 0, pixel_height: 0 }
}

impl Terminal {
    pub fn start(
        launch: &Launch,
        notify: impl Fn(TerminalEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let pair = native_pty_system().openpty(pty_size(launch.size))?;
        let mut command = CommandBuilder::new(&launch.command[0]);
        command.args(&launch.command[1..]);
        command.cwd(launch.cwd);
        command.env_clear();
        for (name, value) in launch.environment {
            command.env(name, value);
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (name, value) in launch.extra {
            command.env(name, value);
        }
        let mut child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let pid = child.process_id();
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;

        // Writing can block when the program does not read. Its own thread
        // keeps that from stopping output, which could then never unblock it.
        let (input, to_write) = channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in to_write {
                if writer.write_all(&bytes).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        });

        let notify: Notify = Arc::new(notify);
        let listener = Listener { input: input.clone(), notify: notify.clone() };
        let config = Config { scrolling_history: WAITING, ..Config::default() };
        let term = Term::new(config, &GridSize(launch.size), listener);
        let buffer = Arc::new(Mutex::new(Buffer::new(term)));
        let updated = Arc::new(Condvar::new());
        let active = Arc::new(AtomicBool::new(false));
        let changed = Arc::new(AtomicBool::new(true));
        let master = Arc::new(Mutex::new(Some(pair.master)));

        std::thread::spawn({
            let (buffer, updated) = (buffer.clone(), updated.clone());
            let active = active.clone();
            let (changed, notify) = (changed.clone(), notify.clone());
            move || {
                let mut bytes = vec![0; 4 * PIECE];
                while let Ok(count @ 1..) = reader.read(&mut bytes) {
                    for piece in bytes[..count].chunks(PIECE) {
                        let mut buffer = lock(&buffer);
                        buffer.feed(piece);
                        active.store(true, Ordering::Release);
                        if buffer.updating.is_none() {
                            updated.notify_all();
                        }
                    }
                    notify(TerminalEvent::Output { first: !changed.swap(true, Ordering::AcqRel) });
                }
                lock(&buffer).updating = None;
                notify(TerminalEvent::Output { first: !changed.swap(true, Ordering::AcqRel) });
            }
        });
        let alive = Arc::new(AtomicBool::new(true));
        // The end of output is not a sign that the program has ended: programs
        // it started can hold the terminal, and Windows keeps it open.
        std::thread::spawn({
            let (master, alive) = (master.clone(), alive.clone());
            move || {
                let code = child.wait().ok().map(|status| status.exit_code() as i32);
                alive.store(false, Ordering::Release);
                std::thread::sleep(DRAIN);
                lock(&master).take();
                notify(TerminalEvent::Exited(code));
            }
        });
        Ok(Self { buffer, updated, active, input, master, changed, pid, alive })
    }

    /// Sends input and returns to the newest output.
    pub fn write(&self, bytes: impl Into<Vec<u8>>) -> Result<()> {
        lock(&self.buffer).offset = 0;
        self.input.send(bytes.into()).ok().context("the program has ended")
    }

    pub fn resize(&self, size: TerminalSize) -> Result<bool> {
        let mut buffer = lock(&self.buffer);
        let cells = GridSize(size);
        if (buffer.term.columns(), buffer.term.screen_lines())
            == (cells.columns(), cells.screen_lines())
        {
            return Ok(false);
        }
        buffer.resize(cells);
        self.active.store(true, Ordering::Release);
        if let Some(master) = &*lock(&self.master) {
            master.resize(pty_size(size))?;
        }
        Ok(true)
    }

    pub fn scroll(&self, lines: i32) {
        let keys = lock(&self.buffer).scroll(lines);
        // It only fails after the end, when there is nothing left to scroll.
        let _ = keys.map(|keys| self.input.send(keys.into()));
    }

    pub fn bracketed_paste(&self) -> bool {
        lock(&self.buffer).term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// The process group that has the terminal, such as an agent started from a shell.
    #[cfg(unix)]
    pub fn foreground(&self) -> Option<u32> {
        lock(&self.master).as_ref()?.process_group_leader()?.try_into().ok()
    }

    #[cfg(windows)]
    pub fn foreground(&self) -> Option<u32> {
        self.pid
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Empty once the program has ended, because its id can then be reused.
    fn groups(&self) -> impl Iterator<Item = u32> {
        let foreground = self.foreground().filter(|group| Some(*group) != self.pid);
        foreground.into_iter().chain(self.pid).filter(|_| self.is_alive())
    }

    pub fn hang_up(&self) {
        self.groups().for_each(platform::hang_up);
    }

    pub fn kill(&self) {
        self.groups().for_each(platform::kill);
    }

    /// Makes the terminal smaller once it is quiet.
    pub fn trim(&self) -> Trim {
        if !self.active.load(Ordering::Acquire) {
            return Trim::Nothing;
        }
        let mut buffer = lock(&self.buffer);
        let Some(active) = buffer.active else { return Trim::Nothing };
        if active.elapsed() < QUIET {
            return Trim::At(active + QUIET);
        }
        buffer.trim();
        self.active.store(false, Ordering::Release);
        Trim::Done
    }

    /// The newest screen as text, even when the user has scrolled up.
    pub fn screen(&self) -> String {
        let buffer = lock(&self.buffer);
        let mut text = String::new();
        for row in 0..buffer.term.screen_lines() {
            runs::text(buffer.row(row), &mut text);
            text.push('\n');
        }
        text
    }

    /// `known` holds a hash of each line that the client has. It gets the
    /// other lines, and `known` is brought up to date.
    pub fn frame(&self, known: &mut Vec<u64>) -> Frame {
        let mut buffer = lock(&self.buffer);
        while let Some(started) = buffer.updating
            && let Some(left) = UPDATE.checked_sub(started.elapsed())
        {
            let waited = self.updated.wait_timeout(buffer, left);
            buffer = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        let frame = buffer.frame();
        drop(buffer);
        changed_lines(frame, known)
    }
}

fn changed_lines(mut frame: Frame, known: &mut Vec<u64>) -> Frame {
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    let same_size = known.len() == frame.lines.len();
    known.resize(frame.lines.len(), 0);
    frame.lines.retain(|(row, line)| {
        let hash = hasher.hash_one((frame.cols, line));
        let old = std::mem::replace(&mut known[usize::from(*row)], hash);
        !same_size || old != hash
    });
    frame
}

/// Replaces a screen by an equal one that has exactly `spare` unused rows. The
/// library itself sets aside a thousand at a time, or megabytes per terminal.
fn refit(grid: &mut Grid<Cell>, spare: usize, waiting: usize) {
    let (rows, columns) = (grid.screen_lines(), grid.columns());
    let mut new = Grid::new(rows + spare, columns, waiting);
    new.resize::<Color>(false, rows, columns);
    for row in (0..rows as i32).map(GridLine) {
        std::mem::swap(&mut new[row], &mut grid[row]);
    }
    new.cursor = grid.cursor.clone();
    new.saved_cursor = grid.saved_cursor.clone();
    *grid = new;
}

impl<L: EventListener> Buffer<L> {
    fn new(term: Term<L>) -> Self {
        Self {
            history: History::new(term.columns()),
            term,
            parser: Processor::new(),
            finder: Finder::default(),
            offset: 0,
            spare: false,
            resized: false,
            active: None,
            updating: None,
            scratch: String::new(),
        }
    }

    fn full_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    fn feed(&mut self, mut bytes: &[u8]) {
        if !self.spare && !self.full_screen() {
            // Clearing the screen moves all of it to the history.
            let spare = self.term.screen_lines() + 2 * LINES;
            refit(self.term.grid_mut(), spare, WAITING);
            self.spare = true;
        }
        self.active = Some(Instant::now());
        while let Some((found, end)) = self.finder.find(bytes) {
            self.advance(&bytes[..end]);
            match found {
                Found::Clear if self.full_screen() => {}
                Found::Clear => {
                    self.history.clear();
                    self.offset = 0;
                }
                Found::UpdateStarts => self.updating = self.active,
                Found::UpdateEnds => self.updating = None,
            }
            bytes = &bytes[end..];
        }
        self.advance(bytes);
    }

    fn advance(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let most = bytes.len().min(LINES * self.term.columns());
            let last = memchr::memchr_iter(b'\n', &bytes[..most]).nth(LINES - 1);
            let (piece, rest) = bytes.split_at(last.map_or(most, |last| last + 1));
            self.parser.advance(&mut self.term, piece);
            self.store_scrolled();
            bytes = rest;
        }
    }

    fn store_scrolled(&mut self) {
        let count = self.term.history_size();
        if count == 0 {
            return;
        }
        for row in (1..=count as i32).rev() {
            let cells = &self.term.grid()[GridLine(-row)][Column(0)..];
            self.history.push(cells, &mut self.scratch);
        }
        self.term.grid_mut().clear_history();
        if self.offset > 0 {
            // Keep showing the same lines.
            self.offset = (self.offset + count).min(self.history.rows());
        }
    }

    fn resize(&mut self, size: GridSize) {
        self.history.resize(size.columns());
        self.term.resize(size);
        self.store_scrolled();
        self.offset = self.offset.min(self.history.rows());
        self.active = Some(Instant::now());
        self.spare = false;
        self.resized = true;
    }

    fn trim(&mut self) {
        self.active = None;
        self.spare = false;
        let waiting = if self.full_screen() { 0 } else { WAITING };
        refit(self.term.grid_mut(), 0, waiting);
        if std::mem::take(&mut self.resized) {
            self.refit_other_screen();
        }
        self.history.compress();
    }

    /// The library gives access to the other screen only by switching to it.
    fn refit_other_screen(&mut self) {
        let full_screen = self.full_screen();
        // Switching to the full screen erases it, so keep it aside.
        let blank = Grid::new(self.term.screen_lines(), self.term.columns(), 0);
        let shown = full_screen.then(|| std::mem::replace(self.term.grid_mut(), blank));
        self.term.swap_alt();
        if full_screen {
            self.store_scrolled();
        }
        // Full screen programs have no history.
        refit(self.term.grid_mut(), 0, if full_screen { WAITING } else { 0 });
        self.term.swap_alt();
        if let Some(shown) = shown {
            *self.term.grid_mut() = shown;
        }
    }

    /// Full-screen programs have no history here, so they get the input that
    /// they expect from a mouse wheel.
    fn scroll(&mut self, lines: i32) -> Option<String> {
        const WHEEL_LINES: usize = 3;
        let mode = *self.term.mode();
        let count = (lines.unsigned_abs() as usize).min(self.term.screen_lines());
        if mode.contains(TermMode::SGR_MOUSE) && mode.intersects(TermMode::MOUSE_MODE) {
            let (column, row) = (self.term.columns() / 2 + 1, self.term.screen_lines() / 2 + 1);
            let button = if lines > 0 { 64 } else { 65 };
            let wheel = format!("\x1b[<{button};{column};{row}M");
            return Some(wheel.repeat(count.div_ceil(WHEEL_LINES)));
        }
        if mode.contains(TermMode::ALT_SCREEN) {
            let start = if mode.contains(TermMode::APP_CURSOR) { "\x1bO" } else { "\x1b[" };
            return Some(format!("{start}{}", if lines > 0 { 'A' } else { 'B' }).repeat(count));
        }
        let offset = self.offset.saturating_add_signed(lines as isize);
        self.offset = offset.min(self.history.rows());
        None
    }

    fn row(&self, row: usize) -> &[Cell] {
        &self.term.grid()[GridLine(row as i32)][Column(0)..]
    }

    fn frame(&mut self) -> Frame {
        let rows = self.term.screen_lines();
        let mut scratch = std::mem::take(&mut self.scratch);
        let mut lines: Vec<Line> = match self.offset {
            0 => Vec::with_capacity(rows),
            offset => self.history.view(offset, rows),
        };
        let from_history = lines.len();
        lines.extend((0..rows - from_history).map(|row| runs::line(self.row(row), &mut scratch)));
        self.scratch = scratch;
        let content = self.term.renderable_content();
        let cursor = content.cursor.point;
        let cursor_row = usize::try_from(cursor.line.0).ok().map(|row| row + from_history);
        let cursor = cursor_row
            .filter(|row| *row < rows && content.mode.contains(TermMode::SHOW_CURSOR))
            .map(|row| (cursor.column.0 as u16, row as u16));
        Frame {
            cols: self.term.columns() as u16,
            rows: rows as u16,
            lines: (0..).zip(lines).collect(),
            cursor,
            offset: self.offset,
            history: self.history.rows(),
            app_cursor: content.mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: content.mode.contains(TermMode::BRACKETED_PASTE),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Found {
    /// The history, which the library clears only as far as it still holds it.
    Clear,
    UpdateStarts,
    UpdateEnds,
}

const SEQUENCES: [(&[u8], Found); 4] = [
    (b"\x1b[3J", Found::Clear),
    (b"\x1bc", Found::Clear),
    (b"\x1b[?2026h", Found::UpdateStarts),
    (b"\x1b[?2026l", Found::UpdateEnds),
];

/// Finds [`SEQUENCES`] in the output, even when they arrive in parts.
#[derive(Default)]
struct Finder {
    seen: [u8; 8],
    count: usize,
}

impl Finder {
    /// Returns the first one, and the position after it.
    fn find(&mut self, bytes: &[u8]) -> Option<(Found, usize)> {
        let mut at = 0;
        while at < bytes.len() {
            if self.count == 0 {
                at += memchr::memchr(0x1b, &bytes[at..])?;
            }
            let byte = bytes[at];
            at += 1;
            if byte == 0x1b {
                self.count = 0;
            }
            self.seen[self.count] = byte;
            self.count += 1;
            let seen = &self.seen[..self.count];
            match SEQUENCES.iter().find(|(sequence, _)| sequence.starts_with(seen)) {
                Some((sequence, found)) if sequence.len() == self.count => {
                    self.count = 0;
                    return Some((*found, at));
                }
                Some(_) => {}
                None => self.count = 0,
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;

    use super::*;

    fn buffer(cols: u16, rows: u16) -> Buffer<VoidListener> {
        let config = Config { scrolling_history: WAITING, ..Config::default() };
        let size = GridSize(TerminalSize { cols, rows });
        Buffer::new(Term::new(config, &size, VoidListener))
    }

    fn shown(buffer: &mut Buffer<VoidListener>) -> Vec<String> {
        let text = |line: &Line| line.iter().map(|run| run.text.as_str()).collect::<String>();
        buffer.frame().lines.iter().map(|(_, line)| text(line)).collect()
    }

    fn numbers(range: std::ops::Range<u32>) -> Vec<u8> {
        range.flat_map(|number| format!("{number}\r\n").into_bytes()).collect()
    }

    #[test]
    fn scrolled_rows_stay_in_view() {
        let mut buffer = buffer(10, 3);
        buffer.feed(&numbers(0..8));
        assert_eq!(shown(&mut buffer), ["6", "7", ""]);
        buffer.scroll(2);
        assert_eq!(shown(&mut buffer), ["4", "5", "6"]);
        buffer.feed(&numbers(8..20));
        assert_eq!(shown(&mut buffer), ["4", "5", "6"]);
        buffer.scroll(1000);
        assert_eq!(shown(&mut buffer), ["0", "1", "2"]);
        assert_eq!(buffer.frame().cursor, None);
        buffer.scroll(-1000);
        assert_eq!(shown(&mut buffer), ["18", "19", ""]);
    }

    #[test]
    fn full_screen_programs_scroll_themselves() {
        let mut buffer = buffer(10, 6);
        buffer.feed(&numbers(0..50));
        assert_eq!(buffer.scroll(1), None);
        buffer.feed(b"\x1b[?1049h");
        assert_eq!(buffer.scroll(2).as_deref(), Some("\x1b[A\x1b[A"));
        buffer.feed(b"\x1b[?1000h\x1b[?1006h");
        assert_eq!(buffer.scroll(-3).as_deref(), Some("\x1b[<65;6;4M"));
    }

    #[test]
    fn clearing_removes_the_history() {
        for clear in ["\x1b[3J", "\x1bc"] {
            for split in 0..clear.len() {
                let mut buffer = buffer(10, 3);
                buffer.feed(&numbers(0..50));
                let (first, second) = clear.split_at(split);
                buffer.feed(first.as_bytes());
                buffer.feed(second.as_bytes());
                assert_eq!(buffer.history.rows(), 0, "{clear:?} at {split}");
            }
        }
        let mut buffer = buffer(10, 3);
        buffer.feed(&numbers(0..50));
        // Only the screen, and only the other screen.
        buffer.feed(b"\x1b[2J\x1b[?1049h\x1b[3J\x1b[?1049l");
        assert!(buffer.history.rows() >= 48);
    }

    #[test]
    fn full_histories_stay_small() {
        let mut buffer = buffer(100, 30);
        for number in 0..20_000 {
            buffer.feed(format!("\x1b[32m{number}\x1b[0m {}\r\n", "word ".repeat(15)).as_bytes());
        }
        assert!(buffer.history.rows() >= 10_000);
        let bytes = buffer.history.bytes();
        assert!(bytes < 1_500_000, "{bytes} bytes");
        buffer.history.compress();
        let bytes = buffer.history.bytes();
        assert!(bytes < 600_000, "{bytes} bytes");
    }

    #[test]
    fn finds_updates_in_any_parts() {
        let bytes = b"a\x1b[?20\x1b[?2026hb\x1b[?2026l\x1b[31m\x1b[3J";
        for split in 0..bytes.len() {
            let mut finder = Finder::default();
            let mut all = Vec::new();
            for mut part in [&bytes[..split], &bytes[split..]] {
                while let Some((found, end)) = finder.find(part) {
                    all.push(found);
                    part = &part[end..];
                }
            }
            assert_eq!(all, [Found::UpdateStarts, Found::UpdateEnds, Found::Clear], "{split}");
        }
    }

    #[test]
    fn a_long_update_keeps_its_history() {
        let mut buffer = buffer(10, 3);
        buffer.feed(b"\x1b[?2026h");
        buffer.feed(&numbers(0..5000));
        assert!(buffer.updating.is_some());
        buffer.feed(b"\x1b[?2026l");
        assert!(buffer.updating.is_none());
        assert_eq!(buffer.history.rows(), 4998);
    }

    #[test]
    fn trimming_changes_nothing_that_shows() {
        let mut buffer = buffer(10, 4);
        buffer.feed(&numbers(0..100));
        buffer.feed(b"\x1b[31mred\x1b[2;3H");
        let before = buffer.frame();
        buffer.trim();
        assert_eq!(buffer.frame(), before);
        // Resizing while a full screen program runs, then going back.
        buffer.feed(b"\x1b[?1049h\x1b[Hfull");
        for (cols, rows) in [(20, 9), (8, 3), (10, 4)] {
            buffer.resize(GridSize(TerminalSize { cols, rows }));
            let before = buffer.frame();
            buffer.trim();
            assert_eq!(buffer.frame(), before);
            assert!(buffer.full_screen());
        }
        assert_eq!(shown(&mut buffer)[0], "full");
        buffer.feed(b"\x1b[?1049l");
        assert!(shown(&mut buffer).contains(&"99".to_owned()));
        buffer.feed(&numbers(100..200));
        buffer.scroll(1000);
        assert_eq!(shown(&mut buffer), ["0", "1", "2", "3"]);
    }

    #[test]
    fn narrowing_loses_no_text() {
        let mut buffer = buffer(100, 10);
        buffer.feed("0123456789".repeat(100).as_bytes());
        buffer.resize(GridSize(TerminalSize { cols: 10, rows: 10 }));
        assert_eq!(buffer.history.rows() + 10, 100);
    }

    /// Prints how fast output is handled. Run it with
    /// `cargo test --release -p mustercode-daemon speed -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn speed() {
        let colours = "\x1b[32mgreen\x1b[0m and \x1b[1;34mblue\x1b[0m ";
        for (name, line) in [
            ("short lines", "1234567\r\n".to_owned()),
            ("full lines", format!("{}\r\n", "word ".repeat(18))),
            ("coloured lines", format!("{}\r\n", colours.repeat(4))),
            ("one line redrawn", format!("\r{}", "word ".repeat(18))),
        ] {
            let bytes = line.repeat(20_000_000 / line.len()).into_bytes();
            let mut whole = buffer(100, 30);
            let start = Instant::now();
            bytes.chunks(PIECE).for_each(|piece| whole.feed(piece));
            let total = start.elapsed();
            let mut library = buffer(100, 30);
            let start = Instant::now();
            for piece in bytes.chunks(PIECE) {
                library.parser.advance(&mut library.term, piece);
                library.term.grid_mut().clear_history();
            }
            let alone = start.elapsed();
            println!("{name}: {} MB/s, library alone {} MB/s", rate(total), rate(alone));
        }
        let mut buffer = buffer(200, 60);
        buffer.feed("some words on a line, \x1b[31mred\x1b[0m\r\n".repeat(100).as_bytes());
        let mut known = Vec::new();
        let start = Instant::now();
        for _ in 0..1000 {
            changed_lines(buffer.frame(), &mut known);
        }
        println!("one frame: {:?}", start.elapsed() / 1000);
    }

    fn rate(time: Duration) -> u64 {
        (20.0 / time.as_secs_f64()) as u64
    }
}

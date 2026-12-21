//! A program in a pseudo-terminal, with its screen and history kept here.

use std::{
    io::{Read as _, Write as _},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Sender, channel},
    },
    time::Duration,
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line as GridLine},
    term::{
        Config, Term, TermMode,
        cell::{Cell, Flags},
    },
    vte::ansi::{self, NamedColor, Processor},
};
use anyhow::{Context as _, Result};
use mustercode_protocol::{Color, Frame, Line, Run, Style, TerminalSize};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::{environment::Environment, lock, platform};

const HISTORY: usize = 10_000;
/// Time for the last output to arrive after the program has ended.
const DRAIN: Duration = Duration::from_millis(100);

pub enum TerminalEvent {
    Output,
    Title(Option<String>),
    Exited(Option<i32>),
}

pub struct Launch<'a> {
    pub command: &'a [String],
    pub cwd: &'a Path,
    pub environment: &'a Environment,
    pub extra: &'a [(&'a str, String)],
    pub size: TerminalSize,
}

pub struct Terminal {
    term: Arc<Mutex<Term<Listener>>>,
    input: Sender<Vec<u8>>,
    /// Closed when the program ends.
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    /// Set by output, cleared when the state has been read from the screen.
    pub changed: Arc<AtomicBool>,
    pub pid: Option<u32>,
    alive: Arc<AtomicBool>,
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
    PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_width: 0,
        pixel_height: 0,
    }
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
                if writer
                    .write_all(&bytes)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        });

        let notify: Notify = Arc::new(notify);
        let listener = Listener {
            input: input.clone(),
            notify: notify.clone(),
        };
        let config = Config {
            scrolling_history: HISTORY,
            ..Config::default()
        };
        let term = Arc::new(Mutex::new(Term::new(
            config,
            &GridSize(launch.size),
            listener,
        )));
        let changed = Arc::new(AtomicBool::new(true));
        let master = Arc::new(Mutex::new(Some(pair.master)));

        std::thread::spawn({
            let (term, changed, notify) = (term.clone(), changed.clone(), notify.clone());
            move || {
                let mut parser: Processor = Processor::new();
                let mut buffer = [0; 64 * 1024];
                while let Ok(count @ 1..) = reader.read(&mut buffer) {
                    parser.advance(&mut *lock(&term), &buffer[..count]);
                    changed.store(true, Ordering::Release);
                    notify(TerminalEvent::Output);
                }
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
        Ok(Self {
            term,
            input,
            master,
            changed,
            pid,
            alive,
        })
    }

    /// Sends input and returns to the newest output.
    pub fn write(&self, bytes: impl Into<Vec<u8>>) -> Result<()> {
        lock(&self.term).scroll_display(Scroll::Bottom);
        self.input
            .send(bytes.into())
            .ok()
            .context("the program has ended")
    }

    pub fn resize(&self, size: TerminalSize) -> Result<bool> {
        let mut term = lock(&self.term);
        if (term.columns(), term.screen_lines()) == (size.cols.into(), size.rows.into()) {
            return Ok(false);
        }
        term.resize(GridSize(size));
        if let Some(master) = &*lock(&self.master) {
            master.resize(pty_size(size))?;
        }
        Ok(true)
    }

    pub fn scroll(&self, lines: i32) {
        lock(&self.term).scroll_display(Scroll::Delta(lines));
    }

    pub fn bracketed_paste(&self) -> bool {
        lock(&self.term).mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// The process group that has the terminal, such as an agent started from a shell.
    #[cfg(unix)]
    pub fn foreground(&self) -> Option<u32> {
        lock(&self.master)
            .as_ref()?
            .process_group_leader()?
            .try_into()
            .ok()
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
        foreground
            .into_iter()
            .chain(self.pid)
            .filter(|_| self.is_alive())
    }

    pub fn hang_up(&self) {
        self.groups().for_each(platform::hang_up);
    }

    pub fn kill(&self) {
        self.groups().for_each(platform::kill);
    }

    /// The newest screen as text, even when the user has scrolled up.
    pub fn screen(&self) -> String {
        let term = lock(&self.term);
        let grid = term.grid();
        let mut text = String::new();
        for line in 0..grid.screen_lines() {
            let start = text.len();
            for cell in &grid[GridLine(line as i32)][Column(0)..] {
                if !cell.flags.intersects(SPACERS) {
                    push_cell(&mut text, cell);
                }
            }
            text.truncate(start + text[start..].trim_end().len());
            text.push('\n');
        }
        text
    }

    pub fn frame(&self) -> Frame {
        let term = lock(&self.term);
        let content = term.renderable_content();
        let offset = content.display_offset;
        let rows = term.screen_lines();
        let row_of = |line: GridLine| usize::try_from(line.0 + offset as i32).ok();
        let mut lines: Vec<Line> = vec![Vec::new(); rows];
        for cell in content.display_iter {
            let Some(line) = row_of(cell.point.line).and_then(|row| lines.get_mut(row)) else {
                continue;
            };
            if !cell.flags.intersects(SPACERS) {
                add_cell(line, cell.point.column.0 as u16, cell.cell);
            }
        }
        let cursor = content.cursor.point;
        let cursor = row_of(cursor.line)
            .filter(|row| *row < rows && content.mode.contains(TermMode::SHOW_CURSOR))
            .map(|row| (cursor.column.0 as u16, row as u16));
        Frame {
            cols: term.columns() as u16,
            rows: rows as u16,
            lines,
            cursor,
            offset,
            history: term.history_size(),
            app_cursor: content.mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: content.mode.contains(TermMode::BRACKETED_PASTE),
        }
    }
}

/// Cells that only mark where a wide character continues.
const SPACERS: Flags = Flags::WIDE_CHAR_SPACER.union(Flags::LEADING_WIDE_CHAR_SPACER);

fn push_cell(text: &mut String, cell: &Cell) {
    if cell.flags.contains(Flags::HIDDEN) || cell.c.is_control() {
        text.push(' ');
        return;
    }
    text.push(cell.c);
    text.extend(cell.zerowidth().into_iter().flatten());
}

fn add_cell(line: &mut Line, col: u16, cell: &Cell) {
    let style = Style {
        fg: color(cell.fg),
        bg: color(cell.bg),
        bold: cell.flags.contains(Flags::BOLD),
        dim: cell.flags.contains(Flags::DIM),
        italic: cell.flags.contains(Flags::ITALIC),
        underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
        strikeout: cell.flags.contains(Flags::STRIKEOUT),
        inverse: cell.flags.contains(Flags::INVERSE),
    };
    let mut text = String::new();
    push_cell(&mut text, cell);
    let visible_style = Style {
        fg: Color::Default,
        bold: false,
        dim: false,
        italic: false,
        ..style
    };
    if text == " " && visible_style == Style::default() {
        return;
    }
    let width = if cell.flags.contains(Flags::WIDE_CHAR) {
        2
    } else {
        1
    };
    let single = |run: &Run| run.text.chars().count() == usize::from(run.width);
    match line.last_mut() {
        Some(run)
            if run.style == style
                && run.col + run.width == col
                && single(run)
                && width == 1
                && text.chars().count() == 1 =>
        {
            run.text.push_str(&text);
            run.width += 1;
        }
        _ => line.push(Run {
            col,
            width,
            text,
            style,
        }),
    }
}

fn color(color: ansi::Color) -> Color {
    match color {
        ansi::Color::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        ansi::Color::Indexed(index) => Color::Index(index),
        ansi::Color::Named(name) => match name {
            NamedColor::DimBlack => Color::Index(0),
            NamedColor::DimRed => Color::Index(1),
            NamedColor::DimGreen => Color::Index(2),
            NamedColor::DimYellow => Color::Index(3),
            NamedColor::DimBlue => Color::Index(4),
            NamedColor::DimMagenta => Color::Index(5),
            NamedColor::DimCyan => Color::Index(6),
            NamedColor::DimWhite => Color::Index(7),
            _ => u8::try_from(name as usize)
                .ok()
                .filter(|index| *index < 16)
                .map_or(Color::Default, Color::Index),
        },
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;

    use super::*;

    fn line(bytes: &[u8]) -> Line {
        let size = GridSize(TerminalSize { cols: 20, rows: 2 });
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, bytes);
        let mut line = Line::new();
        for cell in term.renderable_content().display_iter {
            if cell.point.line.0 == 0 && !cell.flags.intersects(SPACERS) {
                add_cell(&mut line, cell.point.column.0 as u16, cell.cell);
            }
        }
        line
    }

    #[test]
    fn groups_cells_by_style() {
        let line = line(b"ab\x1b[31mcd\x1b[0m   e");
        let runs: Vec<_> = line
            .iter()
            .map(|r| (r.col, r.width, r.text.as_str()))
            .collect();
        assert_eq!(runs, [(0, 2, "ab"), (2, 2, "cd"), (7, 1, "e")]);
        assert_eq!(line[1].style.fg, Color::Index(1));
    }

    #[test]
    fn wide_and_combined_characters_stand_alone() {
        let line = line("a日b e\u{301}f".as_bytes());
        let runs: Vec<_> = line
            .iter()
            .map(|r| (r.col, r.width, r.text.as_str()))
            .collect();
        assert_eq!(
            runs,
            [
                (0, 1, "a"),
                (1, 2, "日"),
                (3, 1, "b"),
                (5, 1, "e\u{301}"),
                (6, 1, "f")
            ]
        );
    }

    #[test]
    fn coloured_blanks_are_kept() {
        assert_eq!(line(b"\x1b[41m  \x1b[0m")[0].width, 2);
        assert!(line(b"\x1b[31m  \x1b[0m").is_empty());
    }
}

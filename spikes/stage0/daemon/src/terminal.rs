//! A program in a pseudo-terminal, with its screen and history kept here.

use std::{
    io::{Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    term::{Config, Term, TermMode, cell::Flags},
    vte::ansi::{self, NamedColor, Processor},
};
use anyhow::Result;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use proto::{Color, Frame, Run};

type Writer = Arc<Mutex<Box<dyn Write + Send>>>;

#[derive(Clone)]
struct Listener {
    writer: Writer,
    title: Arc<Mutex<Option<String>>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            // Answers to queries such as cursor position. Programs wait for them.
            Event::PtyWrite(text) => {
                let _ = self.writer.lock().unwrap().write_all(text.as_bytes());
            }
            Event::Title(title) => *self.title.lock().unwrap() = Some(title),
            _ => {}
        }
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct Terminal {
    term: Arc<Mutex<Term<Listener>>>,
    writer: Writer,
    master: Mutex<Box<dyn MasterPty + Send>>,
    pub title: Arc<Mutex<Option<String>>>,
    pub dirty: Arc<AtomicBool>,
    pub pid: Option<u32>,
}

impl Terminal {
    pub fn spawn(
        command: &[String],
        cwd: &str,
        env: &[(String, String)],
        cols: u16,
        rows: u16,
        on_exit: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size)?;
        let mut builder = CommandBuilder::new(&command[0]);
        builder.args(&command[1..]);
        builder.cwd(cwd);
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        for name in crate::HIDDEN_ENV {
            builder.env_remove(name);
        }
        for (name, value) in env {
            builder.env(name, value);
        }
        let mut child = pair.slave.spawn_command(builder)?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let writer: Writer = Arc::new(Mutex::new(pair.master.take_writer()?));
        let title = Arc::new(Mutex::new(None));
        let listener = Listener {
            writer: writer.clone(),
            title: title.clone(),
        };
        let term = Arc::new(Mutex::new(Term::new(
            Config {
                scrolling_history: 10_000,
                ..Default::default()
            },
            &Size {
                cols: cols.into(),
                rows: rows.into(),
            },
            listener,
        )));
        let dirty = Arc::new(AtomicBool::new(true));
        let pid = child.process_id();

        std::thread::spawn({
            let (term, dirty) = (term.clone(), dirty.clone());
            move || {
                let mut parser: Processor = Processor::new();
                let mut buffer = [0; 65536];
                while let Ok(n @ 1..) = reader.read(&mut buffer) {
                    parser.advance(&mut *term.lock().unwrap(), &buffer[..n]);
                    dirty.store(true, Ordering::Release);
                }
                let _ = child.wait();
                on_exit();
            }
        });

        Ok(Self {
            term,
            writer,
            master: Mutex::new(pair.master),
            title,
            dirty,
            pid,
        })
    }

    pub fn input(&self, data: &str) -> Result<()> {
        self.term.lock().unwrap().scroll_display(Scroll::Bottom);
        self.writer.lock().unwrap().write_all(data.as_bytes())?;
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let mut term = self.term.lock().unwrap();
        if (term.columns(), term.screen_lines()) == (cols.into(), rows.into()) {
            return Ok(());
        }
        term.resize(Size {
            cols: cols.into(),
            rows: rows.into(),
        });
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        self.master.lock().unwrap().resize(size)?;
        self.dirty.store(true, Ordering::Release);
        Ok(())
    }

    pub fn scroll(&self, delta: i32) {
        self.term
            .lock()
            .unwrap()
            .scroll_display(Scroll::Delta(delta));
        self.dirty.store(true, Ordering::Release);
    }

    pub fn frame(&self) -> Frame {
        let term = self.term.lock().unwrap();
        let content = term.renderable_content();
        let offset = content.display_offset;
        let rows = term.screen_lines();
        let mut lines: Vec<Vec<Run>> = vec![Vec::new(); rows];

        for cell in content.display_iter {
            let row = (cell.point.line.0 + offset as i32) as usize;
            let col = cell.point.column.0 as u16;
            if row >= rows
                || cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let mut flags = 0;
            for (flag, bit) in [
                (Flags::BOLD, proto::BOLD),
                (Flags::ITALIC, proto::ITALIC),
                (Flags::UNDERLINE, proto::UNDERLINE),
                (Flags::DIM, proto::DIM),
                (Flags::INVERSE, proto::INVERSE),
            ] {
                if cell.flags.contains(flag) {
                    flags |= bit;
                }
            }
            let c = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\t' {
                ' '
            } else {
                cell.c
            };
            let (fg, bg) = (color(cell.fg), color(cell.bg));
            if c == ' ' && bg == Color::Default && flags & !proto::BOLD == 0 {
                continue;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let line = &mut lines[row];
            match line.last_mut() {
                Some(run)
                    if !wide
                        && !run.wide
                        && (run.fg, run.bg, run.flags) == (fg, bg, flags)
                        && run.col + run.text.chars().count() as u16 == col =>
                {
                    run.text.push(c)
                }
                _ => line.push(Run {
                    col,
                    text: c.into(),
                    fg,
                    bg,
                    flags,
                    wide,
                }),
            }
        }

        let cursor_row = content.cursor.point.line.0 + offset as i32;
        let visible = content.mode.contains(TermMode::SHOW_CURSOR) && (cursor_row as usize) < rows;
        Frame {
            cols: term.columns() as u16,
            rows: rows as u16,
            lines,
            cursor: visible.then_some((content.cursor.point.column.0 as u16, cursor_row as u16)),
            offset,
            history: term.history_size(),
            app_cursor: content.mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: content.mode.contains(TermMode::BRACKETED_PASTE),
        }
    }
}

fn color(color: ansi::Color) -> Color {
    match color {
        ansi::Color::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        ansi::Color::Indexed(index) => Color::Index(index),
        ansi::Color::Named(name) if (name as usize) < 16 => Color::Index(name as u8),
        ansi::Color::Named(name) => match name {
            NamedColor::DimBlack => Color::Index(0),
            NamedColor::DimRed => Color::Index(1),
            NamedColor::DimGreen => Color::Index(2),
            NamedColor::DimYellow => Color::Index(3),
            NamedColor::DimBlue => Color::Index(4),
            NamedColor::DimMagenta => Color::Index(5),
            NamedColor::DimCyan => Color::Index(6),
            NamedColor::DimWhite => Color::Index(7),
            _ => Color::Default,
        },
    }
}

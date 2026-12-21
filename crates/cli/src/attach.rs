//! Shows a session's terminal inside the user's own terminal.

use std::{
    io::{Write as _, stdout},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context as _, Result, bail};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, KeyCode, KeyEventKind, KeyModifiers,
    },
    execute, queue,
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
    terminal::{
        self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate,
        EnterAlternateScreen, LeaveAlternateScreen,
    },
};
use mustercode_protocol::{
    Color as CellColor, Content, Event, Frame, Kind, Request, Response, SessionId, State, Style,
    TerminalSize,
};

use crate::client::{Client, Sender};

struct Screen;

impl Screen {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode().context("this needs a terminal")?;
        execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
        Ok(Self)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            stdout(),
            ResetColor,
            Show,
            DisableBracketedPaste,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Default)]
struct Modes {
    app_cursor: AtomicBool,
    bracketed_paste: AtomicBool,
    rows: std::sync::atomic::AtomicU16,
}

/// Returns why it ended.
pub fn attach(mut client: Client, session: SessionId) -> Result<&'static str> {
    let Response::Sessions(sessions) = client.call(Request::Watch)? else {
        bail!("unexpected answer");
    };
    let info = sessions
        .iter()
        .find(|info| info.id == session)
        .context("no such session")?;
    if info.kind == Kind::Acp {
        bail!("this agent has no terminal; use `read`, `prompt` and `answer`");
    }
    // An ended session can still be looked at, but not resized.
    let alive = info.state != State::Exited;
    let screen = Screen::enter()?;
    if alive {
        client.call(Request::Resize {
            session,
            size: size()?,
        })?;
    }
    client.call(Request::Attach { session })?;
    client.call(Request::Seen { session })?;

    let modes = Arc::new(Modes::default());
    let ending = Arc::new(Mutex::new(None));
    let Client {
        mut sender,
        mut receiver,
    } = client;
    let keyboard = std::thread::spawn({
        let (modes, ending) = (modes.clone(), ending.clone());
        move || {
            let result = keyboard(&mut sender, session, &modes);
            *ending.lock().unwrap() = Some(result.map(|()| "detached"));
            // Turns a finished turn that was watched into "idle", and wakes the
            // reader below, which then sees that it should end.
            let _ = sender.send(Request::Seen { session });
        }
    });

    let mut shown = None;
    let reason = loop {
        let event = receiver.event();
        if let Some(result) = ending.lock().unwrap().take() {
            break result;
        }
        match event {
            Ok(Event::Content {
                content: Content::Frame(frame),
                ..
            }) => {
                modes.app_cursor.store(frame.app_cursor, Ordering::Relaxed);
                modes
                    .bracketed_paste
                    .store(frame.bracketed_paste, Ordering::Relaxed);
                modes.rows.store(frame.rows, Ordering::Relaxed);
                draw(&frame, shown.as_ref())?;
                shown = Some(frame);
            }
            Ok(Event::Content { .. }) => {}
            Ok(Event::Sessions(sessions)) => {
                match sessions.iter().find(|info| info.id == session) {
                    None => break Ok("closed"),
                    Some(info) if alive && info.state == State::Exited => break Ok("exited"),
                    Some(_) => {}
                }
            }
            Err(error) => break Err(error),
        }
    };
    drop(screen);
    // Unless the user detached, it still waits for a key. It ends with us.
    drop(keyboard);
    reason
}

fn size() -> Result<TerminalSize> {
    let (cols, rows) = terminal::size()?;
    Ok(TerminalSize { cols, rows })
}

fn keyboard(sender: &mut Sender, session: SessionId, modes: &Modes) -> Result<()> {
    loop {
        let request = match event::read()? {
            event::Event::Key(key) if key.kind != KeyEventKind::Release => {
                if crate::keys::is_detach(&key) {
                    return Ok(());
                }
                let page = i32::from(modes.rows.load(Ordering::Relaxed)) / 2;
                match key.code {
                    KeyCode::PageUp if key.modifiers == KeyModifiers::SHIFT => Request::Scroll {
                        session,
                        lines: page,
                    },
                    KeyCode::PageDown if key.modifiers == KeyModifiers::SHIFT => Request::Scroll {
                        session,
                        lines: -page,
                    },
                    _ => {
                        match crate::keys::encode(&key, modes.app_cursor.load(Ordering::Relaxed)) {
                            Some(data) => Request::Input { session, data },
                            None => continue,
                        }
                    }
                }
            }
            event::Event::Paste(text) => {
                let text = text.replace('\x1b', "");
                let data = match modes.bracketed_paste.load(Ordering::Relaxed) {
                    true => format!("\x1b[200~{text}\x1b[201~"),
                    false => text.replace("\r\n", "\r").replace('\n', "\r"),
                };
                Request::Input { session, data }
            }
            event::Event::Resize(cols, rows) => Request::Resize {
                session,
                size: TerminalSize { cols, rows },
            },
            _ => continue,
        };
        sender.send(request)?;
    }
}

/// Draws only the lines that changed.
fn draw(frame: &Frame, shown: Option<&Frame>) -> Result<()> {
    let mut out = std::io::BufWriter::new(stdout().lock());
    let shown = shown.filter(|old| (old.cols, old.rows) == (frame.cols, frame.rows));
    queue!(out, BeginSynchronizedUpdate, Hide)?;
    if shown.is_none() {
        queue!(
            out,
            ResetColor,
            SetAttribute(Attribute::Reset),
            Clear(ClearType::All)
        )?;
    }
    for (row, line) in frame.lines.iter().enumerate() {
        if shown.is_some_and(|old| old.lines.get(row) == Some(line)) {
            continue;
        }
        queue!(
            out,
            MoveTo(0, row as u16),
            SetAttribute(Attribute::Reset),
            Clear(ClearType::CurrentLine)
        )?;
        for run in line {
            queue!(out, MoveTo(run.col, row as u16))?;
            set_style(&mut out, &run.style)?;
            queue!(out, Print(&run.text), SetAttribute(Attribute::Reset))?;
        }
    }
    if let Some((col, row)) = frame.cursor {
        queue!(out, MoveTo(col, row), Show)?;
    }
    queue!(out, EndSynchronizedUpdate)?;
    out.flush()?;
    Ok(())
}

fn set_style(out: &mut impl std::io::Write, style: &Style) -> Result<()> {
    let color = |color| match color {
        CellColor::Default => Color::Reset,
        CellColor::Index(index) => Color::AnsiValue(index),
        CellColor::Rgb(r, g, b) => Color::Rgb { r, g, b },
    };
    queue!(
        out,
        SetForegroundColor(color(style.fg)),
        SetBackgroundColor(color(style.bg))
    )?;
    for (on, attribute) in [
        (style.bold, Attribute::Bold),
        (style.dim, Attribute::Dim),
        (style.italic, Attribute::Italic),
        (style.underline, Attribute::Underlined),
        (style.strikeout, Attribute::CrossedOut),
        (style.inverse, Attribute::Reverse),
    ] {
        if on {
            queue!(out, SetAttribute(attribute))?;
        }
    }
    Ok(())
}

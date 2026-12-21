//! Messages between the daemon and its clients: one JSON object per line.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Terminal,
    Acp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Working,
    NeedsYou,
    Done,
    Idle,
    Unknown,
    Exited,
}

impl State {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "working" => Self::Working,
            "needs-you" => Self::NeedsYou,
            "done" => Self::Done,
            "idle" => Self::Idle,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsYou => "needs you",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
            Self::Exited => "exited",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: u32,
    pub kind: Kind,
    pub title: String,
    pub cwd: String,
    pub state: State,
    pub pid: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Color {
    Default,
    Index(u8),
    Rgb(u8, u8, u8),
}

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const UNDERLINE: u8 = 4;
pub const DIM: u8 = 8;
pub const INVERSE: u8 = 16;

/// Cells that share a style. A double-width character is always its own run,
/// so a client can place every run by column.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub col: u16,
    pub text: String,
    pub fg: Color,
    pub bg: Color,
    pub flags: u8,
    pub wide: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<Vec<Run>>,
    /// Column and row, when visible.
    pub cursor: Option<(u16, u16)>,
    /// Lines scrolled up from the bottom, and lines available.
    pub offset: usize,
    pub history: usize,
    pub app_cursor: bool,
    pub bracketed_paste: bool,
}

impl Frame {
    pub fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            let mut col = 0;
            for run in line {
                while col < run.col {
                    out.push(' ');
                    col += 1;
                }
                out.push_str(&run.text);
                col += if run.wide {
                    2
                } else {
                    run.text.chars().count() as u16
                };
            }
            out.truncate(out.trim_end_matches(' ').len());
            out.push('\n');
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Item {
    User(String),
    Agent(String),
    Thought(String),
    Tool {
        id: String,
        title: String,
        status: String,
    },
    Permission {
        request: u64,
        title: String,
        /// Option id and label.
        options: Vec<(String, String)>,
        chosen: Option<String>,
    },
    Note(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ToDaemon {
    /// Receive the session list now and on every change.
    Watch,
    NewTerminal {
        command: Vec<String>,
        cwd: String,
        cols: u16,
        rows: u16,
    },
    NewAcp {
        command: Vec<String>,
        cwd: String,
    },
    Attach {
        id: u32,
    },
    Input {
        id: u32,
        data: String,
    },
    Resize {
        id: u32,
        cols: u16,
        rows: u16,
    },
    Scroll {
        id: u32,
        delta: i32,
    },
    Prompt {
        id: u32,
        text: String,
    },
    Permit {
        id: u32,
        request: u64,
        option: String,
    },
    Report {
        id: u32,
        state: State,
    },
    Close {
        id: u32,
    },
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum FromDaemon {
    Sessions(Vec<SessionInfo>),
    Created { id: u32 },
    Frame { id: u32, frame: Frame },
    Transcript { id: u32, items: Vec<Item> },
    Error(String),
}

/// Holds the socket and log. Private to the current user.
pub fn dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("MUSTERCODE_DIR") {
        return Ok(dir.into());
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is not set")?;
    Ok(PathBuf::from(runtime).join("mustercode-stage0"))
}

pub fn socket() -> Result<PathBuf> {
    Ok(dir()?.join("socket"))
}

pub fn send<T: Serialize>(stream: &mut UnixStream, message: &T) -> Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    Ok(())
}

/// Calls `handle` for each message until it returns false or the peer leaves.
pub fn receive<T: for<'a> Deserialize<'a>>(
    stream: UnixStream,
    mut handle: impl FnMut(T) -> bool,
) -> Result<()> {
    for line in BufReader::new(stream).lines() {
        if !handle(serde_json::from_str(&line?)?) {
            break;
        }
    }
    Ok(())
}

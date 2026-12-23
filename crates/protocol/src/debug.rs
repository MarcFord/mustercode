use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::TaskId;

/// A program that runs under a debugger. A task has at most one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Debugging {
    pub task: TaskId,
    /// The file that it was started from.
    pub path: String,
    pub state: DebugState,
    /// How much it has written so far, in bytes. Ask for it with
    /// [`crate::Request::DebugOutput`]: more is only announced after that.
    pub written: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugState {
    /// It is being built, for example.
    Starting,
    Running,
    Stopped {
        /// Such as "breakpoint", and more if the debugger says more.
        reason: String,
        /// Innermost first.
        frames: Vec<StackFrame>,
    },
    Ended {
        code: Option<i64>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StackFrame {
    pub id: u64,
    pub name: String,
    /// Not every frame has a source.
    pub file: Option<PathBuf>,
    /// From 1.
    pub line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugStep {
    Continue,
    Over,
    Into,
    Out,
    Pause,
    /// Ends the program. If it has ended, this forgets about it.
    Stop,
}

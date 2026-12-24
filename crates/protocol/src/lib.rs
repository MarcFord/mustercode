//! Messages between the daemon and its clients.
//!
//! Each message is one line of JSON. A client sends [`Call`]s and receives
//! [`ServerMessage`]s. The first call must be [`Request::Hello`].

mod client;
mod content;
mod debug;
mod extensions;
mod files;
mod forge;
mod language;
mod review;
mod system;
mod transport;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub use client::*;
pub use content::*;
pub use debug::*;
pub use extensions::*;
pub use files::*;
pub use forge::*;
pub use language::*;
pub use review::*;
use serde::{Deserialize, Serialize};
pub use system::*;
pub use transport::*;

/// Raised whenever a message changes in a way older peers cannot read.
pub const PROTOCOL: u32 = 9;

/// Set in the environment of every program the daemon starts.
pub const SESSION_VARIABLE: &str = "MUSTERCODE_SESSION";
/// Puts all of the daemon's files in one directory. Used by tests.
pub const DIR_VARIABLE: &str = "MUSTERCODE_DIR";

pub type SessionId = u64;
pub type TaskId = u64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Call {
    pub id: u64,
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Hello {
        protocol: u32,
        /// The session this client runs in, when it runs in one.
        session: Option<SessionId>,
    },
    /// Returns the overview, and sends it again whenever it changes.
    Watch,
    Start {
        spec: SessionSpec,
        size: TerminalSize,
        /// Gives a new task a worktree of its own, if it is in a repository.
        #[serde(default)]
        worktree: bool,
        /// Starts a new task about it, which needs a worktree. The first agent
        /// gets an issue as the draft of its first prompt.
        #[serde(default)]
        topic: Option<TopicId>,
    },
    /// Sends the session's content now and whenever it changes.
    Attach {
        session: SessionId,
    },
    Detach {
        session: SessionId,
    },
    /// Returns the session's content once.
    Read {
        session: SessionId,
    },
    /// Raw input for a terminal.
    Input {
        session: SessionId,
        data: String,
    },
    Resize {
        session: SessionId,
        size: TerminalSize,
    },
    /// Positive is towards older output.
    Scroll {
        session: SessionId,
        lines: i32,
    },
    /// Gives an agent its next prompt. From a program inside a session it is a
    /// message to another agent of the same project.
    Prompt {
        session: SessionId,
        text: String,
    },
    /// Answers a permission request from an ACP agent.
    Answer {
        session: SessionId,
        request: u64,
        option: String,
    },
    /// Stops an ACP agent's current turn.
    Cancel {
        session: SessionId,
    },
    /// The user has looked at the session, so "done" becomes "idle".
    Seen {
        session: SessionId,
    },
    /// Sent by an agent's hooks.
    Report {
        session: SessionId,
        report: Report,
    },
    Rename {
        session: SessionId,
        name: Option<String>,
    },
    RenameTask {
        task: TaskId,
        name: Option<String>,
    },
    /// Closes all of the task's sessions, and removes its worktree.
    CloseTask {
        task: TaskId,
        leftover: Leftover,
    },
    /// What closing the task would lose.
    Unfinished {
        task: TaskId,
    },
    Changes {
        task: TaskId,
        against: Against,
    },
    /// Applies a part of a patch to the task's files, or to what is staged.
    Apply {
        task: TaskId,
        patch: String,
        staged: bool,
        reverse: bool,
    },
    /// Stages files, or takes them back. Without paths, all of them.
    Stage {
        task: TaskId,
        paths: Vec<String>,
        staged: bool,
    },
    Commit {
        task: TaskId,
        message: String,
        /// Everything that has changed, not only what is staged.
        all: bool,
    },
    Log {
        task: TaskId,
        limit: usize,
    },
    Branches {
        task: TaskId,
    },
    /// Lists the task's files, without those that git ignores.
    Files {
        task: TaskId,
    },
    /// Renames the branch of a task that has a worktree.
    SwitchBranch {
        task: TaskId,
        branch: String,
        create: bool,
    },
    /// Merges what is new in the base into the task's branch.
    Update {
        task: TaskId,
    },
    AbortMerge {
        task: TaskId,
    },
    /// Moves the base to the task's branch, if nothing has to be merged.
    Land {
        task: TaskId,
    },
    SetReview {
        task: TaskId,
        review: Review,
    },
    /// Gives the review's comments to an agent of the task.
    SendComments {
        task: TaskId,
        session: SessionId,
    },
    /// Lists issues or merge requests.
    Topics {
        project: PathBuf,
        kind: TopicKind,
        search: Search,
    },
    Topic {
        project: PathBuf,
        topic: TopicId,
    },
    NewIssue {
        project: PathBuf,
        title: String,
        text: String,
    },
    ChangeTopic {
        project: PathBuf,
        topic: TopicId,
        change: TopicChange,
    },
    /// A prompt about something, for the user to change and send.
    Brief {
        project: PathBuf,
        about: About,
    },
    /// Suggests a title and a text for the task's merge request.
    Proposal {
        task: TaskId,
    },
    /// Pushes the task's branch and opens a merge request for it.
    Propose {
        task: TaskId,
        proposal: Proposal,
        draft: bool,
    },
    /// Sends the task's commits to its branch on the server.
    Push {
        task: TaskId,
    },
    /// Puts the review's comments on the task's merge request.
    SendReview {
        task: TaskId,
    },
    /// The newest pipeline of a branch, or of the default one.
    Checks {
        project: PathBuf,
        branch: Option<String>,
    },
    /// The end of a job's log.
    CheckLog {
        project: PathBuf,
        check: String,
    },
    /// Runs a job again, or starts one that waits for that.
    RunCheck {
        project: PathBuf,
        check: String,
    },
    /// Brings what is new on the server into the project's own folder.
    Pull {
        project: PathBuf,
    },
    /// Gets the wiki's newest version and lists its pages.
    Wiki {
        project: PathBuf,
    },
    /// Puts edited pages of the wiki on the server.
    PublishWiki {
        project: PathBuf,
    },
    /// Lists a directory as a project, even while nothing runs in it.
    OpenProject {
        path: PathBuf,
    },
    /// Only when nothing runs in it.
    CloseProject {
        path: PathBuf,
    },
    /// Lists the project's files that git ignores, without whole folders.
    Ignored {
        project: PathBuf,
    },
    /// Which of those each new task gets a copy of. Its agents can read them.
    SetCopies {
        project: PathBuf,
        files: Vec<String>,
    },
    /// Starts the language server for a file of the task if needed, and tells
    /// what it can do.
    Help {
        task: TaskId,
        path: String,
        /// The user lets a server run in the code of someone else.
        trusted: bool,
    },
    /// Gives a language server the text of a file, saved or not. Its problems
    /// come as events, now and after each change.
    OpenDocument {
        task: TaskId,
        path: String,
        text: String,
    },
    ChangeDocument {
        task: TaskId,
        path: String,
        edits: Vec<DocumentEdit>,
    },
    SavedDocument {
        task: TaskId,
        path: String,
    },
    CloseDocument {
        task: TaskId,
        path: String,
    },
    /// Files of the task can be different now. Tells its language servers which.
    FilesChanged {
        task: TaskId,
    },
    /// The lines of one file, from 1, that replace the earlier ones.
    SetBreakpoints {
        task: TaskId,
        path: String,
        lines: Vec<u32>,
    },
    /// Runs the program that a file belongs to under a debugger.
    Debug {
        task: TaskId,
        path: String,
        arguments: Vec<String>,
    },
    DebugStep {
        task: TaskId,
        step: DebugStep,
    },
    /// What the program wrote, from this byte on.
    DebugOutput {
        task: TaskId,
        from: u64,
    },
    /// Asks the debugger about a program that stands still, in its protocol.
    AskDebugger {
        task: TaskId,
        method: String,
        params: serde_json::Value,
    },
    /// Asks a language server about an open file, in its own protocol.
    AskLanguage {
        task: TaskId,
        path: String,
        method: String,
        params: serde_json::Value,
    },
    /// What the user is looking at, in a window that has the focus.
    Look {
        session: Option<SessionId>,
    },
    /// Lists the agents that are installed.
    Agents,
    /// Keeps a prompt that is still being written.
    SetDraft {
        session: SessionId,
        text: String,
    },
    Draft {
        session: SessionId,
    },
    /// Earlier prompts, newest first and without repeats.
    Prompts {
        project: Option<PathBuf>,
        contains: String,
        limit: usize,
    },
    /// What the agents of a project told each other, newest first.
    Messages {
        project: PathBuf,
        limit: usize,
    },
    /// Sends a message that was held back, or drops it.
    Release {
        message: u64,
        send: bool,
    },
    /// How often agents may prompt each other after one prompt of the user.
    /// `None` is the usual number, and 0 means never.
    SetChainLimit {
        project: PathBuf,
        limit: Option<u32>,
    },
    /// Those that are installed.
    Extensions,
    /// What the extension in a folder or a git repository is, without adding it.
    InspectExtension {
        source: String,
    },
    /// Adds it, if it is still what the user has agreed to.
    AddExtension {
        source: String,
        agreed: Extension,
    },
    RemoveExtension {
        name: String,
    },
    /// Starts an exited session again, resuming its conversation if possible.
    Restart {
        session: SessionId,
    },
    /// Ends the program and forgets the session.
    Close {
        session: SessionId,
    },
    /// Ends every program and the daemon. Sessions are restored on next start.
    Shutdown,
}

impl Request {
    /// Whether it can take long. Then others are answered in the meantime.
    pub fn is_slow(&self) -> bool {
        matches!(
            self,
            Self::Start { .. }
                | Self::CloseTask { .. }
                | Self::Unfinished { .. }
                | Self::Changes { .. }
                | Self::Apply { .. }
                | Self::Stage { .. }
                | Self::Commit { .. }
                | Self::Log { .. }
                | Self::Branches { .. }
                | Self::Files { .. }
                | Self::SwitchBranch { .. }
                | Self::Update { .. }
                | Self::AbortMerge { .. }
                | Self::Land { .. }
                | Self::SendComments { .. }
                | Self::Topics { .. }
                | Self::Topic { .. }
                | Self::NewIssue { .. }
                | Self::ChangeTopic { .. }
                | Self::Brief { .. }
                | Self::Proposal { .. }
                | Self::Propose { .. }
                | Self::Push { .. }
                | Self::SendReview { .. }
                | Self::Checks { .. }
                | Self::CheckLog { .. }
                | Self::RunCheck { .. }
                | Self::Pull { .. }
                | Self::Wiki { .. }
                | Self::PublishWiki { .. }
                | Self::Ignored { .. }
                | Self::SetCopies { .. }
                | Self::Help { .. }
                | Self::FilesChanged { .. }
                | Self::Debug { .. }
                | Self::DebugStep { .. }
                | Self::AskDebugger { .. }
                | Self::AskLanguage { .. }
                | Self::InspectExtension { .. }
                | Self::AddExtension { .. }
        )
    }

    /// Whether this only looks. Programs inside a session may do nothing else,
    /// apart from reporting their own state.
    pub fn observes(&self) -> bool {
        matches!(
            self,
            Self::Hello { .. }
                | Self::Watch
                | Self::Attach { .. }
                | Self::Detach { .. }
                | Self::Read { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerMessage {
    Reply { id: u64, result: Result<Response, String> },
    Event(Event),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Hello {
        protocol: u32,
        version: String,
        pid: u32,
    },
    Done,
    Overview(Overview),
    Text(String),
    Prompts(Vec<PastPrompt>),
    Messages(Vec<Message>),
    Agents(Vec<Agent>),
    Extensions(Vec<Extension>),
    Extension(Extension),
    Started {
        session: SessionId,
    },
    Unfinished(Unfinished),
    Changes(Changes),
    Log(Vec<Commit>),
    Branches(Vec<String>),
    Files(Vec<String>),
    Topics(Vec<Topic>),
    Discussion(Box<Discussion>),
    /// The one that was just made.
    Topic(TopicId),
    Proposal(Proposal),
    Checks(Checks),
    Wiki(Wiki),
    Content(Content),
    Help(Help),
    DebugOutput {
        text: String,
        end: u64,
    },
    /// What a language server or debugger has answered.
    Answer(serde_json::Value),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Overview(Overview),
    Content {
        session: SessionId,
        content: Content,
    },
    /// Everything that a language server finds wrong in an open file.
    Problems {
        task: TaskId,
        path: String,
        problems: serde_json::Value,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Terminal,
    Acp,
}

/// What to run. `command` holds the program and its arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpec {
    pub kind: Kind,
    pub command: Vec<String>,
    pub cwd: PathBuf,
    pub name: Option<String>,
    /// The task it is part of. Without one, it gets its own.
    #[serde(default)]
    pub task: Option<TaskId>,
}

/// Everything that is going on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    /// In the order they were opened.
    pub projects: Vec<Project>,
    /// Oldest first.
    pub tasks: Vec<TaskInfo>,
    pub sessions: Vec<SessionInfo>,
    pub debugging: Vec<Debugging>,
    /// Messages between agents that wait for the user, oldest first.
    pub held: Vec<Message>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub path: PathBuf,
    /// Ignored files that each new task gets a copy of, such as ".env". Only
    /// the user can choose them, because they can hold secrets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<String>,
    /// How long a chain of agents may get, if not as usual.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_limit: Option<u32>,
}

/// How often agents may prompt each other after one prompt of the user.
pub const CHAIN_LIMIT: u32 = 5;

impl Project {
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into(), copies: vec![], chain_limit: None }
    }

    pub fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        name.to_string_lossy().into_owned()
    }
}

/// A goal, and the agents and terminals that work on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: TaskId,
    pub project: PathBuf,
    /// Chosen by the user.
    pub name: Option<String>,
    /// Without one, it shares the project's own folder.
    #[serde(default)]
    pub worktree: Option<Worktree>,
    #[serde(default)]
    pub review: Review,
    /// The issue it is about.
    #[serde(default)]
    pub issue: Option<u64>,
    #[serde(default)]
    pub merge: Option<TaskMerge>,
    /// Where a debugger stops: lines from 1, by the file's path in the task.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub breakpoints: BTreeMap<String, Vec<u32>>,
}

impl TaskInfo {
    /// Where its files are.
    pub fn folder(&self) -> &Path {
        self.worktree.as_ref().map_or(&self.project, |worktree| &worktree.path)
    }
}

/// A program to start a session with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    pub kind: Kind,
    pub command: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastPrompt {
    /// Seconds since 1970.
    pub time: u64,
    pub project: PathBuf,
    pub text: String,
}

/// What one agent told another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: u64,
    /// Seconds since 1970.
    pub time: u64,
    pub project: PathBuf,
    pub from: SessionId,
    pub to: SessionId,
    /// What the two were called then.
    pub sender: String,
    pub receiver: String,
    /// The user's prompt was 0, and each message after it adds one.
    pub depth: u32,
    /// The receiver acts without asking, so the user decides about the message.
    #[serde(default)]
    pub unattended: bool,
    /// Without what looks like a secret.
    pub text: String,
    pub fate: Fate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fate {
    /// Written down, and about to be sent.
    Sending,
    Sent,
    /// The receiver could not take it.
    Refused,
    /// The user decides, because the chain was too long or the receiver acts
    /// without asking.
    Held,
    Dropped,
}

impl Fate {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Refused => "refused",
            Self::Held => "held",
            Self::Dropped => "dropped",
        }
    }
}

/// Something an agent wants to know before it goes on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub title: String,
    /// For [`Request::Answer`]. Without it, the answer goes into the terminal.
    pub request: Option<u64>,
    pub options: Vec<PermissionOption>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self { cols: 100, rows: 30 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Working,
    /// Waiting for an approval or an answer.
    NeedsYou,
    /// Finished a turn that the user has not looked at.
    Done,
    Idle,
    /// Not an agent, or not possible to tell.
    Unknown,
    Exited,
}

impl State {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsYou => "needs-you",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
            Self::Exited => "exited",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub task: TaskId,
    pub kind: Kind,
    pub command: Vec<String>,
    pub cwd: PathBuf,
    /// Chosen by the user.
    pub name: Option<String>,
    /// Chosen by the program.
    pub title: Option<String>,
    /// The agent that is running, when it is one we know.
    pub agent: Option<String>,
    pub state: State,
    /// When it got into this state, in seconds since 1970.
    pub since: u64,
    /// What it needs you for, as far as we know.
    pub asks: Vec<Ask>,
    /// Turns the agent has finished.
    pub turns: u64,
    /// Whether the agent acts without asking. `None` when it has not said.
    pub unattended: Option<bool>,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    /// Why the session is not running, or was not resumed.
    pub note: Option<String>,
}

impl SessionInfo {
    pub fn label(&self) -> String {
        let label = self.name.as_ref().or(self.title.as_ref());
        label.cloned().unwrap_or_else(|| self.command.join(" "))
    }
}

/// What an agent's hook tells us. Absent fields are unchanged.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub state: Option<State>,
    /// The agent's own id for its conversation, used to resume it.
    pub conversation: Option<String>,
    pub unattended: Option<bool>,
    /// What the agent asks for.
    #[serde(default)]
    pub asks: Option<String>,
}

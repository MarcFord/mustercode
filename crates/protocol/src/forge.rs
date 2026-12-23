//! Issues, merge requests and pipelines: what GitHub and GitLab have in common.
//!
//! GitHub calls a merge request a pull request, and a pipeline its checks.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeKind {
    GitHub,
    GitLab,
}

/// Something that people talk about under a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopicKind {
    Issue,
    Merge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TopicId {
    pub kind: TopicKind,
    pub number: u64,
}

impl TopicId {
    pub const fn issue(number: u64) -> Self {
        Self { kind: TopicKind::Issue, number }
    }

    pub const fn merge(number: u64) -> Self {
        Self { kind: TopicKind::Merge, number }
    }
}

impl std::fmt::Display for TopicId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let sign = if self.kind == TopicKind::Issue { '#' } else { '!' };
        write!(f, "{sign}{}", self.number)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Open,
    /// Open, but not meant to be merged yet.
    Draft,
    Merged,
    Closed,
}

impl Standing {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Draft => "draft",
            Self::Merged => "merged",
            Self::Closed => "closed",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Open | Self::Draft)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Topic {
    pub id: TopicId,
    pub title: String,
    pub author: String,
    pub standing: Standing,
    pub labels: Vec<String>,
    /// For a browser.
    pub url: String,
}

/// Which topics to list. Those changed last come first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Search {
    pub contains: String,
    /// The closed and merged ones instead of the open ones.
    pub closed: bool,
    /// Only those assigned to the user.
    pub mine: bool,
}

/// A topic with everything that was said about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discussion {
    pub topic: Topic,
    pub time: u64,
    /// Markdown, as are all posts. Written by anyone, so never to be trusted.
    pub text: String,
    /// Oldest first.
    pub threads: Vec<Thread>,
    /// There is more than we load.
    pub cut: bool,
    pub merge: Option<Merge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    /// Needed to answer in it. A single comment can have none.
    pub id: Option<String>,
    pub place: Option<Place>,
    /// `None` when it is not something to resolve.
    pub resolved: Option<bool>,
    pub posts: Vec<Post>,
}

/// The line that a thread is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub path: String,
    /// `None` when the line has changed since.
    pub line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub author: String,
    /// Seconds since 1970.
    pub time: u64,
    pub text: String,
}

/// What only a merge request has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Merge {
    pub from: String,
    pub into: String,
    /// It comes from another copy of the repository.
    pub forked: bool,
    /// The newest commit. Merging and approving apply to this one only.
    pub commit: String,
    /// Why it cannot be merged now.
    pub obstacle: Option<String>,
    pub approved: bool,
    /// How the project lets the user merge.
    pub ways: Vec<MergeWay>,
    pub checks: Checks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeWay {
    /// The way the project has set.
    Merge,
    Squash,
    Rebase,
}

/// The state of a pipeline or of one of its jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Running,
    Passed,
    Failed,
    /// Somebody stopped it.
    Stopped,
    Skipped,
    /// It waits until somebody starts it.
    Manual,
}

impl CheckState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Skipped => "skipped",
            Self::Manual => "waits for a start",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    /// Of all together. `None` when there are none.
    pub state: Option<CheckState>,
    pub list: Vec<Check>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    /// For its log, and to run it again. Some are not run by the forge.
    pub id: Option<String>,
    pub name: String,
    /// The stage or workflow it is part of.
    pub group: Option<String>,
    pub state: CheckState,
    /// Its failure does not fail the whole.
    pub optional: bool,
    pub url: Option<String>,
}

/// The merge request of a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskMerge {
    pub number: u64,
    /// Its branch on the server. `None` when that is not ours to push to.
    pub branch: Option<String>,
    pub standing: Standing,
    pub checks: Option<CheckState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopicChange {
    Comment(String),
    Reply {
        thread: String,
        text: String,
    },
    Resolve {
        thread: String,
        resolved: bool,
    },
    Close,
    Reopen,
    /// Ends that a merge request is a draft.
    Ready,
    /// Fails if there is a newer commit than the one the user has seen.
    Approve {
        commit: String,
    },
    Merge {
        commit: String,
        way: MergeWay,
    },
}

/// What to tell an agent about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum About {
    /// What it says and what was said about it.
    Topic(TopicId),
    /// The threads of a merge request that are not resolved.
    Threads(u64),
    /// A job, and the end of its log.
    Check { id: String, name: String },
}

/// A title and a text to begin a merge request with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub title: String,
    pub text: String,
}

/// Our copy of a project's wiki. Its pages are files that can be edited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wiki {
    pub folder: PathBuf,
    pub pages: Vec<String>,
    /// Pages that were edited here and are not on the server yet.
    pub edited: Vec<String>,
}

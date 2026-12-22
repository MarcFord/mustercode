//! What a task has changed, and what the user thinks of it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A task's own copy of the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
    /// The branch it was made from and goes back to. A commit when there was
    /// no branch.
    pub base: String,
    /// The commit it was made from, for when the base is gone.
    pub start: String,
}

/// Which changes to show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Against {
    /// Everything since the task began. Without a worktree, since the last commit.
    Base,
    NotStaged,
    Staged,
    /// What one commit changed.
    Commit(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    /// `None` when no branch is checked out.
    pub branch: Option<String>,
    /// Commits that the base does not have.
    pub ahead: usize,
    /// Commits that only the base has.
    pub behind: usize,
    /// Whether something is staged for the next commit.
    pub staged: bool,
    pub uncommitted: bool,
    /// Whether a merge is not finished.
    pub merging: bool,
    /// Files with conflicts. They are not in the patch.
    pub conflicts: Vec<String>,
    pub patch: String,
    /// The patch was too long, and files at its end are missing.
    pub cut: bool,
}

/// What would be lost if a task's worktree and branch were removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unfinished {
    /// Files with changes that are not committed.
    pub files: usize,
    /// Commits that are in neither the base nor any remote.
    pub commits: usize,
}

impl Unfinished {
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}

impl std::fmt::Display for Unfinished {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let count = |count: usize, one: &str| match count {
            1 => format!("1 {one}"),
            _ => format!("{count} {one}s"),
        };
        let files = format!("{} not committed", count(self.files, "changed file"));
        let commits = format!("{} not merged", count(self.commits, "commit"));
        match (self.files, self.commits) {
            (0, _) => f.write_str(&commits),
            (_, 0) => f.write_str(&files),
            _ => write!(f, "{files} and {commits}"),
        }
    }
}

/// What to do with a worktree that has unfinished work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Leftover {
    /// Do not close the task.
    Refuse,
    /// Leave the worktree and its branch where they are.
    Keep,
    /// Only when the user has said so.
    Discard,
}

/// The user's review of a task so far.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub comments: Vec<Comment>,
    /// Hashes of the parts that the user agrees with.
    pub accepted: Vec<u64>,
}

/// Something for the agent to change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub path: String,
    pub line: u32,
    /// The line is from before the change.
    pub old: bool,
    /// The line itself, because its number can change.
    pub quote: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub id: String,
    pub author: String,
    /// Seconds since 1970.
    pub time: u64,
    pub subject: String,
}

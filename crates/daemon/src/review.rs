//! What can be done with a task's changes.

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{
    Against, Changes, Comment, Commit, Review, SessionId, TaskId, TaskInfo, Unfinished,
};

use crate::{core::Daemon, git::Git};

impl Daemon {
    /// The user's repository, in which a task's worktree was made.
    fn in_project<T>(&self, task: &TaskInfo, act: impl FnOnce(Git) -> Result<T>) -> Result<T> {
        act(Git { dir: &task.project, environment: self.environment() })
    }

    /// Where the task's files are.
    fn in_task<T>(&self, task: &TaskInfo, act: impl FnOnce(Git) -> Result<T>) -> Result<T> {
        if !task.folder().is_dir() {
            bail!("the task's folder is gone");
        }
        act(Git { dir: task.folder(), environment: self.environment() })
    }

    /// Nothing, if the user has already removed the folder.
    pub fn unfinished(&self, id: TaskId) -> Result<Unfinished> {
        let task = self.task(id)?;
        match &task.worktree {
            Some(worktree) if worktree.path.is_dir() => {
                self.in_task(&task, |git| git.unfinished(worktree))
            }
            _ => Ok(Unfinished::default()),
        }
    }

    pub fn remove_worktree(&self, task: &TaskInfo) -> Result<()> {
        let Some(worktree) = &task.worktree else { return Ok(()) };
        self.in_project(task, |git| git.remove_worktree(worktree))
    }

    pub fn changes(&self, id: TaskId, against: &Against) -> Result<Changes> {
        let task = self.task(id)?;
        self.in_task(&task, |git| git.changes(task.worktree.as_ref(), against))
    }

    pub fn apply(&self, id: TaskId, patch: &str, staged: bool, reverse: bool) -> Result<()> {
        self.in_task(&self.task(id)?, |git| git.apply(patch, staged, reverse))
    }

    pub fn stage(&self, id: TaskId, paths: &[String], staged: bool) -> Result<()> {
        self.in_task(&self.task(id)?, |git| git.stage(paths, staged))
    }

    pub fn commit(&self, id: TaskId, message: &str, all: bool) -> Result<()> {
        self.in_task(&self.task(id)?, |git| git.commit(message, all))
    }

    pub fn log(&self, id: TaskId, limit: usize) -> Result<Vec<Commit>> {
        self.in_task(&self.task(id)?, |git| git.log(limit))
    }

    pub fn branches(&self, id: TaskId) -> Result<Vec<String>> {
        self.in_task(&self.task(id)?, |git| git.branches())
    }

    pub fn files(&self, id: TaskId) -> Result<Vec<String>> {
        self.in_task(&self.task(id)?, |git| git.files())
    }

    /// A task with a worktree keeps to one branch, so there this renames it.
    pub fn switch_branch(&self, id: TaskId, branch: &str, create: bool) -> Result<()> {
        let task = self.task(id)?;
        let Some(worktree) = &task.worktree else {
            return self.in_task(&task, |git| git.switch(branch, create));
        };
        if !create {
            bail!("this task has a branch of its own; start another task for {branch}");
        }
        self.in_task(&task, |git| git.rename_branch(&worktree.branch, branch))?;
        self.change_task(id, |task| {
            if let Some(worktree) = &mut task.worktree {
                worktree.branch = branch.to_owned();
            }
        })
    }

    pub fn update_task(&self, id: TaskId) -> Result<()> {
        let task = self.task(id)?;
        let worktree = task.worktree.as_ref().context("this task has no branch of its own")?;
        self.in_task(&task, |git| git.update(worktree))
    }

    pub fn abort_merge(&self, id: TaskId) -> Result<()> {
        self.in_task(&self.task(id)?, |git| git.abort_merge())
    }

    pub fn land(&self, id: TaskId) -> Result<()> {
        let task = self.task(id)?;
        let worktree = task.worktree.as_ref().context("this task has no branch of its own")?;
        self.in_task(&task, |git| git.land(worktree))
    }

    pub fn set_review(&self, id: TaskId, review: Review) -> Result<()> {
        self.change_task(id, |task| task.review = review)
    }

    /// Gives all comments to an agent as one prompt.
    pub fn send_comments(&self, id: TaskId, session: SessionId) -> Result<()> {
        let task = self.task(id)?;
        if task.review.comments.is_empty() {
            bail!("there are no comments");
        }
        if self.task_of(session)? != id {
            bail!("that agent works on another task");
        }
        let sent = task.review.comments;
        self.send_prompt(session, comments_text(&sent))?;
        // Others can have been written while this was sent.
        self.change_task(id, |task| task.review.comments.retain(|comment| !sent.contains(comment)))
    }
}

fn comments_text(comments: &[Comment]) -> String {
    let mut text = "I reviewed your changes. Please address these comments:\n".to_owned();
    for (number, comment) in comments.iter().enumerate() {
        let Comment { path, line, old, quote, text: comment } = comment;
        let old = if *old { ", before your change" } else { "" };
        text += &format!("\n{}. `{path}`, line {line}{old}\n", number + 1);
        if !quote.trim().is_empty() {
            text += &format!("   > {}\n", quote.trim());
        }
        for line in comment.trim().lines() {
            text += &format!("   {line}\n");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_say_where_they_belong() {
        let comment = |line, old, quote: &str, text: &str| Comment {
            path: "src/a.rs".into(),
            line,
            old,
            quote: quote.into(),
            text: text.into(),
        };
        let comments = [
            comment(3, false, "    let a = 1;", "Name it.\nPlease."),
            comment(9, true, "", "Why?"),
        ];
        let expected = "I reviewed your changes. Please address these comments:\n\n\
            1. `src/a.rs`, line 3\n   > let a = 1;\n   Name it.\n   Please.\n\n\
            2. `src/a.rs`, line 9, before your change\n   Why?\n";
        assert_eq!(comments_text(&comments), expected);
    }
}

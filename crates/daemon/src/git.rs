//! Runs the user's own `git`, so that their settings and hooks apply.
//!
//! Its messages can quote files, so they go to the client and never to the log.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{Against, Changes, Commit, Proposal, Unfinished, Worktree};

use crate::{
    environment::Environment,
    tool::{self, Answer, Keep},
};

/// More than this is not reviewed by hand, and would only cost memory.
const MAX_PATCH: usize = 1024 * 1024;
/// For what needs the network.
const NETWORK_LIMIT: Duration = Duration::from_secs(300);
/// They would make git work on another repository.
const REMOVED: &[&str] = &["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"];

/// A repository, or one of its worktrees.
#[derive(Clone, Copy)]
pub struct Git<'a> {
    pub dir: &'a Path,
    pub environment: &'a Environment,
}

/// Lists new files as changed without changing the user's index.
struct TemporaryIndex(PathBuf);

impl Drop for TemporaryIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Git<'_> {
    fn ask(&self, index: Option<&Path>, arguments: &[&str], input: &str) -> Result<Answer> {
        let mut command = Command::new("git");
        command.envs(self.environment);
        for name in REMOVED {
            command.env_remove(name);
        }
        // Nobody can answer a question here.
        command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true");
        command.env("GIT_OPTIONAL_LOCKS", "0").env("LC_ALL", "C");
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        command.arg("-C").arg(self.dir).args(["-c", "core.quotePath=false"]).args(arguments);
        let network = matches!(arguments.first(), Some(&("push" | "fetch" | "pull" | "clone")));
        tool::run(command, input, Keep::Start(MAX_PATCH), network.then_some(NETWORK_LIMIT))
    }

    fn succeeds(&self, arguments: &[&str]) -> Result<bool> {
        Ok(self.ask(None, arguments, "")?.ok)
    }

    fn with_input(&self, arguments: &[&str], input: &str) -> Result<String> {
        let answer = self.ask(None, arguments, input)?;
        if !answer.ok {
            let output = String::from_utf8_lossy(&answer.output);
            let reason = [answer.error.as_str(), output.trim(), "git failed"];
            bail!("{}", reason.into_iter().find(|text| !text.is_empty()).unwrap_or_default());
        }
        Ok(String::from_utf8_lossy(&answer.output).into_owned())
    }

    fn run(&self, arguments: &[&str]) -> Result<String> {
        self.with_input(arguments, "")
    }

    fn line(&self, arguments: &[&str]) -> Result<String> {
        Ok(self.run(arguments)?.trim_end().to_owned())
    }

    /// Fills this empty folder with the newest files at an address.
    pub fn copy_newest(&self, address: &str) -> Result<()> {
        // A link in it stays a small file, and leads nowhere.
        let links = "core.symlinks=false";
        let how = ["--quiet", "--depth=1", "--no-tags", "--config", links, "--"];
        self.run(&[&["clone"], &how[..], &[address, "."]].concat()).map(drop)
    }

    /// Whether this is the top of a repository that has a commit.
    pub fn has_commits(&self) -> bool {
        self.succeeds(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).unwrap_or(false)
    }

    pub fn branch(&self) -> Option<String> {
        self.line(&["symbolic-ref", "--short", "--quiet", "HEAD"]).ok()
    }

    fn has_branch(&self, branch: &str) -> Result<bool> {
        self.succeeds(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])
    }

    /// Makes a worktree in `folder`, with a branch of the same name.
    pub fn add_worktree(&self, folder: &Path, name: &str) -> Result<Worktree> {
        let start = self.line(&["rev-parse", "HEAD"])?;
        let base = self.branch().unwrap_or_else(|| start.clone());
        self.add_worktree_at(
            folder,
            name,
            &start,
            Worktree { base, start: start.clone(), ..none() },
        )
    }

    /// Makes one that begins at `commit`. Only the base and start of `from` count.
    fn add_worktree_at(
        &self,
        folder: &Path,
        name: &str,
        commit: &str,
        from: Worktree,
    ) -> Result<Worktree> {
        for number in 1..1000 {
            let name = if number == 1 { name.to_owned() } else { format!("{name}-{number}") };
            let (path, branch) = (folder.join(&name), format!("mustercode/{name}"));
            if path.exists() || self.has_branch(&branch)? {
                continue;
            }
            let text = path.to_str().context("the folder's path is not valid text")?;
            self.run(&["worktree", "add", "--quiet", "--no-track", "-b", &branch, text, commit])?;
            return Ok(Worktree { path, branch, ..from });
        }
        bail!("there are too many worktrees named {name}")
    }

    /// Removes a worktree and its branch, with everything in them. Run it in
    /// the main repository.
    pub fn remove_worktree(&self, worktree: &Worktree) -> Result<()> {
        if worktree.path.exists() {
            let path = worktree.path.to_str().context("the folder's path is not valid text")?;
            self.run(&["worktree", "remove", "--force", path])?;
        } else {
            self.run(&["worktree", "prune"])?;
        }
        if self.has_branch(&worktree.branch)? {
            self.run(&["branch", "--quiet", "-D", "--", &worktree.branch])?;
        }
        Ok(())
    }

    /// What to compare with and go back to. It can be a branch of a server.
    fn base(&self, worktree: &Worktree) -> Result<String> {
        for place in ["heads", "remotes"] {
            let branch = format!("refs/{place}/{}", worktree.base);
            if self.succeeds(&["rev-parse", "--verify", "--quiet", &branch])? {
                return Ok(branch);
            }
        }
        Ok(worktree.start.clone())
    }

    pub fn unfinished(&self, worktree: &Worktree) -> Result<Unfinished> {
        let files = self.changed_files()?;
        let base = self.base(worktree)?;
        let branch = format!("refs/heads/{}", worktree.branch);
        let mut arguments = vec!["rev-list", "--count", "HEAD"];
        if self.has_branch(&worktree.branch)? {
            arguments.push(&branch);
        }
        arguments.extend(["--not", &base, "--remotes"]);
        Ok(Unfinished { files, commits: self.line(&arguments)?.parse()? })
    }

    fn changed_files(&self) -> Result<usize> {
        let status =
            self.run(&["status", "--porcelain", "--no-renames", "--untracked-files=all"])?;
        Ok(status.lines().count())
    }

    fn conflicts(&self) -> Result<Vec<String>> {
        let names = self.run(&["diff", "--name-only", "--diff-filter=U", "-z"])?;
        Ok(names.split('\0').filter(|name| !name.is_empty()).map(str::to_owned).collect())
    }

    fn temporary_index(&self) -> Result<TemporaryIndex> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let index = self.dir.join(self.line(&["rev-parse", "--git-path", "index"])?);
        let name = format!("mustercode-index-{}", COUNT.fetch_add(1, Ordering::Relaxed));
        let copy = TemporaryIndex(index.with_file_name(name));
        // There is none before the first file is added.
        if index.exists() {
            std::fs::copy(&index, &copy.0).context("could not read the index")?;
        }
        // A file that cannot be read must not hide the others.
        let add = ["add", "--intent-to-add", "--ignore-errors", "--", "."];
        self.ask(Some(&copy.0), &add, "")?;
        Ok(copy)
    }

    pub fn changes(&self, worktree: Option<&Worktree>, against: &Against) -> Result<Changes> {
        if !self.succeeds(&["rev-parse", "--git-dir"])? {
            bail!("this folder is not in a git repository");
        }
        if !self.has_commits() {
            bail!("the repository has no commits yet");
        }
        let base = worktree.map(|worktree| self.base(worktree)).transpose()?;
        let (mut ahead, mut behind) = (0, 0);
        if let Some(base) = &base {
            let range = format!("{base}...HEAD");
            let counts = self.line(&["rev-list", "--left-right", "--count", &range])?;
            let mut counts = counts.split_whitespace().map(str::parse);
            (behind, ahead) =
                (counts.next().transpose()?.unwrap_or(0), counts.next().transpose()?.unwrap_or(0));
        }
        let conflicts = self.conflicts()?;

        // Whatever the user's settings are, this is what the window can read.
        let mut arguments = vec!["diff"];
        if let Against::Commit(_) = against {
            arguments = vec!["show", "--format=", "--first-parent", "-m"];
        }
        arguments.extend(["--no-color", "--no-ext-diff", "--no-textconv", "--find-renames"]);
        arguments.extend(["--unified=3", "--src-prefix=a/", "--dst-prefix=b/"]);
        arguments.extend(["--submodule=short"]);
        let mut index = None;
        let from;
        match against {
            Against::Base => {
                index = Some(self.temporary_index()?);
                from = match &base {
                    Some(base) => self.line(&["merge-base", base, "HEAD"])?,
                    None => "HEAD".to_owned(),
                };
                arguments.push(&from);
            }
            Against::NotStaged => index = Some(self.temporary_index()?),
            Against::Staged => arguments.push("--cached"),
            Against::Commit(id) => {
                if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
                    bail!("that is not a commit");
                }
                arguments.push(id);
            }
        }
        // Git shows those in a form of their own.
        let without: Vec<_> =
            conflicts.iter().map(|path| format!(":(top,exclude,literal){path}")).collect();
        arguments.push("--");
        if !matches!(against, Against::Commit(_)) && !without.is_empty() {
            arguments.push(":(top)");
            arguments.extend(without.iter().map(String::as_str));
        }
        let answer = self.ask(index.as_ref().map(|index| index.0.as_path()), &arguments, "")?;
        if !answer.ok {
            bail!("{}", answer.error);
        }
        let mut patch = String::from_utf8_lossy(&answer.output).into_owned();
        if answer.cut {
            patch.truncate(patch.rfind("\ndiff --git ").map_or(0, |end| end + 1));
        }
        Ok(Changes {
            branch: self.branch(),
            ahead,
            behind,
            staged: !self.succeeds(&["diff", "--cached", "--quiet"])?,
            uncommitted: self.changed_files()? > 0,
            merging: self.succeeds(&["rev-parse", "--verify", "--quiet", "MERGE_HEAD"])?,
            conflicts,
            patch,
            cut: answer.cut,
        })
    }

    /// Applies a part of a patch to the files, or to what is staged. Git
    /// refuses it if the lines around it are not what they were.
    pub fn apply(&self, patch: &str, staged: bool, reverse: bool) -> Result<()> {
        let mut arguments = vec!["apply", "--whitespace=nowarn"];
        arguments.extend(staged.then_some("--cached"));
        arguments.extend(reverse.then_some("--reverse"));
        self.with_input(&arguments, patch).context("the files have changed since")?;
        Ok(())
    }

    /// Without paths, all of them.
    pub fn stage(&self, paths: &[String], staged: bool) -> Result<()> {
        let mut arguments = match staged {
            true => vec!["add", "--all", "--"],
            false => vec!["reset", "--quiet", "--"],
        };
        let paths: Vec<_> = paths.iter().map(|path| format!(":(top,literal){path}")).collect();
        arguments.extend(paths.iter().map(String::as_str));
        self.run(&arguments).map(drop)
    }

    pub fn commit(&self, message: &str, all: bool) -> Result<()> {
        if message.trim().is_empty() {
            bail!("the commit needs a message");
        }
        if all {
            if !self.conflicts()?.is_empty() {
                bail!("resolve the conflicts first");
            }
            self.stage(&[], true)?;
        }
        self.with_input(&["commit", "--quiet", "--file=-"], message).map(drop)
    }

    pub fn log(&self, limit: usize) -> Result<Vec<Commit>> {
        let limit = format!("--max-count={limit}");
        let log = self.run(&["log", &limit, "--no-color", "--format=%H%x1f%an%x1f%ct%x1f%s"])?;
        let commit = |line: &str| {
            let mut fields = line.splitn(4, '\u{1f}').map(str::to_owned);
            Some(Commit {
                id: fields.next()?,
                author: fields.next()?,
                time: fields.next()?.parse().ok()?,
                subject: fields.next()?,
            })
        };
        Ok(log.lines().filter_map(commit).collect())
    }

    /// The local branches, last used first.
    pub fn branches(&self) -> Result<Vec<String>> {
        let format = "--format=%(refname:short)";
        let list = self.run(&["for-each-ref", "--sort=-committerdate", format, "refs/heads"])?;
        Ok(list.lines().map(str::to_owned).collect())
    }

    /// Without those that are ignored. A very long list is cut.
    pub fn files(&self) -> Result<Vec<String>> {
        let arguments = ["ls-files", "--cached", "--others", "--exclude-standard", "-z"];
        let list = self.run(&arguments)?;
        // The last one can be cut off, or empty.
        let mut files: Vec<_> = list.split('\0').map(str::to_owned).collect();
        files.pop();
        files.sort_unstable();
        // A file with a conflict is listed several times.
        files.dedup();
        Ok(files)
    }

    /// Files that git ignores. A folder that it ignores as a whole, such as
    /// that of a build, is left out.
    pub fn ignored(&self) -> Result<Vec<String>> {
        let arguments =
            ["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"];
        let list = self.run(&arguments)?;
        // The last one can be cut off, or empty.
        let mut files: Vec<_> = list.split('\0').map(str::to_owned).collect();
        files.pop();
        files.retain(|file| !file.ends_with('/'));
        files.sort_unstable();
        Ok(files)
    }

    /// Those that git ignores here. A tracked file is not ignored.
    pub fn only_ignored(&self, files: &[String]) -> Result<Vec<String>> {
        if files.is_empty() {
            return Ok(vec![]);
        }
        let arguments = ["check-ignore", "-z", "--stdin"];
        let answer = self.ask(None, &arguments, &(files.join("\0") + "\0"))?;
        // It also fails when there are none, but then says nothing.
        if !answer.ok && !answer.error.is_empty() {
            bail!("{}", answer.error);
        }
        let list = String::from_utf8_lossy(&answer.output);
        Ok(list.split('\0').filter(|file| !file.is_empty()).map(str::to_owned).collect())
    }

    /// Copies these files into the worktree, and returns how many were left
    /// out. One that git does not ignore there is: a commit would have it.
    pub fn copy_ignored(&self, worktree: &Path, files: &[String]) -> usize {
        let there = Git { dir: worktree, environment: self.environment };
        let ignored = there.only_ignored(files).unwrap_or_default();
        let copy = |file: &String| {
            let (from, to) = (self.dir.join(file), worktree.join(file));
            if !from.is_file() || to.symlink_metadata().is_ok() {
                return false;
            }
            let folder = to.parent().is_some_and(|folder| std::fs::create_dir_all(folder).is_ok());
            folder && std::fs::copy(from, to).is_ok()
        };
        files.len() - ignored.iter().filter(|file| copy(file)).count()
    }

    fn check_branch(&self, name: &str) -> Result<()> {
        if name.starts_with('-') || !self.succeeds(&["check-ref-format", "--branch", name])? {
            bail!("{name:?} is not a name for a branch");
        }
        Ok(())
    }

    pub fn rename_branch(&self, old: &str, new: &str) -> Result<()> {
        self.check_branch(new)?;
        self.run(&["branch", "--move", "--", old, new]).map(drop)
    }

    pub fn switch(&self, branch: &str, create: bool) -> Result<()> {
        self.check_branch(branch)?;
        let mut arguments = vec!["switch", "--quiet"];
        arguments.extend(create.then_some("--create"));
        arguments.push(branch);
        self.run(&arguments).map(drop)
    }

    /// Brings what is new in the base into the worktree. Conflicts stay in the
    /// files, and [`Git::changes`] lists them.
    pub fn update(&self, worktree: &Worktree) -> Result<()> {
        let base = self.base(worktree)?;
        if let Some((remote, branch)) =
            base.strip_prefix("refs/remotes/").and_then(|name| name.split_once('/'))
        {
            self.fetch(remote, &format!("+refs/heads/{branch}:{base}"))?;
        }
        let result = self.run(&["merge", "--quiet", "--no-edit", &base]);
        if result.is_err() && !self.conflicts()?.is_empty() {
            return Ok(());
        }
        result.map(drop)
    }

    // Servers

    /// The server that the project is on, and its address.
    pub fn remote(&self) -> Result<(String, Vec<String>)> {
        let remotes = self.run(&["remote"])?;
        let mut remotes = remotes.lines();
        let first = remotes.next().context("this project is not connected to a server")?;
        let name = if first == "origin" || remotes.any(|name| name == "origin") {
            "origin"
        } else {
            first
        };
        // As it is written, and with the user's own short forms replaced.
        let written = self.line(&["config", "--get", &format!("remote.{name}.url")]);
        let full = self.line(&["remote", "get-url", "--", name]);
        Ok((name.to_owned(), [written, full].into_iter().flatten().collect()))
    }

    /// What the server calls a base branch. `None` if it is not a branch.
    pub fn server_name(&self, base: &str) -> Result<Option<String>> {
        if self.has_branch(base)? {
            return Ok(Some(base.to_owned()));
        }
        let remote = format!("refs/remotes/{base}");
        let known = self.succeeds(&["show-ref", "--verify", "--quiet", &remote])?;
        let name = base.split_once('/').filter(|_| known);
        Ok(name.map(|(_, name)| name.to_owned()))
    }

    pub fn head(&self) -> Result<String> {
        self.line(&["rev-parse", "HEAD"])
    }

    pub fn is_clean(&self) -> Result<bool> {
        Ok(self.changed_files()? == 0)
    }

    /// Never replaces commits on the server that we do not have.
    pub fn push(&self, remote: &str, branch: &str) -> Result<()> {
        self.check_branch(branch)?;
        let to = format!("HEAD:refs/heads/{branch}");
        self.run(&["push", "--quiet", "--set-upstream", remote, &to]).map(drop)
    }

    fn fetch(&self, remote: &str, reference: &str) -> Result<()> {
        self.run(&["fetch", "--quiet", "--no-tags", remote, reference]).map(drop)
    }

    /// Brings what is new into the branch that is checked out, if that needs
    /// no merge.
    pub fn pull(&self) -> Result<()> {
        self.run(&["pull", "--quiet", "--ff-only"]).map(drop)
    }

    /// A worktree with the commits of a merge request.
    pub fn add_merge_worktree(
        &self,
        folder: &Path,
        name: &str,
        reference: &str,
        into: &str,
    ) -> Result<Worktree> {
        self.check_branch(into)?;
        let (remote, _) = self.remote()?;
        let base = format!("{remote}/{into}");
        let kept = format!("refs/mustercode/{name}");
        self.fetch(&remote, &format!("+refs/heads/{into}:refs/remotes/{base}"))?;
        self.fetch(&remote, &format!("+{reference}:{kept}"))?;
        let commit = self.line(&["rev-parse", &kept])?;
        let start = self.line(&["merge-base", &format!("refs/remotes/{base}"), &commit])?;
        let made = self.add_worktree_at(folder, name, &commit, Worktree { base, start, ..none() });
        self.run(&["update-ref", "-d", &kept])?;
        made
    }

    /// What the commits say, for a merge request.
    pub fn proposal(&self, base: &str) -> Result<Proposal> {
        let range = format!("{base}..HEAD");
        let log =
            self.run(&["log", "--reverse", "--no-merges", "--format=%s%x1f%b%x1e", &range])?;
        let commits: Vec<_> = log
            .split('\u{1e}')
            .filter_map(|commit| commit.trim_start().split_once('\u{1f}'))
            .collect();
        Ok(match commits.as_slice() {
            [] => Proposal::default(),
            [(title, text)] => {
                Proposal { title: (*title).to_owned(), text: text.trim().to_owned() }
            }
            [(title, _), ..] => Proposal {
                title: (*title).to_owned(),
                text: commits.iter().map(|(title, _)| format!("- {title}\n")).collect(),
            },
        })
    }

    /// The base as git knows it, for [`Git::proposal`].
    pub fn base_of(&self, worktree: Option<&Worktree>, branch: &str) -> Result<String> {
        match worktree {
            Some(worktree) => self.base(worktree),
            None => {
                self.base(&Worktree { base: branch.to_owned(), start: "HEAD".into(), ..none() })
            }
        }
    }

    pub fn clone_to(&self, address: &str, folder: &Path) -> Result<()> {
        let folder = folder.to_str().context("the folder's path is not valid text")?;
        self.run(&["clone", "--quiet", "--config=core.symlinks=false", "--", address, folder])
            .map(drop)
    }

    /// Files that differ from the last commit, new ones included.
    pub fn edited(&self) -> Result<Vec<String>> {
        let status = ["status", "--porcelain", "--no-renames", "--untracked-files=all", "-z"];
        let list = self.run(&status)?;
        Ok(list.split('\0').filter_map(|line| line.get(3..)).map(str::to_owned).collect())
    }

    /// Our commits come after what others have added in the meantime.
    pub fn publish(&self) -> Result<()> {
        let behind = self.run(&["pull", "--quiet", "--rebase"]);
        if behind.is_err() {
            let _ = self.run(&["rebase", "--abort"]);
            behind.context("somebody else has changed the same page")?;
        }
        self.run(&["push", "--quiet"]).map(drop)
    }

    pub fn abort_merge(&self) -> Result<()> {
        self.run(&["merge", "--abort"]).map(drop)
    }

    /// Moves the base to the worktree's branch, if that has everything the base
    /// has. So this never makes a conflict in the user's own checkout.
    pub fn land(&self, worktree: &Worktree) -> Result<()> {
        if self.changed_files()? > 0 {
            bail!("commit the changes first");
        }
        let base = self.base(worktree)?;
        if base.starts_with("refs/remotes/") {
            bail!("{} is on the server; merge the task's merge request instead", worktree.base);
        }
        let Some(name) = base.strip_prefix("refs/heads/") else {
            bail!("the branch {} is gone", worktree.base);
        };
        let new = self.line(&["rev-parse", "HEAD"])?;
        if !self.succeeds(&["merge-base", "--is-ancestor", &base, &new])? {
            bail!("{name} has new commits; update the task from it first");
        }
        let checkouts = self.run(&["worktree", "list", "--porcelain", "-z"])?;
        let checkout = checkouts.split("\0\0").find_map(|entry| {
            let mut lines = entry.trim_start_matches('\0').split('\0');
            let path = lines.next()?.strip_prefix("worktree ")?;
            lines.any(|line| line.strip_prefix("branch ") == Some(&base)).then_some(path)
        });
        match checkout {
            // Git refuses if this would overwrite something that is not committed.
            Some(path) => Git { dir: Path::new(path), ..*self }
                .run(&["merge", "--quiet", "--ff-only", &new])
                .map(drop),
            None => {
                let old = self.line(&["rev-parse", &base])?;
                self.run(&["update-ref", &base, &new, &old]).map(drop)
            }
        }
    }
}

fn none() -> Worktree {
    let empty = String::new;
    Worktree { path: PathBuf::new(), branch: empty(), base: empty(), start: empty() }
}

/// A name for a folder and a branch, from what the user called the task.
pub fn slug(name: &str) -> Option<String> {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        match c {
            'a'..='z' | '0'..='9' => slug.push(c),
            _ if slug.is_empty() || slug.ends_with('-') => {}
            _ => slug.push('-'),
        }
        if slug.len() >= 40 {
            break;
        }
    }
    Some(slug.trim_end_matches('-').to_owned()).filter(|slug| !slug.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Repository {
        dir: tempfile::TempDir,
        environment: Environment,
    }

    impl Repository {
        /// Without the developer's own settings.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let settings = dir.path().join("settings");
            std::fs::write(&settings, "[user]\nname = a\nemail = a@example.com\n").unwrap();
            let mut environment: Environment = std::env::vars().collect();
            environment.insert("GIT_CONFIG_GLOBAL".into(), settings.to_str().unwrap().into());
            environment.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
            let this = Self { dir, environment };
            std::fs::create_dir(this.main()).unwrap();
            this.git(&this.main()).run(&["init", "--quiet", "--initial-branch=main"]).unwrap();
            this
        }

        fn with_commit() -> Self {
            let this = Self::new();
            let lines: String = (1..=30).map(|line| format!("line {line}\n")).collect();
            std::fs::write(this.main().join("a.txt"), lines).unwrap();
            this.git(&this.main()).commit("first", true).unwrap();
            this
        }

        fn main(&self) -> PathBuf {
            self.dir.path().join("main")
        }

        fn git<'a>(&'a self, dir: &'a Path) -> Git<'a> {
            Git { dir, environment: &self.environment }
        }

        fn worktree(&self) -> Worktree {
            let folder = self.dir.path().join("trees");
            std::fs::create_dir_all(&folder).unwrap();
            self.git(&self.main()).add_worktree(&folder, "fix").unwrap()
        }
    }

    fn replace(path: &Path, old: &str, new: &str) {
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains(old));
        std::fs::write(path, text.replace(old, new)).unwrap();
    }

    fn hunks(patch: &str) -> (String, Vec<String>) {
        let mut parts = patch.split("\n@@ ");
        let header = parts.next().unwrap().to_owned();
        (header, parts.map(|part| format!("\n@@ {}\n", part.trim_end_matches('\n'))).collect())
    }

    #[test]
    fn copies_only_what_is_ignored_in_the_worktree_too() {
        let repository = Repository::with_commit();
        let main = repository.main();
        std::fs::write(main.join(".gitignore"), ".env\n/build/\n*.key\n").unwrap();
        repository.git(&main).commit("ignore", true).unwrap();
        std::fs::create_dir_all(main.join("build")).unwrap();
        std::fs::create_dir_all(main.join("web")).unwrap();
        for file in [".env", "build/big", "web/.env", "web/page", "new.local"] {
            std::fs::write(main.join(file), file).unwrap();
        }
        // This one is ignored only here, not in what the task gets.
        std::fs::write(main.join(".gitignore"), ".env\n/build/\n*.key\nnew.local\n").unwrap();
        let git = repository.git(&main);
        assert_eq!(git.ignored().unwrap(), [".env", "new.local", "web/.env"]);

        let tree = repository.worktree();
        let files = [".env", "web/.env", "new.local", "a.txt", "gone.key"].map(String::from);
        assert_eq!(git.copy_ignored(&tree.path, &files), 3);
        let read = |file: &str| std::fs::read_to_string(tree.path.join(file));
        assert_eq!(read(".env").unwrap(), ".env");
        assert_eq!(read("web/.env").unwrap(), "web/.env");
        assert!(read("new.local").is_err());
        assert!(!repository.git(&tree.path).files().unwrap().iter().any(|f| f.contains("env")));
        // A copy never replaces what is there.
        std::fs::write(tree.path.join(".env"), "changed").unwrap();
        git.copy_ignored(&tree.path, &files);
        assert_eq!(read(".env").unwrap(), "changed");
    }

    #[test]
    fn shows_new_changed_and_committed_files_without_staging_them() {
        let repository = Repository::with_commit();
        let tree = repository.worktree();
        assert_eq!((tree.branch.as_str(), tree.base.as_str()), ("mustercode/fix", "main"));
        let git = repository.git(&tree.path);
        let clean = git.changes(Some(&tree), &Against::Base).unwrap();
        assert_eq!((clean.patch.as_str(), clean.uncommitted, clean.ahead), ("", false, 0));

        replace(&tree.path.join("a.txt"), "line 3\n", "line three\n");
        git.commit("second", true).unwrap();
        std::fs::write(tree.path.join("ü b.txt"), "new\n").unwrap();
        let all = git.changes(Some(&tree), &Against::Base).unwrap();
        assert!(all.patch.contains("+line three") && all.patch.contains("+new"));
        assert!(all.patch.contains("b/ü b.txt"));
        assert_eq!((all.ahead, all.behind, all.staged, all.uncommitted), (1, 0, false, true));
        let new = git.changes(Some(&tree), &Against::NotStaged).unwrap();
        assert!(!new.patch.contains("+line three") && new.patch.contains("+new"));
        assert_eq!(git.changes(Some(&tree), &Against::Staged).unwrap().patch, "");

        git.stage(&["ü b.txt".into()], true).unwrap();
        let staged = git.changes(Some(&tree), &Against::Staged).unwrap();
        assert!(staged.staged && staged.patch.contains("+new"));
        assert_eq!(git.files().unwrap(), ["a.txt", "ü b.txt"]);
        let log = git.log(10).unwrap();
        assert_eq!(log.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["second", "first"]);
        let commit = git.changes(None, &Against::Commit(log[0].id.clone())).unwrap();
        assert!(commit.patch.contains("+line three") && !commit.patch.contains("+new"));
        assert!(git.changes(None, &Against::Commit("--output=x".into())).is_err());
        // Nothing of ours stays behind.
        let folder = tree.path.join(git.line(&["rev-parse", "--git-dir"]).unwrap());
        let files = std::fs::read_dir(folder).unwrap().map(|file| file.unwrap().file_name());
        assert!(files.into_iter().all(|name| !name.to_string_lossy().contains("mustercode")));
    }

    #[test]
    fn rejects_one_part_and_refuses_an_old_one() {
        let repository = Repository::with_commit();
        let main = repository.main();
        let (git, file) = (repository.git(&main), main.join("a.txt"));
        replace(&file, "line 3\n", "line three\n");
        replace(&file, "line 25\n", "line twenty-five\n");
        let patch = git.changes(None, &Against::Base).unwrap().patch;
        let (header, parts) = hunks(&patch);
        assert_eq!(parts.len(), 2);
        let first = format!("{header}{}", parts[0]);
        git.apply(&first, false, true).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("line 3\n") && text.contains("line twenty-five\n"));
        assert!(git.apply(&first, false, true).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        // It can be taken back.
        git.apply(&first, false, false).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("line three\n"));

        git.apply(&first, true, false).unwrap();
        let staged = git.changes(None, &Against::Staged).unwrap().patch;
        assert!(staged.contains("+line three") && !staged.contains("twenty-five"));
        git.commit("one part", false).unwrap();
        let left = git.changes(None, &Against::Base).unwrap().patch;
        assert!(!left.contains("line three") && left.contains("+line twenty-five"));
        // A patch cannot reach outside the repository.
        let outside = "--- /dev/null\n+++ b/../outside\n@@ -0,0 +1 @@\n+x\n";
        assert!(git.apply(outside, false, false).is_err());
    }

    #[test]
    fn knows_what_would_be_lost() {
        let repository = Repository::with_commit();
        let main = repository.main();
        let tree = repository.worktree();
        let git = repository.git(&tree.path);
        let lost = || {
            let Unfinished { files, commits } = git.unfinished(&tree).unwrap();
            (files, commits)
        };
        assert_eq!(lost(), (0, 0));
        std::fs::create_dir(tree.path.join("new")).unwrap();
        std::fs::write(tree.path.join("new/one"), "1").unwrap();
        std::fs::write(tree.path.join("new/two"), "2").unwrap();
        assert_eq!(lost(), (2, 0));
        assert!(git.land(&tree).is_err());
        git.commit("two files", true).unwrap();
        assert_eq!(lost(), (0, 1));
        // Also when something else is checked out in the worktree.
        git.run(&["switch", "--quiet", "--detach", &tree.start]).unwrap();
        assert_eq!(lost(), (0, 1));
        git.switch(&tree.branch, false).unwrap();

        git.land(&tree).unwrap();
        assert_eq!(lost(), (0, 0));
        assert!(main.join("new/one").exists());
        repository.git(&main).remove_worktree(&tree).unwrap();
        assert!(!tree.path.exists());
        assert_eq!(repository.git(&main).branches().unwrap(), ["main"]);
    }

    #[test]
    fn conflicts_stay_in_the_worktree() {
        let repository = Repository::with_commit();
        let main = repository.main();
        let tree = repository.worktree();
        let git = repository.git(&tree.path);
        replace(&tree.path.join("a.txt"), "line 3\n", "theirs\n");
        git.commit("in the task", true).unwrap();
        replace(&main.join("a.txt"), "line 3\n", "ours\n");
        repository.git(&main).commit("in main", true).unwrap();
        assert!(git.land(&tree).unwrap_err().to_string().contains("update the task"));

        git.update(&tree).unwrap();
        std::fs::write(tree.path.join("other"), "x\n").unwrap();
        for against in [Against::Base, Against::NotStaged] {
            let changes = git.changes(Some(&tree), &against).unwrap();
            assert_eq!(changes.conflicts, ["a.txt"]);
            assert!(changes.merging && !changes.patch.contains("a.txt"));
            assert!(changes.patch.contains("other"));
        }
        assert!(git.commit("with conflicts", true).is_err());
        git.abort_merge().unwrap();
        assert!(git.changes(Some(&tree), &Against::Base).unwrap().conflicts.is_empty());

        git.update(&tree).unwrap();
        std::fs::write(tree.path.join("a.txt"), "both\n").unwrap();
        git.stage(&["a.txt".into()], true).unwrap();
        git.commit("merged", true).unwrap();
        git.land(&tree).unwrap();
        assert_eq!(std::fs::read_to_string(main.join("a.txt")).unwrap(), "both\n");
    }

    #[test]
    fn landing_keeps_what_the_user_has_not_committed() {
        let repository = Repository::with_commit();
        let main = repository.main();
        let tree = repository.worktree();
        let git = repository.git(&tree.path);
        replace(&tree.path.join("a.txt"), "line 3\n", "from the task\n");
        git.commit("in the task", true).unwrap();
        replace(&main.join("a.txt"), "line 9\n", "mine\n");
        assert!(git.land(&tree).is_err());
        assert!(std::fs::read_to_string(main.join("a.txt")).unwrap().contains("mine\n"));
        // The base can also be one that is not checked out.
        repository.git(&main).switch("other", true).unwrap();
        git.land(&tree).unwrap();
        assert!(std::fs::read_to_string(main.join("a.txt")).unwrap().contains("mine\n"));
        assert_eq!(git.unfinished(&tree).unwrap(), Unfinished::default());
    }

    #[test]
    fn names_do_not_clash() {
        let repository = Repository::with_commit();
        let (first, second) = (repository.worktree(), repository.worktree());
        assert_eq!(second.branch, "mustercode/fix-2");
        assert_ne!(first.path, second.path);
        let git = repository.git(&second.path);
        assert!(git.rename_branch(&second.branch, "-d").is_err());
        git.rename_branch(&second.branch, "feature/x").unwrap();
        assert_eq!(git.branch().unwrap(), "feature/x");
        assert!(!Repository::new().git(&repository.dir.path().join("trees")).has_commits());
        assert_eq!(slug("  Fix: the Ünicode bug! ").as_deref(), Some("fix-the-nicode-bug"));
        assert_eq!(slug("日本"), None);
    }

    #[test]
    fn a_long_patch_is_cut_between_files() {
        let repository = Repository::with_commit();
        let main = repository.main();
        for name in ["b", "c", "d"] {
            std::fs::write(main.join(name), format!("{name} line\n").repeat(70_000)).unwrap();
        }
        let changes = repository.git(&main).changes(None, &Against::Base).unwrap();
        assert!(changes.cut && changes.patch.len() <= MAX_PATCH);
        assert!(changes.patch.contains("+++ b/b\n") && !changes.patch.contains("+++ b/d\n"));
        assert!(changes.patch.ends_with("+b line\n"));
    }
}

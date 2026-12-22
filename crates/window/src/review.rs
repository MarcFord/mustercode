//! What a task has changed: accept or reject each part, comment on lines, and
//! commit. It exists only while it is shown. The daemon keeps the review.

use std::{collections::HashSet, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::{
            Diff, DiffAnnotation, DiffConflictResolution, DiffDecoration, DiffEvent, DiffFile,
            DiffLinePosition, DiffLineRange, DiffSide, DiffState,
        },
        h_flex,
        input::{Escape, InputEvent, Textarea, TextareaState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{Against, Changes, Comment, Request, Response, TaskId, TaskInfo};

use crate::{
    commands::{Command, Run, key_text},
    link::Link,
    patch::{self, Line, Part},
    settings::TerminalFont,
};

/// Larger files with conflicts are left to other tools.
const MAX_CONFLICT: u64 = 2 * 1024 * 1024;

pub enum ReviewEvent {
    /// Show this file, at this line.
    Open(String, usize),
    /// Tell the user.
    Say(SharedString),
    /// Give the comments to an agent.
    Send,
}

struct NewComment {
    comment: Comment,
    text: Entity<TextareaState>,
    _events: Subscription,
}

pub struct Review {
    task: TaskInfo,
    link: Rc<Link>,
    against: Against,
    /// Counts requests, so that only the answer to the last one is shown.
    asked: usize,
    changes: Option<Changes>,
    parts: Vec<Part>,
    /// The part that the keys work on.
    at: usize,
    accepted: HashSet<u64>,
    /// Rejected parts, which can be brought back.
    rejected: Vec<String>,
    writing: Option<NewComment>,
    message: Entity<TextareaState>,
    /// The changes know their width only after they have been drawn once.
    draw_again: bool,
    /// Which comments still have their line in what is shown.
    placed: Vec<bool>,
    diff: Entity<DiffState>,
    _events: Vec<Subscription>,
}

impl EventEmitter<ReviewEvent> for Review {}

impl Review {
    pub fn new(
        task: TaskInfo,
        link: Rc<Link>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let diff = cx.new(|cx| DiffState::new([], cx));
        let message = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(1, 6).placeholder("Describe the commit")
        });
        let events = vec![
            cx.subscribe_in(&diff, window, Self::on_diff),
            cx.observe(&diff, |this, _, cx| {
                this.draw_again = true;
                cx.notify();
            }),
            cx.subscribe_in(&message, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { secondary: true, .. } => this.commit(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        ];
        let accepted = task.review.accepted.iter().copied().collect();
        let mut this = Self {
            task,
            link,
            against: Against::Base,
            asked: 0,
            changes: None,
            parts: vec![],
            at: 0,
            accepted,
            rejected: vec![],
            writing: None,
            message,
            draw_again: false,
            placed: vec![],
            diff,
            _events: events,
        };
        this.refresh(cx);
        this
    }

    pub fn task(&self) -> TaskId {
        self.task.id
    }

    pub fn set_task(&mut self, task: &TaskInfo, cx: &mut Context<Self>) {
        if self.task != *task {
            self.task = task.clone();
            self.accepted = task.review.accepted.iter().copied().collect();
            self.place_comments(cx);
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.writing {
            Some(new) => new.text.focus_handle(cx).focus(window, cx),
            None => self.diff.focus_handle(cx).focus(window, cx),
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.diff.focus_handle(cx).contains_focused(window, cx)
            || self.message.focus_handle(cx).is_focused(window)
            || self.writing.as_ref().is_some_and(|new| new.text.focus_handle(cx).is_focused(window))
    }

    /// Asks for the changes again. Nothing here does so by itself.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        let (this, asked) = (cx.weak_entity(), self.asked);
        let request = Request::Changes { task: self.task.id, against: self.against.clone() };
        self.link.ask(request, move |answer, _, cx| {
            let Response::Changes(changes) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                if this.asked == asked && this.changes.as_ref() != Some(&changes) {
                    this.show(changes, cx);
                }
            });
        });
    }

    fn show(&mut self, changes: Changes, cx: &mut Context<Self>) {
        let mut files = DiffFile::parse(&changes.patch).unwrap_or_else(|error| {
            cx.emit(ReviewEvent::Say(format!("Could not read the changes: {error}").into()));
            vec![]
        });
        // The parts and the files are in the same order, as long as both could
        // be read.
        let old = self.part().map(|part| part.hash);
        self.parts = if files.is_empty() { vec![] } else { patch::split(&changes.patch) };
        self.at = self
            .parts
            .iter()
            .position(|part| Some(part.hash) == old)
            .unwrap_or(self.at.min(self.parts.len().saturating_sub(1)));
        files.extend(changes.conflicts.iter().filter_map(|path| {
            let file = self.task.folder().join(path);
            let small = std::fs::metadata(&file).is_ok_and(|data| data.len() < MAX_CONFLICT);
            let text = small.then(|| std::fs::read_to_string(file).ok()).flatten()?;
            DiffFile::parse_conflicts(path.clone(), &text).ok()
        }));
        let had_conflicts = self.changes.as_ref().is_some_and(|old| !old.conflicts.is_empty());
        self.changes = Some(changes);
        self.draw_again = true;
        self.diff.update(cx, |diff, cx| diff.set_files(files, cx));
        self.place_comments(cx);
        if !had_conflicts {
            self.go_to_conflict(cx);
        }
        cx.notify();
    }

    fn on_diff(
        &mut self,
        _: &Entity<DiffState>,
        event: &DiffEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DiffEvent::SelectionEnded(range) => {
                let position =
                    DiffLinePosition::new(range.path().clone(), range.side(), range.start());
                self.go_to_line(&position, cx);
            }
            DiffEvent::ConflictResolved(path, _) => self.resolve(path, cx),
            _ => {}
        }
    }

    /// The first one that still needs a choice, and the line it begins at.
    fn conflict(&self, cx: &App) -> Option<(SharedString, usize, usize)> {
        let diff = self.diff.read(cx);
        diff.files().iter().find_map(|file| {
            let path = file.path();
            let open = |at: &usize| diff.conflict_resolution(path, *at).is_none();
            let at = (0..file.conflicts().len()).find(open)?;
            Some((path.clone(), at, file.conflicts()[at].lines().start))
        })
    }

    fn go_to_conflict(&mut self, cx: &mut Context<Self>) {
        if let Some((path, _, line)) = self.conflict(cx) {
            let position = DiffLinePosition::new(path, DiffSide::Modified, line + 1);
            self.diff.update(cx, |diff, cx| diff.scroll_to_line(position, cx));
        }
    }

    fn keep(&mut self, side: DiffConflictResolution, cx: &mut Context<Self>) {
        let Some((path, at, _)) = self.conflict(cx) else {
            return cx.emit(ReviewEvent::Say("There is no conflict to resolve".into()));
        };
        self.diff.update(cx, |diff, cx| diff.resolve_conflict(&path, at, Some(side), cx));
        self.resolve(&path, cx);
        self.go_to_conflict(cx);
    }

    /// Writes a file once none of its conflicts is left.
    fn resolve(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(text) = self.diff.read(cx).resolved_text(path) else { return };
        let file = self.task.folder().join(path);
        // The agent can have worked on it since it was read.
        let same = std::fs::read_to_string(&file).is_ok_and(|now| {
            let shown = self.diff.read(cx).files().iter().find(|file| file.path() == path);
            let now = DiffFile::parse_conflicts(path.to_owned(), &now);
            now.is_ok_and(|now| shown.is_some_and(|shown| same_lines(&now, shown)))
        });
        if !same {
            cx.emit(ReviewEvent::Say(format!("{path} has changed since").into()));
            return self.refresh(cx);
        }
        if let Err(error) = std::fs::write(&file, text) {
            return cx.emit(ReviewEvent::Say(format!("Could not write {path}: {error}").into()));
        }
        self.change(
            Request::Stage { task: self.task.id, paths: vec![path.to_owned()], staged: true },
            cx,
        );
    }

    /// Sends a request that changes files, and shows the result.
    fn change(&mut self, request: Request, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        self.link.ask(request, move |_, _, cx| {
            let _ = this.update(cx, |this, cx| this.refresh(cx));
        });
    }

    // Parts

    fn part(&self) -> Option<&Part> {
        self.parts.get(self.at)
    }

    fn path_of(&self, part: &Part, cx: &App) -> SharedString {
        let files = self.diff.read(cx);
        files.files().get(part.file).map(|file| file.path().clone()).unwrap_or_default()
    }

    fn range_of(&self, part: &Part, cx: &App) -> DiffLineRange {
        let (first, last) = (part.first, part.last);
        DiffLineRange::new(self.path_of(part, cx), side(first), first.number, last.number)
            .with_end_side(side(last))
    }

    fn go_to_part(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(part) = self.parts.get(at) else { return };
        let position =
            DiffLinePosition::new(self.path_of(part, cx), side(part.first), part.first.number);
        self.at = at;
        self.diff.update(cx, |diff, cx| {
            diff.set_selected_lines(None, cx);
            diff.scroll_to_line(position, cx);
        });
        cx.notify();
    }

    fn go_to_line(&mut self, position: &DiffLinePosition, cx: &mut Context<Self>) {
        let Some(changes) = &self.changes else { return };
        let line = Line { old: position.side() == DiffSide::Original, number: position.line() };
        let found = self.parts.iter().position(|part| {
            self.path_of(part, cx) == *position.path() && part.holds(&changes.patch, line)
        });
        if let Some(at) = found.filter(|at| *at != self.at) {
            self.at = at;
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let last = self.parts.len().saturating_sub(1);
        let at = if forward { (self.at + 1).min(last) } else { self.at.saturating_sub(1) };
        self.go_to_part(at, cx);
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let Some(part) = self.part().filter(|_| self.against == Against::Base) else { return };
        let hash = part.hash;
        if self.accepted.remove(&hash) {
            self.save_accepted();
            return cx.notify();
        }
        self.accepted.insert(hash);
        self.save_accepted();
        let open = |at: &usize| !self.accepted.contains(&self.parts[*at].hash);
        let next = (self.at..self.parts.len()).chain(0..self.at).find(open);
        match next {
            Some(at) => self.go_to_part(at, cx),
            None => cx.notify(),
        }
    }

    fn save_accepted(&mut self) {
        // Without those of parts that are gone.
        let accepted = self.parts.iter().map(|part| part.hash);
        let mut accepted: Vec<u64> = accepted.filter(|hash| self.accepted.contains(hash)).collect();
        accepted.sort_unstable();
        accepted.dedup();
        self.task.review.accepted = accepted;
        self.save_review();
    }

    fn save_review(&self) {
        let review = self.task.review.clone();
        self.link.send(Request::SetReview { task: self.task.id, review });
    }

    fn part_patch(&self) -> Option<String> {
        Some(self.part()?.patch(&self.changes.as_ref()?.patch))
    }

    fn reject(&mut self, cx: &mut Context<Self>) {
        let Some(patch) = self.part_patch() else { return };
        match self.against {
            Against::Base | Against::NotStaged => {}
            Against::Staged => return self.stage(cx),
            Against::Commit(_) => return,
        }
        let this = cx.weak_entity();
        let request = Request::Apply {
            task: self.task.id,
            patch: patch.clone(),
            staged: false,
            reverse: true,
        };
        self.link.ask(request, move |_, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.rejected.push(patch);
                this.refresh(cx);
            });
        });
    }

    fn undo_reject(&mut self, cx: &mut Context<Self>) {
        let Some(patch) = self.rejected.pop() else {
            return cx.emit(ReviewEvent::Say("Nothing was rejected here".into()));
        };
        let request = Request::Apply { task: self.task.id, patch, staged: false, reverse: false };
        self.change(request, cx);
    }

    /// Stages the part, or takes it back.
    fn stage(&mut self, cx: &mut Context<Self>) {
        let reverse = match self.against {
            Against::NotStaged => false,
            Against::Staged => true,
            _ => {
                let text = "Show the changes that are not staged to stage a part of them";
                return cx.emit(ReviewEvent::Say(text.into()));
            }
        };
        if let Some(patch) = self.part_patch() {
            let request = Request::Apply { task: self.task.id, patch, staged: true, reverse };
            self.change(request, cx);
        }
    }

    // Comments

    fn comment_on_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.diff.read(cx).selected_lines();
        let range = selected.or_else(|| self.part().map(|part| self.range_of(part, cx)));
        if let Some(range) = range {
            self.comment(&range, window, cx);
        }
    }

    fn comment(&mut self, range: &DiffLineRange, window: &mut Window, cx: &mut Context<Self>) {
        let position = DiffLinePosition::new(range.path().clone(), range.end_side(), range.end());
        let files = self.diff.read(cx).files();
        let file = files.iter().find(|file| file.path() == range.path());
        // An unchanged line is listed with its place in the new version only.
        let quote = file.and_then(|file| {
            let mut lines = file.source_lines();
            lines.find(|(line, _)| *line == position).map(|(_, text)| text.to_string())
        });
        let comment = Comment {
            path: position.path().to_string(),
            line: position.line() as u32,
            old: position.side() == DiffSide::Original,
            quote: quote.as_deref().map(quote_of).unwrap_or_default(),
            text: String::new(),
        };
        let text = cx.new(|cx| {
            let hint = "What should change here?";
            TextareaState::new(window, cx).auto_grow(2, 8).placeholder(hint)
        });
        let events = cx.subscribe_in(&text, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter { secondary: true, .. } = event {
                this.save_comment(window, cx);
            }
        });
        text.focus_handle(cx).focus(window, cx);
        self.writing = Some(NewComment { comment, text, _events: events });
        cx.notify();
    }

    /// Finds the lines again. An agent that adds a line above moves the rest,
    /// and a comment must not end up next to another line.
    fn place_comments(&mut self, cx: &App) {
        let comments = &self.task.review.comments;
        self.placed = vec![false; comments.len()];
        for file in self.diff.read(cx).files() {
            let mut here: Vec<_> =
                (0..comments.len()).filter(|at| comments[*at].path == *file.path()).collect();
            if here.is_empty() {
                continue;
            }
            for (line, text) in file.source_lines() {
                here.retain(|at| {
                    let found = line == position(&comments[*at]);
                    self.placed[*at] |= found && quote_of(text) == comments[*at].quote;
                    !found
                });
            }
        }
    }

    fn save_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(NewComment { mut comment, text, .. }) = self.writing.take() else { return };
        comment.text = text.read(cx).value().trim().to_owned();
        if !comment.text.is_empty() {
            self.task.review.comments.push(comment);
            self.place_comments(cx);
            self.save_review();
        }
        self.focus(window, cx);
        cx.notify();
    }

    #[cfg(test)]
    pub fn placed(&self) -> &[bool] {
        &self.placed
    }

    fn remove_comment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.task.review.comments.len() {
            self.task.review.comments.remove(index);
            self.place_comments(cx);
            self.save_review();
            cx.notify();
        }
    }

    // The whole task

    pub fn set_against(&mut self, against: Against, cx: &mut Context<Self>) {
        if self.against != against {
            self.against = against;
            self.changes = None;
            self.parts.clear();
            self.at = 0;
            self.diff.update(cx, |diff, cx| diff.set_files([], cx));
            cx.notify();
        }
        self.refresh(cx);
    }

    /// Whether a commit takes everything, because nothing is staged.
    fn commits_all(&self) -> bool {
        self.changes.as_ref().is_some_and(|changes| !changes.staged || changes.merging)
    }

    /// A merge can be finished without writing a message.
    fn merge_message(&self) -> Option<String> {
        let changes =
            self.changes.as_ref().filter(|now| now.merging && now.conflicts.is_empty())?;
        let from = self.task.worktree.as_ref().map(|tree| format!(" {}", tree.base));
        let into = changes.branch.as_ref().map(|branch| format!(" into {branch}"));
        Some(format!("Merge{}{}", from.unwrap_or_default(), into.unwrap_or_default()))
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut message = self.message.read(cx).value().trim().to_owned();
        if message.is_empty()
            && let Some(merge) = self.merge_message()
        {
            message = merge;
        }
        if message.is_empty() {
            self.message.focus_handle(cx).focus(window, cx);
            return;
        }
        let this = cx.weak_entity();
        let request = Request::Commit {
            task: self.task.id,
            message: message.clone(),
            all: self.commits_all(),
        };
        // The message stays if there is no commit.
        self.link.ask(request, move |_, window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.message.update(cx, |text, cx| {
                    if text.value().trim() == message {
                        text.set_value("", window, cx);
                    }
                });
                // Its place is gone when nothing is left to commit.
                if this.message.focus_handle(cx).is_focused(window) {
                    this.focus(window, cx);
                }
                this.refresh(cx);
            });
        });
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let Some(part) = self.part() else { return };
        // A line that is gone was just before the next one that is not.
        let changes = self.changes.as_ref().map_or("", |changes| &changes.patch);
        let line = part.first_new_line(changes);
        cx.emit(ReviewEvent::Open(self.path_of(part, cx).to_string(), line));
    }

    /// Does what a command asks for, if it is about the review.
    pub fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.task.id;
        match command {
            Command::NextChange => self.step(true, cx),
            Command::PreviousChange => self.step(false, cx),
            Command::Accept => self.accept(cx),
            Command::Reject => self.reject(cx),
            Command::UndoReject => self.undo_reject(cx),
            Command::StageChange => self.stage(cx),
            Command::Comment => self.comment_on_part(window, cx),
            Command::RemoveComment => {
                self.remove_comment(self.task.review.comments.len().wrapping_sub(1), cx);
            }
            Command::SendComments => cx.emit(ReviewEvent::Send),
            Command::Commit => self.commit(window, cx),
            Command::OpenChange => self.open(cx),
            Command::ShowAll => self.set_against(Against::Base, cx),
            Command::ShowNotStaged => self.set_against(Against::NotStaged, cx),
            Command::ShowStaged => self.set_against(Against::Staged, cx),
            Command::UpdateTask => self.change(Request::Update { task }, cx),
            Command::AbortMerge => self.change(Request::AbortMerge { task }, cx),
            Command::KeepOurs => self.keep(DiffConflictResolution::Current, cx),
            Command::KeepTheirs => self.keep(DiffConflictResolution::Incoming, cx),
            Command::KeepBoth => self.keep(DiffConflictResolution::Both, cx),
            Command::LandTask => self.change(Request::Land { task }, cx),
            _ => {}
        }
    }

    /// Ends what the user is writing, or `false` if there is nothing.
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let was = self.writing.take().is_some();
        if was || self.message.focus_handle(cx).is_focused(window) {
            self.focus(window, cx);
            cx.notify();
            return true;
        }
        false
    }

    // Drawing

    fn top(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choice = |id: &'static str, label: &'static str, against: Against, command| {
            Button::new(id)
                .label(label)
                .small()
                .ghost()
                .selected(self.against == against)
                .when(self.against == against, |button| button.bg(cx.theme().sidebar_accent))
                .on_click(move |_, window, cx| dispatch(command, window, cx))
        };
        let changes = self.changes.as_ref();
        let muted = cx.theme().muted_foreground;
        let branch = changes.and_then(|changes| changes.branch.clone());
        let place = changes.map(|changes| match (changes.ahead, changes.behind) {
            (0, 0) => String::new(),
            (ahead, 0) => format!("{ahead} ahead"),
            (0, behind) => format!("{behind} behind"),
            (ahead, behind) => format!("{ahead} ahead, {behind} behind"),
        });
        let base = self.task.worktree.as_ref().map(|tree| tree.base.clone()).unwrap_or_default();
        let behind = changes.is_some_and(|changes| changes.behind > 0 && !changes.merging);
        let ready = changes.is_some_and(|c| c.ahead > 0 && c.behind == 0 && !c.uncommitted);
        let commit = match &self.against {
            Against::Commit(id) => Some(format!("Commit {}", id.get(..8).unwrap_or(id))),
            _ => None,
        };
        let tabs = h_flex()
            .gap_1()
            .child(choice("all", "All changes", Against::Base, Command::ShowAll))
            .child(choice("open", "Not staged", Against::NotStaged, Command::ShowNotStaged))
            .child(choice("staged", "Staged", Against::Staged, Command::ShowStaged))
            .child(button("history", "History", Command::History).ghost())
            .child(div().flex_1().min_w_0().truncate().px_2().text_sm().children(commit))
            .child(button("close-review", "✕", Command::CloseSide).ghost());
        let state = h_flex()
            .gap_1()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .children(branch.map(|name| div().truncate().child(name)))
                    .children(place.map(|text| div().flex_none().child(text))),
            )
            .when(behind, |row| {
                row.child(button("update", format!("Update from {base}"), Command::UpdateTask))
            })
            .when(ready, |row| {
                row.child(button("land", format!("Merge into {base}"), Command::LandTask))
            });
        v_flex()
            .flex_none()
            .w_full()
            .p_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(tabs)
            .child(state)
    }

    fn merge_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let changes = self.changes.as_ref().filter(|changes| changes.merging)?;
        let text = match changes.conflicts.len() {
            0 => "All conflicts are resolved. Commit to finish the merge.".to_owned(),
            1 => "1 file has conflicts. Choose a side below, or ask the agent.".to_owned(),
            count => format!("{count} files have conflicts. Choose sides below, or ask the agent."),
        };
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .px_3()
                .py_1()
                .gap_3()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(div().flex_1().min_w_0().child(text))
                .child(button("abort", "Undo the merge", Command::AbortMerge)),
        )
    }

    fn view(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(changes) = &self.changes else {
            return self.message("Loading…", cx).into_any_element();
        };
        if self.diff.read(cx).files().is_empty() {
            let text = match self.against {
                Against::Staged => "Nothing is staged.",
                Against::Commit(_) => "This commit changes no text.",
                _ if !changes.conflicts.is_empty() => "Open the files with conflicts to edit them.",
                _ => "Nothing has changed.",
            };
            return self.message(text, cx).into_any_element();
        }
        let theme = cx.theme();
        let (accepted, current) = (theme.success.opacity(0.10), theme.selection.opacity(0.35));
        let mut marks: Vec<_> = self
            .parts
            .iter()
            .filter(|part| self.against == Against::Base && self.accepted.contains(&part.hash))
            .map(|part| DiffDecoration::new(self.range_of(part, cx)).with_background(accepted))
            .collect();
        marks.extend(
            self.part()
                .map(|part| DiffDecoration::new(self.range_of(part, cx)).with_background(current)),
        );
        let comments = self.task.review.comments.iter().enumerate();
        let mut notes: Vec<_> = comments
            .filter(|(index, _)| self.placed.get(*index).is_some_and(|placed| *placed))
            .map(|(index, comment)| DiffAnnotation::line(("comment", index), position(comment)))
            .collect();
        notes.extend(
            self.writing
                .as_ref()
                .map(|new| DiffAnnotation::line("new-comment", position(&new.comment))),
        );
        let this = cx.weak_entity();
        let (on_add, on_click, on_open) = (this.clone(), this.clone(), this.clone());
        let font = cx.global::<TerminalFont>();
        Diff::new(&self.diff)
            .size_full()
            .text_size(px(font.size))
            .font_family(font.family.clone())
            .decorations(marks)
            .annotations(notes)
            .render_annotation(move |note, window, cx| {
                let id = note.id().clone();
                this.update(cx, |this, cx| this.note(&id, window, cx))
                    .unwrap_or_else(|_| div().into_any_element())
            })
            .render_header_suffix(move |file, _, _| {
                let (this, path) = (on_open.clone(), file.path().clone());
                Button::new(SharedString::from(format!("open-{path}")))
                    .label("Edit")
                    .xsmall()
                    .ghost()
                    .on_click(move |_, _, cx| {
                        let _ = this.update(cx, |_, cx| {
                            cx.emit(ReviewEvent::Open(path.to_string(), 1));
                        });
                    })
            })
            .on_add_annotation(move |range, window, cx| {
                let _ = on_add.update(cx, |this, cx| this.comment(range, window, cx));
            })
            .on_line_click(move |position, _, _, cx| {
                let _ = on_click.update(cx, |this, cx| this.go_to_line(position, cx));
            })
            .into_any_element()
    }

    /// Has the focus in place of the changes, so that the keys keep working.
    fn message(&self, text: &'static str, cx: &App) -> Div {
        div()
            .key_context("Diff")
            .track_focus(&self.diff.focus_handle(cx))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground)
            .child(text)
    }

    /// A comment, or the place to write one.
    fn note(&self, id: &ElementId, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let frame = v_flex()
            .m_2()
            .p_2()
            .gap_2()
            .max_w(px(640.))
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .bg(theme.popover)
            .text_sm()
            .font_family(theme.font_family.clone());
        if let ElementId::NamedInteger(_, index) = id {
            let index = *index as usize;
            let Some(comment) = self.task.review.comments.get(index) else {
                return div().into_any_element();
            };
            let text = comment.text.clone();
            return frame.child(self.comment_row(index, text, cx)).into_any_element();
        }
        let Some(new) = &self.writing else { return div().into_any_element() };
        let save = Button::new("save-comment").label("Add comment").small().primary();
        let cancel = Button::new("cancel-comment").label("Cancel").small().ghost();
        frame
            .child(Textarea::new(&new.text))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        save.on_click(
                            cx.listener(|this, _, window, cx| this.save_comment(window, cx)),
                        ),
                    )
                    .child(cancel.on_click(cx.listener(|this, _, window, cx| {
                        this.cancel(window, cx);
                    }))),
            )
            .into_any_element()
    }

    /// What can be done with the current part.
    fn part_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let part = self.part()?;
        let whole = self.against == Against::Base;
        let accepted = self.accepted.contains(&part.hash);
        let done = self.parts.iter().filter(|part| self.accepted.contains(&part.hash)).count();
        let mut text = format!("Change {} of {}", self.at + 1, self.parts.len());
        if whole && done > 0 {
            text += &format!(", {done} accepted");
        }
        if self.changes.as_ref().is_some_and(|changes| changes.cut) {
            text += ". The rest is too long to show";
        }
        let old = matches!(self.against, Against::Commit(_));
        let staged = self.against == Against::Staged;
        let accept = if accepted { "Accepted ✓" } else { "Accept" };
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .flex_wrap()
                .px_3()
                .py_1()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                )
                .when(whole, |row| row.child(button("accept", accept, Command::Accept)))
                .when(self.against == Against::NotStaged, |row| {
                    row.child(button("stage", "Stage", Command::StageChange))
                })
                .when(staged, |row| row.child(button("stage", "Unstage", Command::StageChange)))
                .when(!old && !staged, |row| row.child(button("reject", "Reject", Command::Reject)))
                .when(!self.rejected.is_empty(), |row| {
                    row.child(button("undo", "Undo reject", Command::UndoReject))
                })
                .when(!old, |row| row.child(button("comment", "Comment", Command::Comment))),
        )
    }

    fn comment_row(&self, index: usize, text: String, cx: &mut Context<Self>) -> Div {
        let remove = Button::new(("remove", index)).label("Remove").xsmall().ghost();
        h_flex().items_start().gap_2().child(div().flex_1().min_w_0().child(text)).child(
            remove.on_click(cx.listener(move |this, _, _, cx| this.remove_comment(index, cx))),
        )
    }

    /// Comments whose line has changed or is not shown. They are still sent.
    fn loose_comments(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.changes.as_ref()?;
        let comments = self.task.review.comments.iter().enumerate();
        let loose = comments.filter(|(index, _)| self.placed.get(*index) != Some(&true));
        let rows: Vec<_> = loose
            .map(|(index, comment)| {
                let text = format!("{}:{}  {}", comment.path, comment.line, comment.text);
                self.comment_row(index, text, cx)
            })
            .collect();
        (!rows.is_empty()).then(|| {
            v_flex()
                .id("loose-comments")
                .flex_none()
                .max_h(px(160.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .gap_1()
                .text_sm()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Comments on lines that have changed or are not shown"),
                )
                .children(rows)
        })
    }

    fn bottom(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let changes = self.changes.as_ref()?;
        let comments = self.task.review.comments.len();
        let commits = (changes.uncommitted || changes.merging) && changes.conflicts.is_empty();
        if comments == 0 && !commits {
            return None;
        }
        let merge = self.merge_message().is_some();
        let label = if merge {
            "Finish the merge"
        } else if self.commits_all() {
            "Commit all"
        } else {
            "Commit staged"
        };
        let empty = self.message.read(cx).value().trim().is_empty() && !merge;
        let send = match comments {
            1 => "Send 1 comment".to_owned(),
            _ => format!("Send {comments} comments"),
        };
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .items_end()
                .px_3()
                .py_2()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .when(commits, |row| {
                    row.child(div().flex_1().min_w_0().child(Textarea::new(&self.message)))
                        .child(button("commit", label, Command::Commit).disabled(empty))
                })
                .when(!commits, |row| row.child(div().flex_1()))
                .when(comments > 0, |row| {
                    row.child(button("send", send, Command::SendComments).primary())
                }),
        )
    }
}

impl Render for Review {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.draw_again) {
            let this = cx.weak_entity();
            window.on_next_frame(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            });
        }
        v_flex()
            // A comment is written inside the changes, where a letter must not
            // accept or reject one.
            .key_context(if self.writing.is_some() { "Writing" } else { "Reading" })
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if !this.cancel(window, cx) {
                    cx.propagate();
                }
            }))
            .size_full()
            .bg(cx.theme().background)
            .child(self.top(cx))
            .children(self.merge_bar(cx))
            .child(div().flex_1().min_h_0().child(self.view(cx)))
            .children(self.part_bar(cx))
            .children(self.loose_comments(cx))
            .children(self.bottom(cx))
    }
}

fn side(line: Line) -> DiffSide {
    if line.old { DiffSide::Original } else { DiffSide::Modified }
}

fn same_lines(one: &DiffFile, other: &DiffFile) -> bool {
    one.source_lines().eq(other.source_lines())
}

fn position(comment: &Comment) -> DiffLinePosition {
    let side = if comment.old { DiffSide::Original } else { DiffSide::Modified };
    DiffLinePosition::new(comment.path.clone(), side, comment.line as usize)
}

/// Enough of a line to know it again.
fn quote_of(line: &str) -> String {
    line.chars().take(200).collect()
}

fn dispatch(command: Command, window: &mut Window, cx: &mut App) {
    window.dispatch_action(Box::new(Run(command)), cx);
}

/// A button for a command. Its keys are in the tooltip.
fn button(id: &'static str, label: impl Into<SharedString>, command: Command) -> Button {
    let button = Button::new(id).label(label).small().outline();
    let button = button.on_click(move |_, window, cx| dispatch(command, window, cx));
    match key_text(command) {
        Some(keys) => button.tooltip(keys),
        None => button,
    }
}

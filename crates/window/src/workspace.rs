//! The whole window: what is shown, and what each command does.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Position,
        resizable::{h_resizable, resizable_panel},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{
    Against, Agent, CHAIN_LIMIT, Event, Extension, Kind, Leftover, Message, Overview, Project,
    Request, Response, ServerMessage, SessionId, SessionInfo, SessionSpec, State, TaskId, TaskInfo,
    TerminalSize, TopicId,
};

use crate::{
    commands::{COMMANDS, Command, Run, key_text},
    debug::{Debugger, Given},
    editor::{EditorEvent, FileEditor, Use},
    inbox,
    link::{FromDaemon, Link, Messages},
    model::{OverviewExt as _, clean, is_agent, session_title, split_command, state_text},
    page::{Page, PageEvent, Subject, Unsent},
    pane::{Pane, PaneEvent},
    picker::{Choice, Picker},
    review::{Review, ReviewEvent},
    sidebar::{self, Sidebar},
    theme::state_dot,
};

/// Until the session is shown, which gives it its real size.
const FIRST_SIZE: TerminalSize = TerminalSize { cols: 100, rows: 30 };
const DEBUGGER_HEIGHT: f32 = 260.;
const MOST_SPLITS: usize = 4;
const LISTED: usize = 100;

/// What is shown next to a task's sessions.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Side {
    #[default]
    Closed,
    Review,
    /// A file, and where to begin, as a language server counts it.
    File(String, Position),
    /// Something from GitHub or GitLab, and the project it is part of.
    Page(PathBuf, Subject),
    /// A file that is not the task's, such as a library, and the place. It
    /// can only be read.
    Outside(PathBuf, Position),
    /// A page of a wiki, to edit it.
    WikiFile(PathBuf),
}

/// Which of a task's sessions are shown, next to each other.
#[derive(Clone, Debug, Default, PartialEq)]
struct Layout {
    shown: Vec<SessionId>,
    /// The one that the user is in.
    current: usize,
    side: Side,
}

impl Layout {
    fn current(&self) -> Option<SessionId> {
        self.shown.get(self.current).copied()
    }

    /// Shows a session in place of the current one, or goes to it.
    fn go_to(&mut self, id: SessionId) {
        if let Some(at) = self.shown.iter().position(|shown| *shown == id) {
            self.current = at;
        } else if let Some(current) = self.shown.get_mut(self.current) {
            *current = id;
        } else {
            self.shown = vec![id];
            self.current = 0;
        }
    }

    fn split(&mut self, id: SessionId) {
        if self.shown.contains(&id) || self.shown.len() >= MOST_SPLITS {
            return self.go_to(id);
        }
        self.current = (self.current + 1).min(self.shown.len());
        self.shown.insert(self.current, id);
    }

    fn keep(&mut self, exists: impl Fn(SessionId) -> bool) {
        let current = self.current();
        self.shown.retain(|id| exists(*id));
        let at = self.shown.iter().position(|id| Some(*id) == current);
        self.current = at.unwrap_or(self.current.min(self.shown.len().saturating_sub(1)));
    }
}

/// How to start something. By default in a new task, in the project's folder.
#[derive(Default)]
pub struct Start {
    pub task: Option<TaskId>,
    /// In a folder of its own.
    pub worktree: bool,
    pub topic: Option<TopicId>,
    /// Next to what is shown.
    pub split: bool,
}

pub struct Workspace {
    pub link: Rc<Link>,
    pub overview: Rc<Overview>,
    pub picker: Option<Picker>,
    /// The chosen entry of the inbox.
    pub marked: Option<inbox::Entry>,
    pub inbox_focus: FocusHandle,
    /// Has the focus when nothing else does, so that keys keep working.
    focus: FocusHandle,
    sidebar: Entity<Sidebar>,
    agents: Vec<Agent>,
    pub inbox: bool,
    pub task: Option<TaskId>,
    layouts: HashMap<TaskId, Layout>,
    /// The side while there is no task.
    loose_side: Side,
    pub panes: Vec<Entity<Pane>>,
    pane_events: Vec<Subscription>,
    pub review: Option<Entity<Review>>,
    pub page: Option<Entity<Page>>,
    unsent: Vec<Unsent>,
    /// With the folder that the file is in.
    pub editor: Option<(PathBuf, Entity<FileEditor>)>,
    /// Where the user came from in the code.
    pub trail: Vec<Side>,
    /// The program that is being debugged in the current task.
    pub debugger: Option<(Entity<Debugger>, Subscription)>,
    pub given: Given,
    side_events: Option<Subscription>,
    /// The user was in the review or the file, not in a session.
    pub in_side: bool,
    /// Go there once the daemon lists it. The flag asks for a split.
    awaited: Option<(SessionId, bool)>,
    /// What the daemon knows that the user is looking at.
    looking: Option<SessionId>,
    /// The last thing that went wrong.
    problem: Option<SharedString>,
    lost: bool,
    _activation: Subscription,
    _lost_focus: Subscription,
}

impl Workspace {
    pub fn new(
        link: Rc<Link>,
        messages: Messages,
        project: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let overview = Rc::<Overview>::default();
        let shown = sidebar::Shown { overview: overview.clone(), task: None, inbox: false };
        let sidebar = Sidebar::new(cx.weak_entity(), shown);
        let mut this = Self {
            link: link.clone(),
            overview,
            picker: None,
            marked: None,
            inbox_focus: cx.focus_handle(),
            focus: cx.focus_handle(),
            sidebar: cx.new(|_| sidebar),
            agents: vec![],
            inbox: false,
            task: None,
            layouts: HashMap::new(),
            loose_side: Side::Closed,
            panes: vec![],
            pane_events: vec![],
            review: None,
            page: None,
            unsent: vec![],
            editor: None,
            trail: vec![],
            debugger: None,
            given: Given::new(),
            side_events: None,
            in_side: false,
            awaited: None,
            looking: None,
            problem: None,
            lost: false,
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                this.tell_looking(window, cx);
                if window.is_window_active() {
                    this.look_again(window, cx);
                    if let Some(page) = &this.page {
                        page.update(cx, |page, cx| page.look_again(cx));
                    }
                }
                cx.notify();
            }),
            // What had it is not shown any more. Without it, no key works.
            _lost_focus: cx.on_focus_lost(window, |this, window, cx| {
                this.focus_content(window, cx);
            }),
        };
        this.focus.focus(window, cx);
        this.use_link(link, messages, window, cx);
        if let Some(path) = project {
            this.link.send(Request::OpenProject { path });
        }
        this
    }

    fn use_link(
        &mut self,
        link: Rc<Link>,
        messages: Messages,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.link = link;
        self.lost = false;
        self.looking = None;
        self.panes.clear();
        self.pane_events.clear();
        self.review = None;
        self.drop_page(cx);
        self.problem = None;
        self.link.send(Request::Watch);
        self.ask_agents(cx);
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(message) = messages.recv().await {
                let received = this.update_in(cx, |this, window, cx| {
                    this.receive(message, window, cx);
                    // Several often arrive together. One drawing is enough.
                    while let Ok(message) = messages.try_recv() {
                        this.receive(message, window, cx);
                    }
                });
                if received.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn ask_agents(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        self.link.ask(Request::Agents, move |answer, window, cx| {
            let Response::Agents(agents) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                if this.agents != agents {
                    this.agents = agents;
                    this.update_picker(window, cx);
                }
            });
        });
    }

    fn receive(&mut self, message: FromDaemon, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            FromDaemon::Message(ServerMessage::Event(Event::Overview(overview))) => {
                self.set_overview(overview, window, cx);
            }
            FromDaemon::Message(ServerMessage::Event(Event::Content { session, content })) => {
                let pane = self.panes.iter().find(|pane| pane.read(cx).id() == session);
                if let Some(pane) = pane.cloned() {
                    pane.update(cx, |pane, cx| pane.show(content, cx));
                }
            }
            FromDaemon::Message(ServerMessage::Event(Event::Problems { task, path, problems })) => {
                if let Some((_, editor)) = &self.editor
                    && editor.read(cx).is(task, &path)
                {
                    editor.update(cx, |editor, cx| editor.show_problems(problems, cx));
                }
            }
            FromDaemon::Message(ServerMessage::Reply { id, result }) => {
                let Some(result) = self.link.pass_on(id, result) else { return };
                let then = self.link.answered(id);
                match result {
                    // Now, because a newer one can come right after it.
                    Ok(Response::Overview(overview)) => self.set_overview(overview, window, cx),
                    // It may use the workspace, which is in use here.
                    Ok(answer) => {
                        if let Some(then) = then {
                            window.defer(cx, move |window, cx| then(answer, window, cx));
                        }
                    }
                    Err(problem) => self.report(problem, cx),
                }
            }
            FromDaemon::Lost(reason) => {
                self.lost = true;
                self.link.end();
                self.report(reason, cx);
            }
        }
    }

    pub fn report(&mut self, problem: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.problem = Some(problem.into());
        cx.notify();
    }

    fn set_overview(&mut self, overview: Overview, window: &mut Window, cx: &mut Context<Self>) {
        // What was next to the current task, in case that is gone now.
        let old = self.overview.ordered_tasks();
        let at = old.iter().position(|task| Some(task.id) == self.task).unwrap_or(0);
        let progress = |overview: &Overview, task: TaskId| -> Vec<_> {
            overview.sessions_of(task).map(|session| (session.state, session.turns)).collect()
        };
        let merge = |overview: &Overview, task: TaskId| overview.task(task)?.merge.clone();
        let merges =
            self.task.is_some_and(|task| merge(&self.overview, task) != merge(&overview, task));
        let worked = self
            .task
            .is_some_and(|task| progress(&self.overview, task) != progress(&overview, task));
        self.overview = Rc::new(overview);
        if self.task.is_none_or(|task| self.overview.task(task).is_none()) {
            let tasks = self.overview.ordered_tasks();
            self.task = tasks.get(at).or(tasks.last()).map(|task| task.id);
        }
        if let Some((id, split)) = self.awaited
            && let Some(task) = self.overview.session(id).map(|session| session.task)
        {
            self.awaited = None;
            self.inbox = false;
            self.task = Some(task);
            let layout = self.layouts.entry(task).or_default();
            if split { layout.split(id) } else { layout.go_to(id) }
        }
        self.sync(window, cx);
        if worked {
            self.look_again(window, cx);
        }
        // Its own answer changes the task too, and is new already.
        if merges && let Some(page) = &self.page {
            page.update(cx, |page, cx| page.look_again(cx));
        }
    }

    /// The files can be different now.
    pub fn look_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(review) = &self.review {
            review.update(cx, |review, cx| review.refresh(cx));
        }
        if let Some((_, editor)) = &self.editor {
            editor.update(cx, |editor, cx| editor.look_again(window, cx));
        }
    }

    /// Makes the panes, the sidebar and the daemon agree with what should be
    /// shown. Everything that changes that ends with this.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let overview = self.overview.clone();
        self.layouts.retain(|task, layout| {
            layout.keep(|id| overview.session(id).is_some_and(|session| session.task == *task));
            overview.task(*task).is_some()
        });
        let mut shown: &[SessionId] = &[];
        if let Some(task) = self.task.filter(|_| !self.inbox) {
            let layout = self.layouts.entry(task).or_default();
            if layout.shown.is_empty() {
                let mut sessions = overview.sessions_of(task);
                let needing = overview.sessions_of(task).find(|s| s.state == State::NeedsYou);
                if let Some(session) = needing.or_else(|| sessions.next()) {
                    layout.go_to(session.id);
                }
            }
            shown = &layout.shown;
        }

        let had: Vec<SessionId> = self.panes.iter().map(|pane| pane.read(cx).id()).collect();
        if had != shown {
            let mut old = std::mem::take(&mut self.panes);
            for id in shown {
                let kept = old.iter().position(|pane| pane.read(cx).id() == *id);
                let pane = kept.map(|at| old.swap_remove(at)).or_else(|| {
                    let info = overview.session(*id)?.clone();
                    let project = overview.task(info.task)?.project.clone();
                    let link = self.link.clone();
                    Some(cx.new(|cx| Pane::new(info, project, link, window, cx)))
                });
                self.panes.extend(pane);
            }
            for pane in old {
                pane.update(cx, |pane, cx| pane.hide(cx));
            }
            let events = self.panes.iter().map(|pane| {
                cx.subscribe_in(pane, window, |this, pane, event: &PaneEvent, window, cx| {
                    let PaneEvent::Focused = event;
                    let id = pane.read(cx).id();
                    this.entered(id, window, cx);
                })
            });
            self.pane_events = events.collect();
            if self.picker.is_none() {
                self.focus_content(window, cx);
            }
        }
        for pane in &self.panes {
            let id = pane.read(cx).id();
            if let Some(info) = overview.session(id) {
                pane.update(cx, |pane, cx| pane.set_info(info, cx));
            }
        }
        self.sync_side(window, cx);
        self.sync_debugger(window, cx);
        let shown = sidebar::Shown { overview, task: self.task, inbox: self.inbox };
        self.sidebar.update(cx, |sidebar, cx| sidebar.show(shown, cx));
        self.tell_looking(window, cx);
        cx.notify();
    }

    fn sync_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = |this: &Self| {
            let review = this.review.as_ref().map(Entity::entity_id);
            let editor = this.editor.as_ref().map(|(_, editor)| editor.entity_id());
            review.or(editor).or(this.page.as_ref().map(Entity::entity_id))
        };
        let before = shown(self);
        self.open_shown_side(window, cx);
        if before.is_some() && before != shown(self) {
            // The memory of a large change would stay ours. What was drawn last
            // still holds on to it for a moment.
            let timer = cx.background_executor().timer(std::time::Duration::from_secs(1));
            let release = async move {
                timer.await;
                mustercode_protocol::release_memory();
            };
            cx.background_executor().spawn(release).detach();
        }
    }

    fn open_shown_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.task.filter(|_| !self.inbox).and_then(|id| self.overview.task(id)).cloned();
        let side = match (&task, self.inbox) {
            (_, true) => Side::Closed,
            (Some(task), _) => {
                self.layouts.get(&task.id).map_or(Side::Closed, |layout| layout.side.clone())
            }
            (None, _) => self.loose_side.clone(),
        };
        if side != Side::Review {
            self.review = None;
        }
        if !matches!(side, Side::Page(..)) {
            self.drop_page(cx);
        }
        if !matches!(side, Side::File(..) | Side::Outside(..) | Side::WikiFile(_)) {
            self.editor = None;
        }
        match (side, task) {
            (Side::Review, Some(task)) => {
                match self.review.as_ref().filter(|review| review.read(cx).task() == task.id) {
                    Some(review) => review.update(cx, |review, cx| review.set_task(&task, cx)),
                    None => {
                        let review = cx.new(|cx| Review::new(task, self.link.clone(), window, cx));
                        self.side_events = Some(cx.subscribe_in(&review, window, Self::on_review));
                        self.review = Some(review);
                    }
                }
            }
            (Side::File(name, at), Some(task)) => {
                let folder = task.folder().to_owned();
                self.open_file(folder, name, at, Use::Task(task.id), window, cx);
            }
            (Side::Outside(file, at), _) => {
                let name = file.display().to_string();
                self.open_file(PathBuf::new(), name, at, Use::Reading, window, cx);
            }
            (Side::WikiFile(file), _) => {
                let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let folder = file.parent().unwrap_or(&file).to_owned();
                self.open_file(folder, name, Position::default(), Use::Writing, window, cx);
            }
            (Side::Page(project, subject), _) => {
                let same = |page: &&Entity<Page>| {
                    let page = page.read(cx);
                    page.project == project && page.subject == subject
                };
                if self.page.as_ref().filter(same).is_none() {
                    self.drop_page(cx);
                    let at = self.unsent.iter().position(|text| text.is_for(&project, &subject));
                    let unsent = at.map(|at| self.unsent.remove(at));
                    let link = self.link.clone();
                    let page = cx.new(|cx| {
                        let mut page = Page::new(project, subject, link, window, cx);
                        if let Some(unsent) = unsent {
                            page.write_on(unsent, window, cx);
                        }
                        page
                    });
                    self.side_events = Some(cx.subscribe_in(&page, window, Self::on_page));
                    self.page = Some(page);
                }
            }
            _ => self.in_side = false,
        }
    }

    /// Keeps what the user wrote there, for when they come back.
    fn drop_page(&mut self, cx: &App) {
        self.unsent.extend(self.page.take().and_then(|page| page.read(cx).unsent(cx)));
    }

    fn open_file(
        &mut self,
        folder: PathBuf,
        name: String,
        at: Position,
        what_for: Use,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.editor.as_ref();
        if open.is_some_and(|(old, open)| *old == folder && open.read(cx).name == name) {
            return;
        }
        let link = self.link.clone();
        match FileEditor::open(&folder, name.clone(), at, what_for, link, window, cx) {
            Ok(editor) => {
                self.side_events = Some(cx.subscribe_in(
                    &editor,
                    window,
                    |this, _, event, window, cx| match event {
                        EditorEvent::Saved => cx.notify(),
                        EditorEvent::Go(path, at) => this.go_to_place(path, *at, window, cx),
                        EditorEvent::Change(edit, text) => {
                            this.change_files(edit.clone(), text, window, cx);
                        }
                    },
                ));
                self.editor = Some((folder, editor));
            }
            Err(problem) => {
                self.report(format!("Could not open {name}: {problem}"), cx);
                self.editor = None;
                self.set_side(Side::Closed);
            }
        }
    }

    /// What is next to the task, or in its place.
    pub fn side(&self) -> Side {
        match self.task {
            Some(task) => {
                self.layouts.get(&task).map_or(Side::Closed, |layout| layout.side.clone())
            }
            None => self.loose_side.clone(),
        }
    }

    fn set_side(&mut self, side: Side) {
        match self.task {
            Some(task) => self.layouts.entry(task).or_default().side = side,
            None => self.loose_side = side,
        }
    }

    fn on_page(
        &mut self,
        page: &Entity<Page>,
        event: &PageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PageEvent::Open(subject) => {
                let project = page.read(cx).project.clone();
                self.open_side(Side::Page(project, subject.clone()), window, cx);
            }
            PageEvent::Say(text) => self.report(text.clone(), cx),
        }
    }

    fn on_review(
        &mut self,
        _: &Entity<Review>,
        event: &ReviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ReviewEvent::Open(name, line) => {
                let at = Position::new(line.saturating_sub(1) as u32, 0);
                self.open_side(Side::File(name.clone(), at), window, cx)
            }
            ReviewEvent::Say(text) => self.report(text.clone(), cx),
            ReviewEvent::Send => self.send_comments(window, cx),
        }
    }

    pub fn open_side(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        self.inbox = false;
        self.set_side(side);
        self.in_side = true;
        self.sync(window, cx);
        self.focus_content(window, cx);
    }

    fn side_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.review.as_ref().is_some_and(|review| review.read(cx).has_focus(window, cx))
            || self.editor.as_ref().is_some_and(|(_, open)| open.read(cx).has_focus(window, cx))
            || self.page.as_ref().is_some_and(|page| page.read(cx).has_focus(window, cx))
    }

    /// Call this before something else gets the focus for a moment.
    pub fn remember_side(&mut self, window: &Window, cx: &App) {
        if self.picker.is_none() {
            self.in_side = self.side_has_focus(window, cx);
        }
    }

    /// The daemon does not notify about what the user has in front of them.
    fn tell_looking(&mut self, window: &Window, _: &mut Context<Self>) {
        let current = self.current().filter(|_| window.is_window_active());
        if self.looking != current {
            self.looking = current;
            self.link.send(Request::Look { session: current });
        }
    }

    /// The user went into one of the panes.
    fn entered(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(layout) = self.task.and_then(|task| self.layouts.get_mut(&task))
            && layout.current() != Some(id)
            && layout.shown.contains(&id)
        {
            layout.go_to(id);
            self.sync(window, cx);
        }
    }

    pub fn focus_content(&self, window: &mut Window, cx: &mut Context<Self>) {
        let in_side = self.in_side || self.panes.is_empty();
        if let Some(review) = self.review.as_ref().filter(|_| in_side) {
            review.update(cx, |review, cx| review.focus(window, cx));
        } else if let Some((_, editor)) = self.editor.as_ref().filter(|_| in_side) {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        } else if let Some(page) = self.page.as_ref().filter(|_| in_side) {
            page.update(cx, |page, cx| page.focus(window, cx));
        } else if let Some(pane) = self.current_pane(cx) {
            pane.update(cx, |pane, cx| pane.focus(window, cx));
        } else if self.inbox {
            self.inbox_focus.focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    pub fn current(&self) -> Option<SessionId> {
        let task = self.task.filter(|_| !self.inbox)?;
        self.layouts.get(&task)?.current()
    }

    fn current_info(&self) -> Option<&SessionInfo> {
        self.overview.session(self.current()?)
    }

    pub fn current_pane(&self, cx: &App) -> Option<Entity<Pane>> {
        let id = self.current()?;
        self.panes.iter().find(|pane| pane.read(cx).id() == id).cloned()
    }

    // Going somewhere

    pub fn go_to(&mut self, task: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        self.task = Some(task);
        self.inbox = false;
        self.in_side = false;
        self.sync(window, cx);
        self.focus_content(window, cx);
    }

    pub fn open_session(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.overview.session(id).map(|session| session.task) else {
            self.awaited = Some((id, false));
            return;
        };
        self.layouts.entry(task).or_default().go_to(id);
        self.go_to(task, window, cx);
    }

    fn show_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inbox = !self.inbox;
        self.marked = None;
        self.sync(window, cx);
        self.focus_content(window, cx);
    }

    fn next_needs_you(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inbox = self.overview.inbox();
        let waiting: Vec<_> =
            inbox.iter().filter(|s| s.state == State::NeedsYou).map(|s| s.id).collect();
        let at = waiting.iter().position(|id| Some(*id) == self.current());
        let next = at.map_or(0, |at| (at + 1) % waiting.len());
        match waiting.get(next) {
            Some(id) => self.open_session(*id, window, cx),
            // It is not about one agent, so it is only in the inbox.
            None if !self.overview.held.is_empty() => {
                if !self.inbox {
                    self.show_inbox(window, cx);
                }
            }
            None => self.report("No agent needs you", cx),
        }
    }

    fn step_task(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let tasks = self.overview.ordered_tasks();
        let at = tasks.iter().position(|task| Some(task.id) == self.task);
        let next = step_from(at, step, tasks.len()).map(|at| tasks[at].id);
        if let Some(task) = next {
            self.go_to(task, window, cx);
        }
    }

    fn step_session(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.task else { return };
        let sessions: Vec<_> = self.overview.sessions_of(task).map(|s| s.id).collect();
        let at = sessions.iter().position(|id| Some(*id) == self.current());
        if let Some(at) = step_from(at, step, sessions.len()) {
            self.open_session(sessions[at], window, cx);
        }
    }

    fn next_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(layout) = self.task.and_then(|task| self.layouts.get_mut(&task)) {
            layout.current = (layout.current + 1) % layout.shown.len().max(1);
            self.sync(window, cx);
            self.focus_content(window, cx);
        }
    }

    // Starting something

    pub fn start(&mut self, agent: &Agent, cwd: PathBuf, start: Start, cx: &mut Context<Self>) {
        let Start { task, worktree, topic, split } = start;
        let spec =
            SessionSpec { kind: agent.kind, command: agent.command.clone(), cwd, name: None, task };
        let this = cx.weak_entity();
        self.link.ask(
            Request::Start { spec, size: FIRST_SIZE, worktree, topic },
            move |answer, window, cx| {
                let Response::Started { session } = answer else { return };
                let _ = this.update(cx, |this, cx| {
                    this.awaited = Some((session, split));
                    // It may be in the list already.
                    let overview = Overview::clone(&this.overview);
                    this.set_overview(overview, window, cx);
                });
            },
        );
    }

    /// The project of the current task, or the first one.
    pub fn project(&self) -> Option<PathBuf> {
        let task = self.task.and_then(|task| self.overview.task(task));
        let first = || self.overview.projects.first().map(|project| project.path.clone());
        task.map(|task| task.project.clone()).or_else(first)
    }

    /// The project that the user means without a doubt: that of what is shown,
    /// or the only one.
    pub fn sure_project(&self) -> Option<PathBuf> {
        match (&self.loose_side, self.overview.projects.as_slice()) {
            _ if self.task.is_some() => self.project(),
            (Side::Page(project, _), _) => Some(project.clone()),
            (_, [only]) => Some(only.path.clone()),
            _ => None,
        }
    }

    /// Choices of what to start. An empty command is the user's shell.
    pub fn agent_choices(
        &self,
        query: &str,
        start: impl Fn(&Agent, &mut Workspace, &mut Window, &mut Context<Workspace>) + Clone + 'static,
    ) -> Vec<Choice> {
        let shell = Agent { name: "Terminal".into(), kind: Kind::Terminal, command: vec![] };
        let mut agents = self.agents.clone();
        agents.push(shell);
        let typed = query.to_lowercase();
        agents.retain(|agent| agent.name.to_lowercase().contains(&typed));
        let command = split_command(query);
        if !command.is_empty() {
            let name = format!("Run “{}”", query.trim());
            agents.push(Agent { name, kind: Kind::Terminal, command });
        }
        let choice = |agent: Agent| {
            let start = start.clone();
            Choice::new(agent.name.clone(), move |this, window, cx| start(&agent, this, window, cx))
        };
        agents.into_iter().map(choice).collect()
    }

    /// Asks what to start a new task with.
    pub fn pick_agent(
        &mut self,
        project: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_agent_for(project, true, window, cx);
    }

    /// `own` gives an agent a worktree. Terminals and commands never get one,
    /// because the user expects them to be where the project is.
    fn pick_agent_for(
        &mut self,
        project: Option<PathBuf>,
        own: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = project.or_else(|| self.project()) else {
            return self.pick_folder(window, cx);
        };
        self.ask_agents(cx);
        let name = Project::at(project.clone()).name();
        let in_git = project.join(".git").exists();
        let title = match own && in_git {
            true => format!("New task in {name}. An agent gets a branch and folder of its own"),
            false => format!("New task in {name}, in the project's own folder"),
        };
        let picker = Picker::new(title, "Choose an agent, or type a command to run", window, cx);
        let picker = picker.find(move |query, this, _, _| {
            let path = project.clone();
            let mut choices = this.agent_choices(query, move |agent, this, _, cx| {
                let known = this.agents.iter().any(|known| {
                    known.command.first() == agent.command.first() && known.kind == agent.kind
                });
                let start = Start { worktree: own && known, ..Start::default() };
                this.start(agent, path.clone(), start, cx);
            });
            if query.is_empty() && in_git {
                let path = project.clone();
                let label = match own {
                    true => "Work in the project's own folder instead…",
                    false => "Work in a folder of its own instead…",
                };
                choices.push(Choice::new(label, move |this, window, cx| {
                    this.pick_agent_for(Some(path.clone()), !own, window, cx);
                }));
            }
            if query.is_empty() && this.overview.projects.len() > 1 {
                choices.push(Choice::new("In another project…", |this, window, cx| {
                    this.pick_project("New task in", window, cx, |this, path, window, cx| {
                        this.pick_agent(Some(path), window, cx);
                    });
                }));
            }
            choices
        });
        self.open_picker(picker, window, cx);
    }

    fn pick_addition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(task), Some(project)) = (self.task, self.project()) else {
            return self.pick_agent(None, window, cx);
        };
        self.ask_agents(cx);
        let hint = "Choose an agent, or type a command to run";
        let picker = Picker::new("Add to this task", hint, window, cx);
        let picker = picker.find(move |query, this, _, _| {
            let path = project.clone();
            this.agent_choices(query, move |agent, this, _, cx| {
                let start = Start { task: Some(task), ..Start::default() };
                this.start(agent, path.clone(), start, cx);
            })
        });
        self.open_picker(picker, window, cx);
    }

    fn new_terminal(&mut self, split: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project() else { return self.pick_folder(window, cx) };
        let shell = Agent { name: String::new(), kind: Kind::Terminal, command: vec![] };
        let start = Start { task: self.task, split, ..Start::default() };
        self.start(&shell, project, start, cx);
    }

    fn pick_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.task.filter(|_| !self.inbox) else { return };
        let shown = self.layouts.get(&task).map_or(vec![], |layout| layout.shown.clone());
        let others = self.overview.sessions_of(task).filter(|s| !shown.contains(&s.id));
        let mut choices: Vec<_> = others
            .map(|session| {
                let id = session.id;
                Choice::new(session_title(session), move |this, window, cx| {
                    this.layouts.entry(task).or_default().split(id);
                    this.go_to(task, window, cx);
                })
                .detail(Some(state_text(session.state)))
            })
            .collect();
        choices.push(Choice::new("New terminal", |this, window, cx| {
            this.new_terminal(true, window, cx);
        }));
        let picker = Picker::new("Show next to this tab", "Choose a tab", window, cx);
        self.open_picker(picker.choices(choices), window, cx);
    }

    // Projects

    pub fn pick_project(
        &mut self,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, PathBuf, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) {
        let choice = |project: &Project| {
            let (path, then) = (project.path.clone(), then.clone());
            Choice::new(project.name(), move |this, window, cx| {
                then(this, path.clone(), window, cx);
            })
            .detail(Some(project.path.display().to_string()))
        };
        let choices = self.overview.projects.iter().map(choice).collect();
        let picker = Picker::new(title, "Choose a project", window, cx);
        self.open_picker(picker.choices(choices), window, cx);
    }

    /// Asks which ignored files the project's new tasks get a copy of.
    fn pick_copies(&mut self, project: PathBuf, _: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let request = Request::Ignored { project: project.clone() };
        self.link.ask(request, move |answer, window, cx| {
            let Response::Files(mut files) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                let known = this.overview.projects.iter().find(|other| other.path == project);
                let copies = known.map(|known| known.copies.clone()).unwrap_or_default();
                files.extend(
                    copies.iter().filter(|copy| !files.contains(copy)).cloned().collect::<Vec<_>>(),
                );
                this.show_copies(project, files, copies, window, cx);
            });
        });
    }

    fn show_copies(
        &mut self,
        project: PathBuf,
        files: Vec<String>,
        copies: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = Project::at(project.clone()).name();
        if files.is_empty() {
            return self.report(format!("{name} has no files that git ignores"), cx);
        }
        let choice = |file: &String| {
            let copied = copies.contains(file);
            let (project, files, file) = (project.clone(), files.clone(), file.clone());
            let mut copies = copies.clone();
            Choice::new(file.clone(), {
                match copied {
                    true => copies.retain(|copy| *copy != file),
                    false => copies.push(file),
                }
                move |this, window, cx| {
                    let (project, copies) = (project.clone(), copies.clone());
                    let request =
                        Request::SetCopies { project: project.clone(), files: copies.clone() };
                    this.link.send(request);
                    this.show_copies(project, files.clone(), copies, window, cx);
                }
            })
            .detail(copied.then_some("new tasks get a copy"))
        };
        let title = format!("New tasks of {name} get a copy of these. Agents can read them");
        let choices = files.iter().map(choice).collect();
        let picker = Picker::new(title, "Choose a file to add or remove it", window, cx);
        self.open_picker(picker.choices(choices), window, cx);
    }

    /// Lists messages between agents. Choosing one goes to who got it.
    fn pick_message(&mut self, project: PathBuf, _: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let request = Request::Messages { project: project.clone(), limit: LISTED };
        self.link.ask(request, move |answer, window, cx| {
            let Response::Messages(messages) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                if messages.is_empty() {
                    return this.report("The agents have not told each other anything yet", cx);
                }
                let choice = |message: &Message| {
                    let Message { sender, receiver, fate, depth, to, .. } = message;
                    let (line, to) = (message.text.lines().next().unwrap_or_default(), *to);
                    let what = format!("{sender} to {receiver} · {}, step {depth}", fate.label());
                    Choice::new(clean(line), move |this: &mut Self, window, cx| {
                        match this.overview.session(to).is_some() {
                            true => this.open_session(to, window, cx),
                            false => this.report("That agent was closed", cx),
                        }
                    })
                    .detail(Some(clean(&what)))
                };
                let choices = messages.iter().map(choice).collect();
                let title = format!(
                    "What the agents of {} told each other",
                    Project::at(project.clone()).name()
                );
                let picker = Picker::new(title, "Choose one to go to who got it", window, cx);
                this.open_picker(picker.choices(choices), window, cx);
            });
        });
    }

    fn pick_chain_limit(&mut self, project: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let known = self.overview.projects.iter().find(|other| other.path == project);
        let now = known.and_then(|known| known.chain_limit).unwrap_or(CHAIN_LIMIT);
        let choice = |limit: u32| {
            let project = project.clone();
            let label = match limit {
                0 => "Never".to_owned(),
                1 => "Once after each prompt of yours".to_owned(),
                _ => format!("{limit} times after each prompt of yours"),
            };
            Choice::new(label, move |this: &mut Self, _, _| {
                let limit = Some(limit).filter(|limit| *limit != CHAIN_LIMIT);
                this.link.send(Request::SetChainLimit { project: project.clone(), limit });
            })
            .detail((limit == now).then_some("now"))
        };
        let mut limits = vec![0, 1, 3, CHAIN_LIMIT, 10, 20, now];
        limits.sort_unstable();
        limits.dedup();
        let name = Project::at(project.clone()).name();
        let title = format!("The agents of {name} may prompt each other");
        let picker = Picker::new(title, "At the limit, the inbox asks you", window, cx);
        let choices = limits.into_iter().map(choice).collect();
        self.open_picker(picker.choices(choices), window, cx);
    }

    fn pick_extension(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        self.link.ask(Request::Extensions, move |answer, window, cx| {
            let Response::Extensions(all) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                let hint = "Type a folder, or the address of a git repository, to add one";
                let picker = Picker::new("Languages and themes", hint, window, cx);
                let picker = picker.find(move |query, _, _, _| {
                    let query = query.trim().to_owned();
                    let fits = all.iter().filter(|extension| extension.name.contains(&query));
                    let remove = |extension: &Extension| {
                        let name = extension.name.clone();
                        Choice::new(format!("Remove {name}"), move |this: &mut Self, window, cx| {
                            let title = format!("Remove the extension {name}?");
                            let request = Request::RemoveExtension { name: name.clone() };
                            this.confirm(title, "Remove it", request, window, cx);
                        })
                        .detail(Some(clean(&extension.effects().join(" · "))))
                    };
                    let mut choices: Vec<_> = fits.map(remove).collect();
                    if query.contains(['/', '\\', ':']) {
                        let label = format!("Look at the extension in {query}");
                        choices.push(Choice::new(label, move |this: &mut Self, _, cx| {
                            this.inspect_extension(query.clone(), cx);
                        }));
                    }
                    choices
                });
                this.open_picker(picker, window, cx);
            });
        });
    }

    /// Shows all that it does before it is added: it can name programs to run.
    fn inspect_extension(&mut self, source: String, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let request = Request::InspectExtension { source: source.clone() };
        self.link.ask(request, move |answer, window, cx| {
            let Response::Extension(agreed) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                let does = clean(&agreed.effects().join(", "));
                let title = format!("The extension {} {does}. Add it?", agreed.name);
                let request = Request::AddExtension { source: source.clone(), agreed };
                let choices = vec![
                    Choice::new("Do not add it", |_, _, _| {}),
                    Choice::new("Add it", move |this: &mut Self, _, _| {
                        this.link.send(request.clone());
                    }),
                ];
                let picker = Picker::new(title, "Do you agree?", window, cx).choices(choices);
                this.open_picker(picker, window, cx);
            });
        });
    }

    /// Asks for a folder by its path. This needs no file dialog, which some
    /// Linux desktops do not have.
    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = Picker::new("Open a project", "Type the path of a folder", window, cx);
        let picker = picker.find(|query, _, _, _| folder_choices(query));
        let near = self.project().and_then(|path| Some(path.parent()?.to_owned()));
        let start = near.or_else(std::env::home_dir).unwrap_or_default();
        picker.set_query(format!("{}{}", start.display(), std::path::MAIN_SEPARATOR), window, cx);
        self.open_picker(picker, window, cx);
    }

    fn pick_folder_in(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_folder(window, cx);
        if let Some(picker) = &self.picker {
            let path = format!("{}{}", path.display(), std::path::MAIN_SEPARATOR);
            picker.set_query(path, window, cx);
        }
        self.update_picker(window, cx);
    }

    // Names, and ending things

    fn rename(
        &mut self,
        title: &'static str,
        old: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: impl Fn(Option<String>) -> Request + Clone + 'static,
    ) {
        let picker = Picker::new(title, "Type a name", window, cx).find(move |query, _, _, _| {
            let name = Some(query.trim().to_owned()).filter(|name| !name.is_empty());
            let label = match &name {
                Some(name) => format!("Name it “{name}”"),
                None => "Use its own title".into(),
            };
            let request = request.clone();
            vec![Choice::new(label, move |this, _, _| {
                this.link.send(request(name.clone()));
            })]
        });
        picker.set_query(old, window, cx);
        self.open_picker(picker, window, cx);
    }

    fn confirm(
        &mut self,
        title: String,
        yes: &'static str,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choices = vec![
            Choice::new("Keep it", |_, _, _| {}),
            Choice::new(yes, move |this, _, _| {
                this.link.send(request.clone());
            }),
        ];
        let picker = Picker::new(title, "Are you sure?", window, cx).choices(choices);
        self.open_picker(picker, window, cx);
    }

    fn close_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = self.current_info() else { return };
        let request = Request::Close { session: info.id };
        // Closing a terminal with nothing but a shell loses nothing. Of other
        // programs we cannot say that.
        if info.state == State::Exited || (!is_agent(info) && info.command.is_empty()) {
            self.link.send(request);
            return;
        }
        let title = format!("Close “{}”? This ends its program.", session_title(info));
        self.confirm(title, "End it and close the tab", request, window, cx);
    }

    fn close_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.current_task() else { return };
        let (id, count) = (task.id, self.overview.sessions_of(task.id).count());
        let name = self.overview.task_title(task);
        let ends = match count {
            0 => String::new(),
            1 => " This ends 1 program.".to_owned(),
            _ => format!(" This ends {count} programs."),
        };
        let title = format!("Close “{name}”?{ends}");
        if task.worktree.is_none() {
            let request = Request::CloseTask { task: id, leftover: Leftover::Refuse };
            return self.confirm(title, "End everything in it and close it", request, window, cx);
        }
        let this = cx.weak_entity();
        self.link.ask(Request::Unfinished { task: id }, move |answer, window, cx| {
            let Response::Unfinished(unfinished) = answer else { return };
            let close = |label: String, leftover| {
                Choice::new(label, move |this, _, _| {
                    this.link.send(Request::CloseTask { task: id, leftover });
                })
            };
            let mut choices = vec![Choice::new("Keep it", |_, _, _| {})];
            if unfinished.is_empty() {
                let label = "Close it. All its work is merged";
                choices.push(close(label.into(), Leftover::Refuse));
            } else {
                let label = "Close it, but leave its folder and branch";
                choices.push(close(label.into(), Leftover::Keep));
                choices.push(close(format!("Lose {unfinished}"), Leftover::Discard));
            }
            let _ = this.update(cx, |this, cx| {
                let picker = Picker::new(title, "Are you sure?", window, cx).choices(choices);
                this.open_picker(picker, window, cx);
            });
        });
    }

    // Changes

    pub fn current_task(&self) -> Option<&TaskInfo> {
        self.overview.task(self.task?)
    }

    /// Goes to the review, or closes it from there.
    fn toggle_review(&mut self, was_in_side: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.is_some() && was_in_side {
            self.close_side(window, cx);
        } else if self.task.is_some() {
            self.open_side(Side::Review, window, cx);
        }
    }

    fn close_side(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_side(Side::Closed);
        self.in_side = false;
        self.sync(window, cx);
        self.focus_content(window, cx);
    }

    /// Lets the review do it, opening that first if needed.
    fn in_review(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.task.is_none() {
            return;
        }
        if self.review.is_none() {
            self.open_side(Side::Review, window, cx);
        }
        if let Some(review) = self.review.clone() {
            review.update(cx, |review, cx| review.run(command, window, cx));
        }
    }

    fn send_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.current_task() else { return };
        let id = task.id;
        if task.review.comments.is_empty() {
            return self.report("There are no comments to send", cx);
        }
        self.pick_own_agent(id, "Send the comments to", window, cx, move |this, session, _, _| {
            this.link.send(Request::SendComments { task: id, session });
        });
    }

    /// Opens a list that is filled when the daemon has answered.
    fn pick_from(
        &mut self,
        picker: Picker,
        request: Request,
        choices: impl FnOnce(Response) -> Vec<Choice> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        let title = picker.title.clone();
        self.open_picker(picker, window, cx);
        self.link.ask(request, move |answer, window, cx| {
            let _ = this.update(cx, |this, cx| {
                if let Some(picker) = this.picker.as_mut().filter(|picker| picker.title == title) {
                    picker.choices = choices(answer);
                    this.update_picker(window, cx);
                    cx.notify();
                }
            });
        });
    }

    fn pick_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.task else { return };
        let picker = Picker::new("Earlier commits", "Search in their messages", window, cx);
        let request = Request::Log { task, limit: LISTED * 2 };
        let choices = |answer| {
            let Response::Log(commits) = answer else { return vec![] };
            let choice = |commit: mustercode_protocol::Commit| {
                let detail = format!("{} · {}", commit.author, commit.id.get(..8).unwrap_or(""));
                Choice::new(commit.subject, move |this, window, cx| {
                    this.open_side(Side::Review, window, cx);
                    if let Some(review) = &this.review {
                        let against = Against::Commit(commit.id.clone());
                        review.update(cx, |review, cx| review.set_against(against, cx));
                    }
                })
                .detail(Some(detail))
            };
            commits.into_iter().map(choice).collect()
        };
        self.pick_from(picker, request, choices, window, cx);
    }

    fn pick_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.task else { return };
        let picker = Picker::new("Open a file", "Type part of its path", window, cx);
        self.open_picker(picker, window, cx);
        let this = cx.weak_entity();
        self.link.ask(Request::Files { task }, move |answer, window, cx| {
            let Response::Files(files) = answer else { return };
            let find = move |query: &str, _: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                let choice = |file: &String| {
                    let name = file.clone();
                    Choice::new(name.clone(), move |this: &mut Self, window, cx| {
                        this.open_side(Side::File(name.clone(), Position::default()), window, cx);
                    })
                };
                matching(&files, query).map(choice).collect()
            };
            let _ = this.update(cx, |this, cx| {
                this.picker = this.picker.take().map(|picker| picker.find(find));
                this.update_picker(window, cx);
            });
        });
    }

    fn pick_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.current_task() else { return };
        let id = task.id;
        let switch = move |branch: String, create: bool| {
            move |this: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                let branch = branch.clone();
                this.link.send(Request::SwitchBranch { task: id, branch, create });
            }
        };
        if let Some(tree) = &task.worktree {
            let old = tree.branch.clone();
            let picker = Picker::new("Rename this task's branch", "Type a name", window, cx);
            let picker = picker.find(move |query, _, _, _| {
                let name = query.trim().to_owned();
                let choice = Choice::new(format!("Name it {name}"), switch(name.clone(), true));
                if name.is_empty() { vec![] } else { vec![choice] }
            });
            picker.set_query(old, window, cx);
            return self.open_picker(picker, window, cx);
        }
        let picker = Picker::new("Change the branch", "Choose one, or type a name", window, cx);
        self.open_picker(picker, window, cx);
        let this = cx.weak_entity();
        self.link.ask(Request::Branches { task: id }, move |answer, window, cx| {
            let Response::Branches(branches) = answer else { return };
            let find = move |query: &str, _: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                let choice = |name: &String| Choice::new(name.clone(), switch(name.clone(), false));
                let mut choices: Vec<_> = matching(&branches, query).map(choice).collect();
                let name = query.trim().to_owned();
                if !name.is_empty() && !branches.contains(&name) {
                    let label = format!("Make a new branch {name}");
                    choices.push(Choice::new(label, switch(name, true)));
                }
                choices
            };
            let _ = this.update(cx, |this, cx| {
                this.picker = this.picker.take().map(|picker| picker.find(find));
                this.update_picker(window, cx);
            });
        });
    }

    fn land_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.current_task() else { return };
        let Some(tree) = &task.worktree else {
            return self.report("This task has no branch of its own", cx);
        };
        let title = format!("Merge {} into {}?", tree.branch, tree.base);
        let label = format!("Merge it into {}", tree.base);
        let choices = vec![
            Choice::new("Not now", |_, _, _| {}),
            Choice::new(label, |this, window, cx| this.in_review(Command::LandTask, window, cx)),
        ];
        let picker = Picker::new(title, "Are you sure?", window, cx).choices(choices);
        self.open_picker(picker, window, cx);
    }

    // Commands

    fn pick_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = COMMANDS.iter().filter(|entry| entry.0 != Command::Palette);
        let choice = |(command, name, ..): &(Command, &'static str, _, _)| {
            let command = *command;
            Choice::new(*name, move |this, window, cx| this.run(command, window, cx))
                .detail(key_text(command))
        };
        let choices = entries.map(choice).collect();
        let picker = Picker::new("Commands", "Type what you want to do", window, cx);
        self.open_picker(picker.choices(choices), window, cx);
    }

    fn pick_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tasks = self.overview.ordered_tasks();
        let choice = |task: &&mustercode_protocol::TaskInfo| {
            let id = task.id;
            let project = Project::at(task.project.clone()).name();
            let title = self.overview.task_title(task);
            Choice::new(format!("{project} · {title}"), move |this, window, cx| {
                this.go_to(id, window, cx);
            })
            .detail(Some(state_text(self.overview.task_state(id))))
        };
        let choices = tasks.iter().map(choice).collect();
        let picker = Picker::new("Go to a task", "Type part of its name", window, cx);
        self.open_picker(picker.choices(choices), window, cx);
    }

    fn pick_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.current_pane(cx).and_then(|_| self.project()) else { return };
        let picker = Picker::new("Earlier prompts", "Search in this project", window, cx);
        self.open_picker(picker, window, cx);
        // The daemon searches. Its answer is used if the text is still the same.
        let find = move |query: &str, this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            let (weak, asked) = (cx.weak_entity(), query.to_owned());
            let request = Request::Prompts {
                project: Some(project.clone()),
                contains: asked.clone(),
                limit: LISTED,
            };
            this.link.ask(request, move |answer, _, cx| {
                let Response::Prompts(prompts) = answer else { return };
                let choice = |prompt: mustercode_protocol::PastPrompt| {
                    let line = prompt.text.lines().next().unwrap_or_default().to_owned();
                    let more = prompt.text.lines().count().saturating_sub(1);
                    Choice::new(line, move |this: &mut Self, window, cx| {
                        if let Some(pane) = this.current_pane(cx) {
                            let text = prompt.text.clone();
                            pane.update(cx, |pane, cx| pane.use_prompt(text, window, cx));
                        }
                    })
                    .detail((more > 0).then(|| format!("+{more} lines")))
                };
                let _ = weak.update(cx, |this, cx| {
                    if let Some(picker) = &mut this.picker
                        && picker.query(cx) == asked
                    {
                        picker.choices = prompts.into_iter().map(choice).collect();
                        cx.notify();
                    }
                });
            });
            this.picker.as_ref().map_or(vec![], |picker| picker.choices.clone())
        };
        self.picker = self.picker.take().map(|picker| picker.find(find));
        self.update_picker(window, cx);
    }

    fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lost {
            let (link, messages) = Link::connect();
            self.use_link(link, messages, window, cx);
            cx.notify();
        }
    }

    pub fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_side(window, cx);
        let in_side = self.in_side;
        self.close_picker(window, cx);
        if !self.lost && self.problem.take().is_some() {
            cx.notify();
        }
        let session = self.current();
        let pane = self.current_pane(cx);
        match command {
            Command::Palette => self.pick_command(window, cx),
            Command::Inbox => self.show_inbox(window, cx),
            Command::NextNeedsYou => self.next_needs_you(window, cx),
            Command::GoToTask => self.pick_task(window, cx),
            Command::NextTask => self.step_task(1, window, cx),
            Command::PreviousTask => self.step_task(-1, window, cx),
            Command::NewTask => self.pick_agent(None, window, cx),
            Command::AddAgent => self.pick_addition(window, cx),
            Command::NewTerminal => self.new_terminal(false, window, cx),
            Command::OpenProject => self.pick_folder(window, cx),
            Command::CloseProject => {
                self.pick_project("Close a project", window, cx, |this, path, _, _| {
                    this.link.send(Request::CloseProject { path });
                });
            }
            Command::Copies => {
                let title = "Choose the ignored files that new tasks get";
                match self.sure_project() {
                    Some(project) => self.pick_copies(project, window, cx),
                    None => self.pick_project(title, window, cx, Self::pick_copies),
                }
            }
            Command::Messages => {
                let title = "What the agents told each other";
                match self.sure_project() {
                    Some(project) => self.pick_message(project, window, cx),
                    None => self.pick_project(title, window, cx, Self::pick_message),
                }
            }
            Command::Extensions => self.pick_extension(cx),
            Command::ChainLimit => {
                let title = "Choose how often agents may prompt each other";
                match self.sure_project() {
                    Some(project) => self.pick_chain_limit(project, window, cx),
                    None => self.pick_project(title, window, cx, Self::pick_chain_limit),
                }
            }
            Command::RenameTask => {
                let Some(task) = self.task.and_then(|task| self.overview.task(task)) else {
                    return;
                };
                let (id, old) = (task.id, task.name.clone().unwrap_or_default());
                self.rename("Rename this task", old, window, cx, move |name| Request::RenameTask {
                    task: id,
                    name,
                });
            }
            Command::CloseTask => self.close_task(window, cx),
            Command::NextSession => self.step_session(1, window, cx),
            Command::PreviousSession => self.step_session(-1, window, cx),
            Command::RenameSession => {
                let Some(info) = self.current_info() else { return };
                let (id, old) = (info.id, info.name.clone().unwrap_or_default());
                self.rename("Rename this tab", old, window, cx, move |name| Request::Rename {
                    session: id,
                    name,
                });
            }
            Command::RestartSession => {
                if let Some(session) = session {
                    self.link.send(Request::Restart { session });
                }
            }
            Command::CloseSession => self.close_session(window, cx),
            Command::Split => self.pick_split(window, cx),
            Command::CloseSplit => {
                if let (Some(task), Some(session)) = (self.task, session) {
                    let layout = self.layouts.entry(task).or_default();
                    layout.shown = vec![session];
                    layout.current = 0;
                    self.sync(window, cx);
                }
            }
            Command::NextSplit => self.next_split(window, cx),
            Command::WritePrompt => {
                if let Some(pane) = pane {
                    pane.update(cx, |pane, cx| pane.write_prompt(window, cx));
                }
            }
            Command::PromptHistory => self.pick_prompt(window, cx),
            Command::StopTurn => match self.current_info() {
                Some(info) if info.kind == Kind::Acp => {
                    self.link.send(Request::Cancel { session: info.id });
                }
                // The key that interrupts every agent we know. It approves nothing.
                Some(info) if is_agent(info) && info.state == State::Working => {
                    let data = "\x1b".into();
                    self.link.send(Request::Input { session: info.id, data });
                }
                _ => {}
            },
            Command::Review => self.toggle_review(in_side, window, cx),
            Command::OpenFile => self.pick_file(window, cx),
            Command::SaveFile => {
                if let Some((_, editor)) = &self.editor {
                    editor.update(cx, |editor, cx| editor.save(cx));
                }
            }
            Command::CloseSide => self.close_side(window, cx),
            Command::History => self.pick_commit(window, cx),
            Command::SwitchBranch => self.pick_branch(window, cx),
            Command::SendComments => self.send_comments(window, cx),
            Command::LandTask => self.land_task(window, cx),
            Command::NextChange
            | Command::PreviousChange
            | Command::Accept
            | Command::Reject
            | Command::UndoReject
            | Command::Comment
            | Command::RemoveComment
            | Command::OpenChange
            | Command::ShowAll
            | Command::ShowNotStaged
            | Command::ShowStaged
            | Command::StageChange
            | Command::Commit
            | Command::UpdateTask
            | Command::AbortMerge
            | Command::KeepOurs
            | Command::KeepTheirs
            | Command::KeepBoth => self.in_review(command, window, cx),
            Command::Definition
            | Command::References
            | Command::GoBack
            | Command::Symbols
            | Command::Complete
            | Command::Explain
            | Command::RenameSymbol
            | Command::Format
            | Command::Problems
            | Command::NextProblem
            | Command::Trust => self.run_code(command, window, cx),
            Command::Breakpoint
            | Command::Debug
            | Command::DebugWith
            | Command::DebugPause
            | Command::DebugStop
            | Command::StepOver
            | Command::StepInto
            | Command::StepOut
            | Command::Calls
            | Command::Evaluate => self.run_debug(command, window, cx),
            Command::Issues
            | Command::MergeRequests
            | Command::TaskMerge
            | Command::TaskIssue
            | Command::NewIssue
            | Command::Push
            | Command::Pull
            | Command::Pipeline
            | Command::SendReview
            | Command::Wiki
            | Command::PublishWiki
            | Command::StartTopic
            | Command::WriteComment
            | Command::AnswerThread
            | Command::ResolveThread
            | Command::BriefThreads
            | Command::ShowLog
            | Command::BriefCheck
            | Command::RunCheck
            | Command::Approve
            | Command::Ready
            | Command::MergeTopic
            | Command::CloseTopic
            | Command::EditWiki
            | Command::Browse
            | Command::Refresh => self.run_forge(command, window, cx),
            Command::Copy => {
                if let Some(pane) = pane {
                    pane.update(cx, |pane, cx| pane.copy(cx));
                }
            }
            Command::Paste => {
                if let Some(pane) = pane {
                    pane.update(cx, |pane, cx| pane.paste(window, cx));
                }
            }
            Command::Reconnect => self.reconnect(window, cx),
            Command::Quit => window.remove_window(),
        }
    }

    // Drawing

    fn tabs(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let task = self.task.filter(|_| !self.inbox)?;
        let shown = self.layouts.get(&task)?;
        let tab = |session: &SessionInfo| {
            let id = session.id;
            let dot = state_dot(session.state, cx);
            let title = div().max_w(px(220.)).truncate().child(session_title(session));
            Button::new(("tab", id as usize))
                .small()
                .ghost()
                .selected(shown.shown.contains(&id))
                .child(
                    h_flex()
                        .gap_2()
                        .when(is_agent(session), |tab| tab.child(dot))
                        .child(title)
                        .when(shown.current() != Some(id), |tab| tab.opacity(0.7)),
                )
                .when(shown.current() == Some(id), |tab| tab.bg(cx.theme().sidebar_accent))
                .on_click(cx.listener(move |this, _, window, cx| this.open_session(id, window, cx)))
        };
        let tabs: Vec<_> = self.overview.sessions_of(task).map(tab).collect();
        let add = Button::new("add").label("+").small().ghost().tooltip("Add to this task");
        let add = add.on_click(|_, window, cx| {
            window.dispatch_action(Box::new(Run(Command::AddAgent)), cx);
        });
        Some(
            h_flex()
                .id("tabs")
                .flex_none()
                .w_full()
                .overflow_x_scroll()
                .p_1()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .children(tabs)
                .child(add),
        )
    }

    fn welcome(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, label: &'static str, command: Command| {
            let label = match key_text(command) {
                Some(keys) => format!("{label}  {keys}"),
                None => label.to_owned(),
            };
            Button::new(id).label(label).outline().on_click(move |_, window, cx| {
                window.dispatch_action(Box::new(Run(command)), cx);
            })
        };
        let empty = self.overview.projects.is_empty();
        if self.task.is_some() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_4()
                .text_color(cx.theme().muted_foreground)
                .child("Nothing is running in this task.")
                .child(button("add-agent", "Add an agent", Command::AddAgent))
                .child(button("review", "Review its changes", Command::Review))
                .child(button("close-task", "Close it", Command::CloseTask));
        }
        let text = if empty { "Open a project to begin." } else { "Start a task to begin." };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .child(div().text_color(cx.theme().muted_foreground).child(text))
            .when(!empty, |v| {
                v.child(button("start", "New task", Command::NewTask)).child(button(
                    "issues",
                    "Show the issues",
                    Command::Issues,
                ))
            })
            .child(button("open", "Open a project", Command::OpenProject))
    }

    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.inbox {
            return self.inbox_view(cx).into_any_element();
        }
        let side = match (&self.review, &self.editor) {
            (Some(review), _) => Some(AnyView::from(review.clone())),
            (_, Some((_, editor))) => Some(AnyView::from(editor.clone())),
            _ => self.page.clone().map(AnyView::from),
        };
        // Drawn again only when it changes.
        let side = side.map(|side| side.cached(StyleRefinement::default().size_full()));
        if self.panes.is_empty() {
            return side.map_or_else(
                || self.welcome(cx).into_any_element(),
                |side| div().size_full().child(side).into_any_element(),
            );
        }
        let current = self.current();
        let several = self.panes.len() > 1;
        let (line, active) = (cx.theme().border, cx.theme().ring);
        let panes = self.panes.iter().map(|pane| {
            let is_current = Some(pane.read(cx).id()) == current;
            // Drawn again only when it changes.
            let view = pane.clone().cached(StyleRefinement::default().size_full());
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .when(several, |pane| {
                    pane.border_t_2().border_color(if is_current { active } else { line })
                })
                .child(view)
        });
        let panes = h_flex().size_full().gap_px().bg(line).children(panes);
        let Some(side) = side else { return panes.into_any_element() };
        h_resizable("side")
            .child(resizable_panel().child(panes))
            .child(resizable_panel().child(side))
            .into_any_element()
    }

    fn problem(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let text = self.problem.clone()?;
        let again = Button::new("reconnect").label("Connect again").small().outline();
        Some(
            h_flex()
                .id("problem")
                .flex_none()
                .w_full()
                .px_3()
                .py_1()
                .gap_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_sm()
                .text_color(cx.theme().warning)
                .child(div().flex_1().min_w_0().child(text))
                .when(self.lost, |bar| {
                    bar.child(
                        again.on_click(
                            cx.listener(|this, _, window, cx| this.reconnect(window, cx)),
                        ),
                    )
                }),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Some Linux desktops leave the title bar to the program.
        let own_title = matches!(window.window_decorations(), Decorations::Client { .. });
        let content = v_flex()
            .size_full()
            .min_w_0()
            .children(self.tabs(cx))
            .child(div().flex_1().min_h_0().child(self.content(cx)))
            .children(self.debugger.as_ref().map(|(debugger, _)| {
                let view = debugger.clone().cached(StyleRefinement::default().size_full());
                div().flex_none().w_full().h(px(DEBUGGER_HEIGHT)).child(view)
            }))
            .children(self.problem(cx));
        let sidebar = self.sidebar.clone().cached(StyleRefinement::default().size_full());
        let panels = h_resizable("main")
            .child(resizable_panel().size(px(260.)).size_range(px(160.)..px(480.)).child(sidebar))
            .child(resizable_panel().child(content));
        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, Run(command): &Run, window, cx| {
                this.run(*command, window, cx);
            }))
            .when(own_title, |v| v.child(TitleBar::new().child("Mustercode")))
            .child(div().flex_1().min_h_0().w_full().child(panels))
            .children(self.picker_view(cx))
    }
}

/// The position after some steps, going around at the ends.
fn step_from(at: Option<usize>, step: isize, count: usize) -> Option<usize> {
    let count = isize::try_from(count).ok().filter(|count| *count > 0)?;
    let next = at.map_or(0, |at| (at as isize + step).rem_euclid(count));
    usize::try_from(next).ok()
}

/// Names that contain every word of the query, in any order.
fn matching<'a>(names: &'a [String], query: &str) -> impl Iterator<Item = &'a String> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let fits = move |name: &&String| {
        let name = name.to_lowercase();
        words.iter().all(|word| name.contains(word))
    };
    names.iter().filter(fits).take(LISTED)
}

/// The folder that was typed, and the ones it could become.
fn folder_choices(typed: &str) -> Vec<Choice> {
    let home = std::env::home_dir().unwrap_or_default();
    let path = match typed.strip_prefix('~') {
        Some(rest) => home.join(rest.trim_start_matches(std::path::is_separator)),
        None => PathBuf::from(typed),
    };
    let mut choices = Vec::new();
    if path.is_absolute() && path.is_dir() {
        let open = path.clone();
        choices.push(Choice::new(format!("Open {}", path.display()), move |this, _, _| {
            this.link.send(Request::OpenProject { path: open.clone() });
        }));
    }
    let (parent, start) = if typed.ends_with(std::path::is_separator) {
        (Some(path.as_path()), String::new())
    } else {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        (path.parent(), name)
    };
    let entries = parent.filter(|parent| parent.is_absolute()).map(std::fs::read_dir);
    let mut folders: Vec<PathBuf> = entries
        .and_then(Result::ok)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|entry| {
            let name = entry.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            name.starts_with(&start) && (start.starts_with('.') || !name.starts_with('.'))
        })
        .filter(|entry| *entry != path && entry.is_dir())
        .collect();
    folders.sort();
    choices.extend(folders.into_iter().take(LISTED).map(|folder| {
        let name = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Choice::new(name, move |this, window, cx| this.pick_folder_in(&folder, window, cx))
            .detail(Some("folder"))
    }));
    choices
}

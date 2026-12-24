//! The sessions, and everything that can be done with them.
//!
//! Lock order: a terminal reports its title while it is locked, and that locks
//! the sessions. So never use a terminal or an agent while holding the sessions.

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{
    Agent, Ask, Content, DIR_VARIABLE, DocumentEdit, Frame, Help, Kind, Leftover, Message,
    Overview, PastPrompt, Paths, Project, Report, Review, SESSION_VARIABLE, SessionId, SessionInfo,
    SessionSpec, State, TaskId, TaskInfo, TerminalSize, TopicId, Worktree, file_uri, uri_file,
};
use serde_json::Value;

use crate::{
    acp::{Acp, AcpEvent},
    agents::{self, Restore},
    debug::{self, Debuggers},
    detect::{Detector, Reading},
    environment::{Environment, UserEnvironment},
    git::{Git, slug},
    language::{self, Languages, Tell},
    lock,
    merges::{Beginning, Watched},
    notify::{self, Notification},
    platform, prompts,
    server::Clients,
    settings::Settings,
    store::{self, Saved, SavedSession},
    terminal::{Launch, Terminal, TerminalEvent, Trim},
    track::Tracker,
};

/// Time a program has to end by itself before it is killed.
const GRACE: Duration = Duration::from_secs(3);
/// When the machine shuts down, programs can end moments before the daemon is
/// told. They must come back, so an ending is recorded only after this long.
const ENDING_IS_FINAL: Duration = Duration::from_secs(5);
/// Lets a burst of output finish before its screen is read.
const BATCH: Duration = Duration::from_millis(50);
/// Agents treat Enter as part of the paste if it follows immediately.
const BEFORE_ENTER: Duration = Duration::from_millis(150);
/// Until then, a new foreground process may not have become its program yet.
const PROCESS_SETTLES: Duration = Duration::from_secs(2);
const MAX_TITLE: usize = 200;

pub struct Daemon {
    pub paths: Paths,
    pub clients: Clients,
    exe: String,
    environment: UserEnvironment,
    pub settings: Settings,
    detector: Detector,
    pub sessions: Mutex<Sessions>,
    saving: Mutex<()>,
    pub prompts: Mutex<()>,
    look: Signal,
    pub watched: Watched,
    pub languages: Arc<Languages>,
    pub debuggers: Debuggers,
    /// Held while a copy of a wiki changes.
    pub wikis: Mutex<()>,
    /// Held while an extension is fetched.
    pub adding: Mutex<()>,
    stopping: AtomicBool,
}

#[derive(Default)]
pub struct Sessions {
    last_id: SessionId,
    pub all: BTreeMap<SessionId, Session>,
    pub projects: Vec<Project>,
    last_task: TaskId,
    pub tasks: BTreeMap<TaskId, TaskInfo>,
    pub last_message: u64,
    /// Messages between agents that wait for the user.
    pub held: Vec<Message>,
}

pub struct Session {
    pub spec: SessionSpec,
    pub task: TaskId,
    size: TerminalSize,
    /// Kept after the program has ended, so that its output can be read.
    program: Option<Program>,
    /// Counts starts, so that news from an earlier program is ignored.
    generation: u64,
    ended: Option<Ended>,
    conversation: Option<String>,
    raw_title: String,
    title: Option<String>,
    pub agent: Option<&'static str>,
    foreground: Option<Foreground>,
    pub tracker: Tracker,
    unattended: Option<bool>,
    asks: Vec<Ask>,
    note: Option<String>,
    /// A prompt that is still being written.
    draft: String,
    /// How many agents prompted each other to get here. The user's prompt is 0.
    pub depth: u32,
    /// The user has typed something into the terminal and not sent it yet.
    pub typing: bool,
    /// The state that everyone was last told, and since when it has been so.
    announced: State,
    since: u64,
}

#[derive(Clone)]
enum Program {
    Terminal(Arc<Terminal>),
    Acp(Arc<Acp>),
}

struct Ended {
    code: Option<i32>,
    at: Instant,
    /// It ended before this daemon started.
    earlier: bool,
}

#[derive(Clone, Copy)]
struct Foreground {
    pid: u32,
    since: Instant,
    agent: Option<&'static str>,
    /// It was started so that it acts without asking.
    unattended: bool,
}

/// How much of a session's content a client has.
#[derive(Clone, Default)]
pub struct Position {
    generation: u64,
    /// Of a transcript.
    version: u64,
    /// A hash of each line of a terminal.
    lines: Vec<u64>,
}

#[derive(Default)]
struct Signal {
    raised: Mutex<bool>,
    condvar: Condvar,
}

impl Signal {
    fn raise(&self) {
        *lock(&self.raised) = true;
        self.condvar.notify_one();
    }

    fn wait(&self, until: Option<Instant>) {
        let raised = lock(&self.raised);
        let mut raised = match until {
            None => self.condvar.wait_while(raised, |raised| !*raised).unwrap(),
            Some(until) => {
                let timeout = until.saturating_duration_since(Instant::now());
                self.condvar.wait_timeout_while(raised, timeout, |raised| !*raised).unwrap().0
            }
        };
        *raised = false;
    }
}

impl Session {
    /// What the agent said last counts more than how it was started.
    fn unattended(&self) -> Option<bool> {
        self.unattended.or_else(|| {
            let started = agents::starts_unattended(&self.spec.command)
                || self.foreground.is_some_and(|foreground| foreground.unattended);
            started.then_some(true)
        })
    }

    fn new(spec: SessionSpec, task: TaskId, size: TerminalSize) -> Self {
        Self {
            agent: agents::identify(&spec.command),
            spec,
            task,
            size,
            program: None,
            generation: 0,
            ended: None,
            conversation: None,
            raw_title: String::new(),
            title: None,
            foreground: None,
            tracker: Tracker::default(),
            unattended: None,
            asks: vec![],
            note: None,
            draft: String::new(),
            depth: 0,
            typing: false,
            announced: State::Unknown,
            since: prompts::seconds(),
        }
    }

    fn state(&self) -> State {
        if self.ended.is_some() { State::Exited } else { self.tracker.state }
    }

    /// What to tell a user who is not looking at it.
    fn news(&self, project: &Project) -> Option<Notification> {
        if self.spec.kind == Kind::Terminal && self.agent.is_none() {
            return None;
        }
        let text = match (self.state(), &self.ended) {
            (State::NeedsYou, _) => match self.asks.first() {
                Some(ask) => format!("Needs you: {}", ask.title),
                None => "Needs you".into(),
            },
            (State::Done, _) => "Finished".into(),
            (_, Some(Ended { code: Some(code @ 1..), .. })) => format!("Ended with error {code}"),
            _ => return None,
        };
        let name = self.spec.name.as_ref().or(self.title.as_ref()).cloned();
        let name = name.unwrap_or_else(|| self.agent.unwrap_or("Agent").to_owned());
        let short = |text: &str| text.chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect();
        Some(Notification {
            title: short(&format!("{name} · {}", project.name())),
            text: short(&text),
        })
    }

    fn info(&self, id: SessionId) -> SessionInfo {
        let ended = self.ended.as_ref();
        let pid = match &self.program {
            Some(Program::Terminal(terminal)) => terminal.pid,
            Some(Program::Acp(acp)) => Some(acp.pid),
            None => None,
        };
        SessionInfo {
            id,
            task: self.task,
            kind: self.spec.kind,
            command: self.spec.command.clone(),
            cwd: self.spec.cwd.clone(),
            name: self.spec.name.clone(),
            title: self.title.clone(),
            agent: self.agent.map(Into::into),
            state: self.state(),
            since: self.since,
            asks: self.asks.clone(),
            turns: self.tracker.turns,
            unattended: self.unattended().filter(|_| ended.is_none()),
            pid: pid.filter(|_| ended.is_none()),
            exit_code: ended.and_then(|ended| ended.code),
            note: self.note.clone(),
        }
    }

    fn end(&mut self, code: Option<i32>) {
        self.ended = Some(Ended { code, at: Instant::now(), earlier: false });
    }
}

impl Daemon {
    pub fn new(paths: Paths) -> Result<Arc<Self>> {
        let exe = std::env::current_exe()?;
        let saved = store::load(&paths.sessions())
            .unwrap_or_else(|error| {
                crate::log(format_args!("starting without the saved sessions: {error:#}"));
                let _ =
                    std::fs::rename(paths.sessions(), paths.sessions().with_extension("damaged"));
                Saved::default()
            })
            .without_links();
        let mut sessions = Sessions {
            last_id: saved.last_id,
            projects: saved.projects,
            last_task: saved.last_task,
            last_message: saved.last_message,
            held: saved.held,
            tasks: saved.tasks.into_iter().map(|task| (task.id, task)).collect(),
            ..Sessions::default()
        };
        for old in saved.sessions {
            let task = sessions.task_for(&old.spec);
            let mut session = Session::new(old.spec, task, old.size);
            session.conversation = old.conversation;
            session.depth = old.depth;
            if old.ended {
                session.ended = Some(Ended { code: None, at: Instant::now(), earlier: true });
                session.note = Some("ended before the daemon was restarted".into());
            }
            sessions.last_id = sessions.last_id.max(old.id);
            sessions.all.insert(old.id, session);
        }
        Ok(Arc::new(Self {
            detector: Detector::load(&paths.config.join("rules")),
            settings: Settings::load(&paths.settings()),
            exe: exe.to_str().context("the program's path is not valid text")?.to_owned(),
            paths,
            clients: Clients::default(),
            environment: UserEnvironment::default(),
            sessions: Mutex::new(sessions),
            saving: Mutex::default(),
            prompts: Mutex::default(),
            look: Signal::default(),
            watched: Watched::default(),
            languages: Arc::default(),
            debuggers: Debuggers::default(),
            wikis: Mutex::default(),
            adding: Mutex::default(),
            stopping: AtomicBool::new(false),
        }))
    }

    /// Starts what was running when the last daemon stopped, then follows states.
    pub fn begin(self: &Arc<Self>) {
        // Chosen before any client can add a session, which must not start twice.
        let ids: Vec<SessionId> = {
            let sessions = lock(&self.sessions);
            let old = sessions.all.iter().filter(|(_, session)| session.ended.is_none());
            old.map(|(id, _)| *id).collect()
        };
        let this = self.clone();
        std::thread::spawn(move || {
            this.environment.get();
            for id in ids {
                this.restore(id);
            }
            this.watch_pipelines();
        });
        let this = self.clone();
        std::thread::spawn(move || {
            let mut again = None;
            loop {
                this.look.wait(again);
                std::thread::sleep(BATCH);
                again = this.read_screens();
            }
        });
    }

    pub fn overview(&self) -> Overview {
        let sessions = lock(&self.sessions);
        Overview {
            projects: sessions.projects.clone(),
            tasks: sessions.tasks.values().cloned().collect(),
            sessions: sessions.all.iter().map(|(id, session)| session.info(*id)).collect(),
            debugging: self.debuggers.all(),
            held: sessions.held.clone(),
        }
    }

    /// Tells the clients that something changed, and the user what they should
    /// know. Everything that changes a session ends with this.
    pub fn publish(&self) {
        let mut news = Vec::new();
        {
            let mut sessions = lock(&self.sessions);
            let Sessions { all, tasks, .. } = &mut *sessions;
            for (id, session) in all {
                if session.state() == session.announced {
                    continue;
                }
                // Not before: an ACP agent's question is known just before the
                // state says that there is one.
                if session.announced == State::NeedsYou {
                    session.asks.clear();
                }
                let looking = self.clients.are_looking_at(*id);
                if !looking && let Some(task) = tasks.get(&session.task) {
                    news.extend(session.news(&Project::at(task.project.clone())));
                }
                if looking {
                    session.tracker.seen();
                }
                session.announced = session.state();
                session.since = prompts::seconds();
            }
        }
        self.clients.overview_changed();
        if self.stopping.load(Ordering::Acquire) {
            return;
        }
        for notification in news {
            notify::show(&notification, &self.settings, self.environment.get());
        }
    }

    pub fn content(&self, id: SessionId, position: Position) -> Result<(Content, Position)> {
        let (program, generation, size) =
            self.with(id, |session| (session.program.clone(), session.generation, session.size))?;
        let mut position = position;
        if position.generation != generation {
            position = Position { generation, ..Position::default() };
        }
        let content = match program {
            Some(Program::Terminal(terminal)) => {
                Content::Frame(terminal.frame(&mut position.lines))
            }
            Some(Program::Acp(acp)) => {
                let (transcript, version) = acp.changes(position.version);
                position.version = version;
                Content::Transcript(transcript)
            }
            None => Content::Frame(Frame { cols: size.cols, rows: size.rows, ..Frame::default() }),
        };
        Ok((content, position))
    }

    pub fn environment(&self) -> &Environment {
        self.environment.get()
    }

    pub fn start(
        self: &Arc<Self>,
        mut spec: SessionSpec,
        size: TerminalSize,
        worktree: bool,
        topic: Option<TopicId>,
    ) -> Result<SessionId> {
        if spec.command.is_empty() {
            bail!("no command was given");
        }
        if !spec.cwd.is_absolute() || !spec.cwd.is_dir() {
            bail!("{} is not a directory", spec.cwd.display());
        }
        spec.cwd = real(&spec.cwd);
        check_size(size)?;
        if topic.is_some() && spec.task.is_some() {
            bail!("only a new task can be about something");
        }
        if spec.task.is_none() && topic.is_none() {
            // Someone who starts a program in a task's folder means that task.
            let sessions = lock(&self.sessions);
            let mut tasks = sessions.tasks.values();
            let inside = |task: &&TaskInfo| {
                task.worktree.as_ref().is_some_and(|tree| spec.cwd.starts_with(&tree.path))
            };
            spec.task = tasks.find(inside).map(|task| task.id);
        }
        let mut draft = String::new();
        let made = match (spec.task, topic) {
            (None, Some(topic)) => {
                let (task, first) = self.new_topic_task(&spec, topic)?;
                draft = first;
                Some(task)
            }
            (None, None) if worktree => self.new_worktree_task(&spec)?,
            _ => None,
        };
        spec.task = spec.task.or(made);
        let (id, task) = {
            let mut sessions = lock(&self.sessions);
            if let Some(task) = spec.task.filter(|task| !sessions.tasks.contains_key(task)) {
                bail!("no task {task}");
            }
            let task = sessions.task_for(&spec);
            spec.task = Some(task);
            if let Some(task) = sessions.tasks.get(&task) {
                spec.cwd = in_folder_of(task, &spec.cwd);
            }
            sessions.last_id += 1;
            let id = sessions.last_id;
            let mut session = Session::new(spec.clone(), task, size);
            if session.agent.is_some() || spec.kind == Kind::Acp {
                session.draft = draft;
            }
            sessions.all.insert(id, session);
            (id, task)
        };
        if let Err(error) = self.launch(id, spec.command, None) {
            lock(&self.sessions).remove(id);
            // Nothing has run in it, so it holds nothing.
            if made.is_some() && self.close_task(task, Leftover::Discard).is_err() {
                crate::log(format_args!("could not remove a new worktree"));
            }
            self.publish();
            return Err(error);
        }
        self.save();
        Ok(id)
    }

    /// A task with its own worktree. `None` where there is no repository.
    fn new_worktree_task(&self, spec: &SessionSpec) -> Result<Option<TaskId>> {
        let project = project_of(&spec.cwd);
        if !project.join(".git").exists() {
            return Ok(None);
        }
        let git = Git { dir: &project, environment: self.environment() };
        if !git.has_commits() {
            bail!("a worktree needs a first commit; make one, or share the project's folder");
        }
        let id = {
            let mut sessions = lock(&self.sessions);
            sessions.last_task += 1;
            sessions.last_task
        };
        let folder = self.worktrees_of(&project)?;
        let name = spec.name.as_deref().and_then(slug).unwrap_or_else(|| format!("task-{id}"));
        let worktree = git.add_worktree(&folder, &name)?;
        self.copy_ignored(&git, &worktree);
        let worktree = Some(worktree);
        let task = TaskInfo {
            id,
            name: spec.name.clone(),
            worktree,
            review: Review::default(),
            project: project.clone(),
            issue: None,
            merge: None,
            breakpoints: BTreeMap::new(),
        };
        let mut sessions = lock(&self.sessions);
        sessions.open_project(project);
        sessions.tasks.insert(id, task);
        Ok(Some(id))
    }

    /// A task about an issue or a merge request, and its first prompt.
    fn new_topic_task(&self, spec: &SessionSpec, topic: TopicId) -> Result<(TaskId, String)> {
        let project = project_of(&spec.cwd);
        let Beginning { name, worktree, issue, merge, draft } =
            self.begin_topic(&project, topic)?;
        let mut sessions = lock(&self.sessions);
        sessions.last_task += 1;
        let id = sessions.last_task;
        let task = TaskInfo {
            id,
            name: Some(spec.name.clone().unwrap_or(name)),
            worktree: Some(worktree),
            review: Review::default(),
            project: project.clone(),
            issue,
            merge,
            breakpoints: BTreeMap::new(),
        };
        sessions.open_project(project);
        sessions.tasks.insert(id, task);
        Ok((id, draft))
    }

    pub fn restart(self: &Arc<Self>, id: SessionId) -> Result<()> {
        let (spec, conversation) = self.with(id, |session| {
            session.ended.as_ref().context("the session is still running")?;
            anyhow::Ok((session.spec.clone(), session.conversation.clone()))
        })??;
        // The user asked for this, so even a command we would not repeat runs.
        let command = match (spec.kind, agents::restore(&spec.command, conversation.as_deref())) {
            (Kind::Terminal, Restore::Run(command)) => command,
            _ => spec.command,
        };
        self.launch(id, command, conversation)?;
        self.save();
        Ok(())
    }

    fn restore(self: &Arc<Self>, id: SessionId) {
        let Ok((spec, conversation)) =
            self.with(id, |session| (session.spec.clone(), session.conversation.clone()))
        else {
            return;
        };
        let restore = match spec.kind {
            // An ACP agent does nothing until it gets a prompt.
            Kind::Acp => Restore::Run(spec.command),
            Kind::Terminal => agents::restore(&spec.command, conversation.as_deref()),
        };
        let problem = match restore {
            Restore::Run(command) => match self.launch(id, command, conversation) {
                Ok(()) => return,
                Err(error) => format!("could not be started again: {error:#}"),
            },
            Restore::Leave => "not started again, because that could repeat its effects".into(),
        };
        let _ = self.with(id, |session| {
            session.end(None);
            session.note = Some(problem);
        });
        self.publish();
    }

    /// `conversation` is one that an ACP agent should load.
    fn launch(
        self: &Arc<Self>,
        id: SessionId,
        mut command: Vec<String>,
        conversation: Option<String>,
    ) -> Result<()> {
        if self.stopping.load(Ordering::Acquire) {
            bail!("the daemon is stopping");
        }
        let environment = self.environment.get();
        let (kind, cwd, size) =
            self.with(id, |session| (session.spec.kind, session.spec.cwd.clone(), session.size))?;
        let program = find_program(&command[0], environment, &cwd)?;
        if kind == Kind::Terminal {
            let extra = agents::reporting_arguments(&command, &self.exe);
            command.splice(1..1, extra);
        }
        command[0] = program;
        let mut extra = vec![(SESSION_VARIABLE, id.to_string())];
        if let Ok(dir) = std::env::var(DIR_VARIABLE) {
            extra.push((DIR_VARIABLE, dir));
        }
        let launch = Launch { command: &command, cwd: &cwd, environment, extra: &extra, size };

        let (generation, old) = self.with(id, |session| {
            session.generation += 1;
            session.ended = None;
            session.note = None;
            session.title = None;
            session.raw_title.clear();
            session.foreground = None;
            session.unattended = None;
            session.tracker.reset();
            (session.generation, session.program.take())
        })?;
        drop(old);
        let this = self.clone();
        let started = match kind {
            Kind::Terminal => Terminal::start(&launch, move |event| {
                this.terminal_event(id, generation, event);
            })
            .map(|terminal| Program::Terminal(Arc::new(terminal))),
            Kind::Acp => Acp::start(&launch, conversation, move |event| {
                this.acp_event(id, generation, event);
            })
            .map(Program::Acp),
        };
        let program = match started {
            Ok(program) => program,
            Err(error) => {
                let _ = self.with(id, |session| {
                    session.end(None);
                    session.note = Some(format!("{error:#}"));
                });
                self.publish();
                return Err(error);
            }
        };
        let kept = self.with(id, |session| session.program = Some(program.clone()));
        if kept.is_err() || self.stopping.load(Ordering::Acquire) {
            // Closed while it was starting.
            program.hang_up();
        }
        self.publish();
        self.clients.content_changed(id);
        self.look.raise();
        Ok(())
    }

    pub fn with<T>(&self, id: SessionId, act: impl FnOnce(&mut Session) -> T) -> Result<T> {
        let mut sessions = lock(&self.sessions);
        let session = sessions.all.get_mut(&id).with_context(|| format!("no session {id}"))?;
        Ok(act(session))
    }

    /// Like [`Self::with`], for news from a program that may have been replaced.
    fn hear<T>(&self, id: SessionId, from: u64, act: impl FnOnce(&mut Session) -> T) -> Option<T> {
        self.with(id, |session| (session.generation == from).then(|| act(session))).ok().flatten()
    }

    fn running(&self, id: SessionId) -> Result<Program> {
        self.with(id, |session| {
            if session.ended.is_some() {
                bail!("the session has ended");
            }
            session.program.clone().context("the session is still starting")
        })?
    }

    fn terminal(&self, id: SessionId) -> Result<Arc<Terminal>> {
        match self.running(id)? {
            Program::Terminal(terminal) => Ok(terminal),
            Program::Acp(_) => bail!("this agent has no terminal"),
        }
    }

    fn acp(&self, id: SessionId) -> Result<Arc<Acp>> {
        match self.running(id)? {
            Program::Acp(acp) => Ok(acp),
            Program::Terminal(_) => bail!("this agent runs in a terminal; answer it there"),
        }
    }

    fn terminal_event(self: &Arc<Self>, id: SessionId, from: u64, event: TerminalEvent) {
        match event {
            TerminalEvent::Output { first } => {
                if first {
                    self.look.raise();
                }
                self.clients.content_changed(id);
            }
            TerminalEvent::Title(title) => {
                let raw = title.unwrap_or_default();
                let clean = clean_title(&raw);
                let changed = self.hear(id, from, |session| {
                    session.raw_title = raw;
                    let changed = session.title != clean;
                    session.title = clean;
                    changed
                });
                if changed == Some(true) {
                    self.publish();
                }
            }
            TerminalEvent::Exited(code) => self.ended(id, from, code, None),
        }
    }

    fn acp_event(self: &Arc<Self>, id: SessionId, from: u64, event: AcpEvent) {
        match event {
            AcpEvent::Items => return self.clients.content_changed(id),
            AcpEvent::State(state) => {
                self.hear(id, from, |session| session.tracker.set(state));
            }
            AcpEvent::Asks(asks) => {
                self.hear(id, from, |session| session.asks = asks);
            }
            AcpEvent::Conversation(conversation) => {
                self.hear(id, from, |session| session.conversation = Some(conversation));
                self.save();
            }
            AcpEvent::Unattended(unattended) => {
                self.hear(id, from, |session| session.unattended = unattended);
            }
            AcpEvent::Exited(code, error) => {
                let error = error.filter(|_| code != Some(0));
                return self.ended(id, from, code, error.as_deref().and_then(clean_title));
            }
        }
        self.publish();
    }

    fn ended(self: &Arc<Self>, id: SessionId, from: u64, code: Option<i32>, note: Option<String>) {
        let heard = self.hear(id, from, |session| {
            session.end(code);
            session.note = note;
        });
        if heard.is_none() {
            return;
        }
        self.publish();
        let this = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(ENDING_IS_FINAL + Duration::from_millis(100));
            this.save();
        });
    }

    fn trim_terminals(&self) -> Option<Instant> {
        let terminals: Vec<Arc<Terminal>> = {
            let sessions = lock(&self.sessions);
            let programs = sessions.all.values().filter_map(|session| session.program.as_ref());
            let terminal = |program: &Program| match program {
                Program::Terminal(terminal) => Some(terminal.clone()),
                Program::Acp(_) => None,
            };
            programs.filter_map(terminal).collect()
        };
        let mut again = None;
        let mut freed = false;
        for terminal in terminals {
            match terminal.trim() {
                Trim::Nothing => {}
                Trim::Done => freed = true,
                Trim::At(at) => again = again.into_iter().chain([at]).min(),
            }
        }
        if freed {
            mustercode_protocol::release_memory();
        }
        again
    }

    /// Returns when to look again.
    fn read_screens(&self) -> Option<Instant> {
        let terminals: Vec<_> = {
            let sessions = lock(&self.sessions);
            let live = sessions.all.iter().filter(|(_, session)| session.ended.is_none());
            live.filter_map(|(id, session)| match &session.program {
                Some(Program::Terminal(terminal))
                    if terminal.changed.swap(false, Ordering::AcqRel)
                        || session.tracker.undecided() =>
                {
                    Some((*id, session.generation, terminal.clone()))
                }
                _ => None,
            })
            .collect()
        };
        let mut again = self.trim_terminals();
        let mut changed = false;
        for (id, generation, terminal) in terminals {
            let Some((own, known, title)) = self.hear(id, generation, |session| {
                let own = agents::identify(&session.spec.command);
                (own, session.foreground, session.raw_title.clone())
            }) else {
                continue;
            };
            let foreground = if own.is_some() { None } else { look_up(&terminal, known) };
            let agent = own.or(foreground.and_then(|foreground| foreground.agent));
            let reading = agent.map(|agent| self.detector.read(agent, &title, &terminal.screen()));
            self.hear(id, generation, |session| {
                let before = session.info(id);
                session.foreground = foreground;
                if session.agent != agent {
                    session.agent = agent;
                    session.tracker.reset();
                    session.unattended = None;
                    session.conversation = None;
                }
                if let Some(reading) = reading {
                    let next = session.tracker.observe(reading, Instant::now());
                    again = again.into_iter().chain(next).min();
                }
                changed |= session.info(id) != before;
            });
        }
        if changed {
            self.publish();
        }
        again
    }

    pub fn input(&self, id: SessionId, data: String) -> Result<()> {
        let terminal = self.terminal(id)?;
        self.with(id, |session| {
            if session.agent.is_some() {
                session.typing = leaves_text(session.typing, &data);
            }
            // An answer to a question goes on with what the agent did.
            if data.contains('\r') && session.tracker.state != State::NeedsYou {
                session.depth = 0;
            }
        })?;
        terminal.write(data)
    }

    pub fn resize(&self, id: SessionId, size: TerminalSize) -> Result<()> {
        check_size(size)?;
        if self.terminal(id)?.resize(size)? {
            self.with(id, |session| session.size = size)?;
            self.clients.content_changed(id);
        }
        Ok(())
    }

    pub fn scroll(&self, id: SessionId, lines: i32) -> Result<()> {
        let Some(Program::Terminal(terminal)) = self.with(id, |s| s.program.clone())? else {
            bail!("this session has no terminal");
        };
        terminal.scroll(lines);
        self.clients.content_changed(id);
        Ok(())
    }

    pub fn prompt(&self, id: SessionId, text: String) -> Result<()> {
        self.send_prompt(id, text)?;
        self.with(id, |session| session.draft.clear())
    }

    fn remember_prompt(&self, id: SessionId, text: &str) {
        let project = {
            let sessions = lock(&self.sessions);
            let task = sessions.all.get(&id).and_then(|session| sessions.tasks.get(&session.task));
            task.map(|task| task.project.clone())
        };
        let _one_at_a_time = lock(&self.prompts);
        let added = project.map_or(Ok(()), |project| {
            prompts::add(&self.paths.prompts(), project, text.trim(), self.environment.get())
        });
        if added.is_err() {
            crate::log(format_args!("could not add to the prompt history"));
        }
    }

    pub fn agents(&self) -> Vec<Agent> {
        agents::installed(self.environment.get())
    }

    pub fn prompts(&self, project: Option<&Path>, contains: &str, limit: usize) -> Vec<PastPrompt> {
        prompts::find(&self.paths.prompts(), project, contains, limit)
    }

    pub fn set_draft(&self, id: SessionId, text: String) -> Result<()> {
        self.with(id, |session| session.draft = text)
    }

    pub fn draft(&self, id: SessionId) -> Result<String> {
        self.with(id, |session| session.draft.clone())
    }

    /// Gives an agent a prompt, and adds it to the history.
    pub fn send_prompt(&self, id: SessionId, text: String) -> Result<()> {
        self.deliver(id, text.clone(), false)?;
        self.with(id, |session| session.depth = 0)?;
        self.remember_prompt(id, &text);
        Ok(())
    }

    /// `careful` is for text that the user has not seen.
    pub fn deliver(&self, id: SessionId, text: String, careful: bool) -> Result<()> {
        if text.trim().is_empty() {
            bail!("the prompt is empty");
        }
        let terminal = match self.running(id)? {
            Program::Acp(acp) => return acp.prompt(text),
            Program::Terminal(terminal) => terminal,
        };
        self.refuse_if_asking(id, &terminal)?;
        if careful {
            self.refuse_unless_ready(id, &terminal)?;
        }
        // Control characters could end the paste early or press other keys.
        let text: String = text
            .trim_end()
            .replace("\r\n", "\n")
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        if terminal.bracketed_paste() {
            terminal.write(format!("\x1b[200~{text}\x1b[201~"))?;
        } else if text.contains('\n') {
            bail!("this program would run each line of the prompt separately");
        } else {
            terminal.write(text)?;
        }
        std::thread::sleep(BEFORE_ENTER);
        self.refuse_if_asking(id, &terminal)?;
        if careful {
            self.refuse_unless_ready(id, &terminal)?;
        }
        terminal.write("\r")
    }

    /// Whether that agent acts without asking, as far as anything says so.
    pub fn is_unattended(&self, id: SessionId) -> Result<bool> {
        let program = self.running(id)?;
        let (known, agent, state) =
            self.with(id, |session| (session.unattended(), session.agent, session.tracker.state))?;
        Ok(match program {
            Program::Acp(_) if state == State::Unknown => {
                bail!("that agent is still starting; try again later")
            }
            _ if known == Some(true) => true,
            Program::Acp(_) => false,
            // The user can have changed it since the agent last told us.
            Program::Terminal(terminal) => {
                agent == Some("claude") && agents::shows_unattended(&terminal.screen())
                    || known.is_none()
                        && look_up(&terminal, None).is_some_and(|found| found.unattended)
            }
        })
    }

    /// In a shell the text would run as a command, and on a screen that we do
    /// not understand Enter could approve something.
    fn refuse_unless_ready(&self, id: SessionId, terminal: &Terminal) -> Result<()> {
        let (own, state, typing) = self.with(id, |session| {
            (agents::identify(&session.spec.command), session.tracker.state, session.typing)
        })?;
        let now = own.or_else(|| look_up(terminal, None).and_then(|found| found.agent));
        if now.is_none() {
            bail!("no agent runs in that session");
        }
        if !matches!(state, State::Idle | State::Done | State::Working) {
            bail!("it is not clear whether that agent can take a prompt now");
        }
        if typing {
            bail!("the user is writing to that agent; try again later");
        }
        Ok(())
    }

    /// Enter would answer an open question, which only the user may do.
    fn refuse_if_asking(&self, id: SessionId, terminal: &Terminal) -> Result<()> {
        let (state, agent, title) = self.with(id, |session| {
            (session.tracker.state, session.agent, session.raw_title.clone())
        })?;
        let asks = |agent| {
            self.detector.read(agent, &title, &terminal.screen()) == Reading::State(State::NeedsYou)
        };
        if state == State::NeedsYou || agent.is_some_and(asks) {
            bail!("the agent is waiting for your answer; attach to it first");
        }
        Ok(())
    }

    pub fn answer(&self, id: SessionId, request: u64, option: String) -> Result<()> {
        self.acp(id)?.answer(request, option)
    }

    pub fn cancel(&self, id: SessionId) -> Result<()> {
        self.acp(id)?.cancel()
    }

    pub fn seen(&self, id: SessionId) -> Result<()> {
        self.with(id, |session| session.tracker.seen())?;
        self.publish();
        Ok(())
    }

    pub fn report(&self, id: SessionId, report: Report) -> Result<()> {
        let save = self.with(id, |session| {
            if let Some(state) = report.state {
                session.tracker.report(state);
            }
            session.unattended = report.unattended.or(session.unattended);
            if let Some(title) = report.asks {
                session.asks = vec![Ask { title, request: None, options: vec![] }];
            }
            let new = report.conversation.is_some() && report.conversation != session.conversation;
            if new {
                session.conversation = report.conversation;
            }
            new
        })?;
        if save {
            self.save();
        }
        self.publish();
        Ok(())
    }

    pub fn rename(&self, id: SessionId, name: Option<String>) -> Result<()> {
        self.with(id, |session| session.spec.name = name)?;
        self.save();
        self.publish();
        Ok(())
    }

    pub fn close(&self, id: SessionId) -> Result<()> {
        if let Some(program) = self.forget(id)? {
            program.hang_up();
            std::thread::spawn(move || {
                std::thread::sleep(GRACE);
                program.kill();
                drop(program);
                mustercode_protocol::release_memory();
            });
        }
        Ok(())
    }

    /// Removes a session, and returns its program if that still runs.
    fn forget(&self, id: SessionId) -> Result<Option<Program>> {
        let session = lock(&self.sessions).remove(id);
        let session = session.with_context(|| format!("no session {id}"))?;
        lock(&self.sessions).held.retain(|message| message.to != id);
        self.debuggers.keep(|task| self.task(task).is_ok());
        self.save();
        self.publish();
        Ok(session.program.filter(|_| session.ended.is_none()))
    }

    pub fn task(&self, id: TaskId) -> Result<TaskInfo> {
        lock(&self.sessions).tasks.get(&id).cloned().with_context(|| format!("no task {id}"))
    }

    pub fn task_of(&self, session: SessionId) -> Result<TaskId> {
        self.with(session, |session| session.task)
    }

    pub fn change_task(&self, id: TaskId, change: impl FnOnce(&mut TaskInfo)) -> Result<()> {
        change(lock(&self.sessions).tasks.get_mut(&id).with_context(|| format!("no task {id}"))?);
        self.save();
        self.publish();
        Ok(())
    }

    pub fn rename_task(&self, id: TaskId, name: Option<String>) -> Result<()> {
        self.change_task(id, |task| task.name = name)
    }

    pub fn close_task(&self, id: TaskId, leftover: Leftover) -> Result<()> {
        let task = self.task(id)?;
        let refuse = || {
            let unfinished = self.unfinished(id)?;
            if leftover == Leftover::Refuse && !unfinished.is_empty() {
                bail!("the task has {unfinished}");
            }
            anyhow::Ok(())
        };
        refuse()?;
        let sessions: Vec<SessionId> = {
            let sessions = lock(&self.sessions);
            let part = sessions.all.iter().filter(|(_, session)| session.task == id);
            part.map(|(id, _)| *id).collect()
        };
        let mut programs = Vec::new();
        for session in sessions {
            programs.extend(self.forget(session)?);
        }
        self.debuggers.forget(id);
        if task.worktree.is_none() {
            // Nothing has to wait until they have ended.
            std::thread::spawn(move || end(&programs));
            return Ok(());
        }
        end(&programs);
        if let Some(worktree) = &task.worktree {
            self.languages.end_in(&real(&worktree.path));
        }
        if leftover != Leftover::Keep {
            // An agent can have worked until it ended.
            refuse()?;
            self.remove_worktree(&task)?;
        }
        lock(&self.sessions).tasks.remove(&id);
        self.save();
        self.publish();
        Ok(())
    }

    /// The task's folder, and a file in it.
    fn file_of(&self, task: TaskId, path: &str) -> Result<(PathBuf, PathBuf)> {
        let inside = |part| matches!(part, Component::Normal(_));
        if path.is_empty() || !Path::new(path).components().all(inside) {
            bail!("{path:?} is not a file of the task");
        }
        let task = self.task(task)?;
        let folder = real(task.worktree.as_ref().map_or(&task.project, |tree| &tree.path));
        let file = folder.join(path);
        Ok((folder, file))
    }

    pub fn help(&self, id: TaskId, path: &str, trusted: bool) -> Result<Help> {
        let (folder, file) = self.file_of(id, path)?;
        // Whoever cannot push to the project has written the code.
        let ours = self.task(id)?.merge.is_none_or(|merge| merge.branch.is_some());
        let (chosen, environment) = (self.chosen_servers(), self.environment());
        let help = self.languages.help(&folder, &file, ours || trusted, &chosen, environment)?;
        if matches!(help, Help::Ready { .. }) {
            // A server that has just started has nothing to compare with yet.
            self.files_changed(id)?;
        }
        Ok(help)
    }

    /// Finds out what agents and others have changed, only while it matters to
    /// a language server. This takes the place of watching every folder.
    pub fn files_changed(&self, id: TaskId) -> Result<()> {
        let task = self.task(id)?;
        let folder = real(task.worktree.as_ref().map_or(&task.project, |tree| &tree.path));
        if self.languages.run_in(&folder) {
            // Without git a server only learns of files that the user opens.
            let git = Git { dir: &folder, environment: self.environment() };
            let files = git.files().unwrap_or_default();
            self.languages.look_again(&folder, &files);
        }
        Ok(())
    }

    pub fn open_document(
        &self,
        task: TaskId,
        path: &str,
        client: u64,
        text: &str,
        tell: Tell,
    ) -> Result<()> {
        let (folder, file) = self.file_of(task, path)?;
        let ending = file.extension().and_then(|ending| ending.to_str()).unwrap_or_default();
        let ending = ending.to_lowercase();
        let mut languages = self.paths.extensions().into_iter().flat_map(|found| found.languages);
        let id =
            languages.find(|language| language.endings.contains(&ending)).map(|found| found.id);
        let server = self.chosen_servers().remove(&ending);
        let of = language::Of { id: id.as_deref(), server: server.as_deref() };
        self.languages.open(&folder, &file, of, client, text, tell)
    }

    pub fn change_document(
        &self,
        task: TaskId,
        path: &str,
        client: u64,
        edits: &[DocumentEdit],
    ) -> Result<()> {
        let (folder, file) = self.file_of(task, path)?;
        self.languages.change(&folder, &file, client, edits)
    }

    pub fn saved_document(&self, task: TaskId, path: &str, client: u64) -> Result<()> {
        let (folder, file) = self.file_of(task, path)?;
        self.languages.saved(&folder, &file, client)
    }

    pub fn close_document(&self, task: TaskId, path: &str, client: u64) -> Result<()> {
        let (folder, file) = self.file_of(task, path)?;
        self.languages.close(&folder, &file, client)
    }

    pub fn ask_language(
        &self,
        task: TaskId,
        path: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let (folder, file) = self.file_of(task, path)?;
        self.languages.ask(&folder, &file, method, params)
    }

    pub fn set_breakpoints(&self, id: TaskId, path: &str, mut lines: Vec<u32>) -> Result<()> {
        let (_, file) = self.file_of(id, path)?;
        lines.sort_unstable();
        lines.dedup();
        self.debuggers.set_breakpoints(id, &file, lines.clone());
        self.change_task(id, |task| {
            task.breakpoints.remove(path);
            if !lines.is_empty() {
                task.breakpoints.insert(path.to_owned(), lines);
            }
        })
    }

    pub fn debug(self: &Arc<Self>, id: TaskId, path: String, arguments: Vec<String>) -> Result<()> {
        let (folder, file) = self.file_of(id, &path)?;
        let lines = self.task(id)?.breakpoints;
        let breakpoints = lines.into_iter().map(|(path, lines)| (folder.join(path), lines));
        let launch = debug::Launch {
            task: id,
            path,
            breakpoints: breakpoints.collect(),
            folder,
            file,
            arguments,
            chosen: &self.settings.debuggers,
            environment: self.environment(),
            scratch: self.paths.state.join("debug").join(id.to_string()),
        };
        let this = Arc::downgrade(self);
        let changed = move || {
            if let Some(this) = this.upgrade() {
                this.clients.overview_changed();
            }
        };
        self.debuggers.start(&launch, Arc::new(changed))
    }

    pub fn open_project(&self, path: &Path) -> Result<()> {
        if !path.is_absolute() || !path.is_dir() {
            bail!("{} is not a directory", path.display());
        }
        lock(&self.sessions).open_project(project_of(&real(path)));
        self.save();
        self.publish();
        Ok(())
    }

    pub fn ignored(&self, project: &Path) -> Result<Vec<String>> {
        Git { dir: &project_of(&real(project)), environment: self.environment() }.ignored()
    }

    /// Sets which ignored files the project's new tasks get a copy of.
    pub fn set_copies(&self, project: &Path, files: Vec<String>) -> Result<()> {
        let path = project_of(&real(project));
        let git = Git { dir: &path, environment: self.environment() };
        let ignored = git.only_ignored(&files)?;
        for file in &files {
            let inside = |part| matches!(part, Component::Normal(_));
            if !Path::new(file).components().all(inside) || !ignored.contains(file) {
                bail!("{file} is not a file in the project that git ignores");
            }
        }
        self.open_project(&path)?;
        {
            let mut sessions = lock(&self.sessions);
            if let Some(project) = sessions.projects.iter_mut().find(|p| p.path == path) {
                project.copies = files;
            }
        }
        self.save();
        self.publish();
        Ok(())
    }

    /// Not for a merge request: the code of others could read the copies.
    pub fn copy_ignored(&self, git: &Git, worktree: &Worktree) {
        let copies = {
            let sessions = lock(&self.sessions);
            let project = sessions.projects.iter().find(|project| project.path == git.dir);
            project.map(|project| project.copies.clone()).unwrap_or_default()
        };
        let left = git.copy_ignored(&worktree.path, &copies);
        if left > 0 {
            crate::log(format_args!("a new task did not get {left} of its project's copies"));
        }
    }

    pub fn close_project(&self, path: &Path) -> Result<()> {
        let path = real(path);
        {
            let mut sessions = lock(&self.sessions);
            if sessions.tasks.values().any(|task| task.project == path) {
                bail!("close the project's tasks first");
            }
            sessions.projects.retain(|project| project.path != path);
        }
        self.save();
        self.publish();
        Ok(())
    }

    /// Ends every program, but keeps the sessions for the next start.
    pub fn stop(&self) {
        if self.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        self.save();
        self.languages.end_all();
        self.debuggers.end_all();
        let programs: Vec<Program> = {
            let sessions = lock(&self.sessions);
            let live = sessions.all.values().filter(|session| session.ended.is_none());
            live.filter_map(|session| session.program.clone()).collect()
        };
        end(&programs);
    }

    pub fn save(&self) {
        let _saving = lock(&self.saving);
        let saved = {
            let sessions = lock(&self.sessions);
            let save = |(id, session): (&SessionId, &Session)| SavedSession {
                id: *id,
                spec: session.spec.clone(),
                size: session.size,
                conversation: session.conversation.clone(),
                ended: session
                    .ended
                    .as_ref()
                    .is_some_and(|ended| ended.earlier || ended.at.elapsed() >= ENDING_IS_FINAL),
                depth: session.depth,
            };
            Saved {
                last_id: sessions.last_id,
                sessions: sessions.all.iter().map(save).collect(),
                projects: sessions.projects.clone(),
                last_task: sessions.last_task,
                last_message: sessions.last_message,
                held: sessions.held.clone(),
                tasks: sessions.tasks.values().cloned().collect(),
            }
        };
        if let Err(error) = store::save(&self.paths.sessions(), &saved) {
            crate::log(format_args!("could not save the sessions: {error:#}"));
        }
    }
}

impl Sessions {
    /// The task a new session belongs to, which is a new one if it names none.
    fn task_for(&mut self, spec: &SessionSpec) -> TaskId {
        if let Some(task) = spec.task.filter(|task| self.tasks.contains_key(task)) {
            return task;
        }
        let project = project_of(&spec.cwd);
        self.open_project(project.clone());
        self.last_task += 1;
        let id = self.last_task;
        let task = TaskInfo {
            id,
            project,
            name: None,
            worktree: None,
            review: Review::default(),
            issue: None,
            merge: None,
            breakpoints: BTreeMap::new(),
        };
        self.tasks.insert(id, task);
        id
    }

    fn open_project(&mut self, path: PathBuf) {
        if self.projects.iter().all(|project| project.path != path) {
            self.projects.push(Project::at(path));
        }
    }

    /// A task ends with its last session, unless it has files of its own.
    fn remove(&mut self, id: SessionId) -> Option<Session> {
        let session = self.all.remove(&id)?;
        let own = |task: &TaskInfo| task.worktree.is_some();
        if self.all.values().all(|other| other.task != session.task)
            && !self.tasks.get(&session.task).is_some_and(own)
        {
            self.tasks.remove(&session.task);
        }
        Some(session)
    }
}

impl Saved {
    /// Older versions kept folders as they were given.
    fn without_links(mut self) -> Self {
        let mut projects: Vec<Project> = Vec::new();
        for mut project in std::mem::take(&mut self.projects) {
            project.path = real(&project.path);
            match projects.iter_mut().find(|other| other.path == project.path) {
                Some(same) => {
                    if same.copies.is_empty() {
                        same.copies = project.copies;
                    }
                    same.chain_limit = same.chain_limit.or(project.chain_limit);
                }
                None => projects.push(project),
            }
        }
        self.projects = projects;
        for task in &mut self.tasks {
            task.project = real(&task.project);
            if let Some(worktree) = &mut task.worktree {
                worktree.path = real(&worktree.path);
            }
        }
        for session in &mut self.sessions {
            session.spec.cwd = real(&session.spec.cwd);
        }
        self
    }
}

/// A folder without links, so that it has one name however it was reached. It is
/// written as it comes back from a language server's address.
pub fn real(folder: &Path) -> PathBuf {
    let path = folder.canonicalize().unwrap_or_else(|_| folder.to_owned());
    uri_file(&file_uri(&path)).unwrap_or(path)
}

/// The same directory in the task's worktree, if it has one.
fn in_folder_of(task: &TaskInfo, directory: &Path) -> PathBuf {
    let Some(worktree) = &task.worktree else { return directory.to_owned() };
    if directory.starts_with(&worktree.path) {
        return directory.to_owned();
    }
    match directory.strip_prefix(&task.project) {
        // It can be one that is not in the repository.
        Ok(inside) => Some(worktree.path.join(inside)).filter(|path| path.is_dir()),
        Err(_) => return directory.to_owned(),
    }
    .unwrap_or_else(|| worktree.path.clone())
}

/// Whether a key or a paste leaves something in the agent's input that has not
/// been sent. `before` is whether there was something already.
fn leaves_text(before: bool, data: &str) -> bool {
    // Enter, Ctrl+C and Ctrl+U empty it.
    let emptied = data.rfind(['\r', '\u{3}', '\u{15}']);
    let (before, rest) = emptied.map_or((before, data), |at| (false, &data[at + 1..]));
    let pasted = rest.starts_with("\x1b[200~");
    // Other sequences are keys such as arrows, and reports about the mouse.
    before || pasted || (!rest.starts_with('\x1b') && rest.chars().any(|c| !c.is_control()))
}

/// Ends programs and waits for that.
fn end(programs: &[Program]) {
    programs.iter().for_each(Program::hang_up);
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline && programs.iter().any(Program::is_alive) {
        std::thread::sleep(Duration::from_millis(20));
    }
    programs.iter().for_each(Program::kill);
}

/// The repository that a directory is in, or the directory itself.
pub fn project_of(directory: &Path) -> PathBuf {
    let repository = directory.ancestors().find(|path| path.join(".git").exists());
    repository.unwrap_or(directory).to_owned()
}

impl Program {
    fn hang_up(&self) {
        match self {
            Self::Terminal(terminal) => terminal.hang_up(),
            Self::Acp(acp) => acp.hang_up(),
        }
    }

    fn kill(&self) {
        match self {
            Self::Terminal(terminal) => terminal.kill(),
            Self::Acp(acp) => acp.kill(),
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Terminal(terminal) => terminal.is_alive(),
            Self::Acp(acp) => acp.is_alive(),
        }
    }
}

/// The agent that has the terminal now, such as one started by hand in a shell.
fn look_up(terminal: &Terminal, known: Option<Foreground>) -> Option<Foreground> {
    let pid = terminal.foreground()?;
    let known = known.filter(|known| known.pid == pid);
    if let Some(known) = known.filter(|known| known.since.elapsed() > PROCESS_SETTLES) {
        return Some(known);
    }
    let since = known.map_or_else(Instant::now, |known| known.since);
    let command = platform::command_line(pid).unwrap_or_default();
    let agent = agents::identify(&command);
    let unattended = agent.is_some() && agents::starts_unattended(&command);
    Some(Foreground { pid, since, agent, unattended })
}

pub fn find_program(name: &str, environment: &Environment, cwd: &Path) -> Result<String> {
    let path = environment.iter().find(|(name, _)| name.eq_ignore_ascii_case("PATH"));
    let found = which::which_in(name, path.map(|(_, value)| value), cwd)
        .ok()
        .with_context(|| format!("{name} was not found"))?;
    Ok(found.to_str().context("the program's path is not valid text")?.to_owned())
}

fn check_size(size: TerminalSize) -> Result<()> {
    if !(2..=1000).contains(&size.cols) || !(1..=1000).contains(&size.rows) {
        bail!("{} by {} is not a usable terminal size", size.cols, size.rows);
    }
    Ok(())
}

/// Removes the symbol that agents put first and animate, and anything that
/// could upset where the title is shown.
fn clean_title(raw: &str) -> Option<String> {
    let clean: String = raw.chars().filter(|c| !c.is_control()).take(MAX_TITLE).collect();
    let clean = clean.trim();
    let clean = match clean.split_once(' ') {
        Some((first, rest))
            if first.chars().count() == 1
                && !first.is_ascii()
                && !first.contains(char::is_alphanumeric) =>
        {
            rest.trim()
        }
        _ => clean,
    };
    (!clean.is_empty()).then(|| clean.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_when_the_user_is_typing() {
        assert!(leaves_text(false, "a") && leaves_text(true, "\x1b[A"));
        assert!(leaves_text(false, "\x1b[200~pasted\x1b[201~"));
        assert!(leaves_text(true, "done\rnext"));
        assert!(!leaves_text(true, "\r") && !leaves_text(true, "x\u{3}"));
        assert!(!leaves_text(false, "\x1b[A") && !leaves_text(false, "\x1b[<0;1;1M"));
    }

    #[test]
    fn titles_lose_their_animation() {
        assert_eq!(clean_title("◐ Fix greeting").as_deref(), Some("Fix greeting"));
        assert_eq!(clean_title("~/src \x1b[31mx").as_deref(), Some("~/src [31mx"));
        assert_eq!(clean_title("日 本").as_deref(), Some("日 本"));
        assert_eq!(clean_title("  "), None);
    }
}

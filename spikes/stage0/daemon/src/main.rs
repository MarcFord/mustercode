//! Stage 0 daemon: owns every agent process, so windows can come and go.

mod acp;
mod terminal;

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
    },
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc::{Sender, channel},
    },
    time::Duration,
};

use acp::Acp;
use anyhow::{Context, Result, bail};
use proto::{FromDaemon, Kind, SessionInfo, State, ToDaemon};
use serde_json::json;
use terminal::Terminal;

/// Set when we are started from inside another agent. Children must not see them.
const HIDDEN_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_CODE_SESSION_ID",
];

enum Agent {
    Terminal(Terminal),
    Acp(Arc<Acp>),
}

struct Session {
    id: u32,
    name: String,
    cwd: String,
    agent: Agent,
    /// Reported state. Used for terminals only.
    state: Mutex<State>,
}

impl Session {
    fn info(&self) -> SessionInfo {
        let (kind, title, state, pid) = match &self.agent {
            Agent::Terminal(t) => {
                let title = t.title.lock().unwrap().clone();
                (Kind::Terminal, title, *self.state.lock().unwrap(), t.pid)
            }
            Agent::Acp(a) => (Kind::Acp, None, a.state(), Some(a.pid)),
        };
        let title = title
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| self.name.clone());
        SessionInfo {
            id: self.id,
            kind,
            title,
            cwd: self.cwd.clone(),
            state,
            pid,
        }
    }

    fn content(&self) -> FromDaemon {
        match &self.agent {
            Agent::Terminal(t) => FromDaemon::Frame {
                id: self.id,
                frame: t.frame(),
            },
            Agent::Acp(a) => FromDaemon::Transcript {
                id: self.id,
                items: a.items(),
            },
        }
    }

    fn take_dirty(&self) -> bool {
        match &self.agent {
            Agent::Terminal(t) => t.dirty.swap(false, Ordering::AcqRel),
            Agent::Acp(a) => a.dirty.swap(false, Ordering::AcqRel),
        }
    }
}

struct Client {
    id: u32,
    sender: Sender<FromDaemon>,
    watching: bool,
    attached: HashSet<u32>,
}

#[derive(Default)]
struct Daemon {
    sessions: Mutex<BTreeMap<u32, Arc<Session>>>,
    clients: Mutex<Vec<Client>>,
    next: AtomicU32,
}

impl Daemon {
    fn session(&self, id: u32) -> Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .context("no such session")
    }

    fn terminal<T>(&self, id: u32, f: impl FnOnce(&Terminal) -> T) -> Result<T> {
        match &self.session(id)?.agent {
            Agent::Terminal(t) => Ok(f(t)),
            Agent::Acp(_) => bail!("not a terminal"),
        }
    }

    fn acp(&self, id: u32) -> Result<Arc<Acp>> {
        match &self.session(id)?.agent {
            Agent::Acp(a) => Ok(a.clone()),
            Agent::Terminal(_) => bail!("not an ACP agent"),
        }
    }

    fn infos(&self) -> Vec<SessionInfo> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| s.info())
            .collect()
    }

    /// Sends changes to clients at most 60 times a second.
    fn publish_loop(&self) {
        let mut last = vec![];
        loop {
            std::thread::sleep(Duration::from_millis(16));
            let sessions: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
            let infos = self.infos();
            let mut clients = self.clients.lock().unwrap();
            if infos != last {
                for client in clients.iter().filter(|c| c.watching) {
                    let _ = client.sender.send(FromDaemon::Sessions(infos.clone()));
                }
                last = infos;
            }
            for session in sessions {
                let wanted = clients.iter().any(|c| c.attached.contains(&session.id));
                if !wanted || !session.take_dirty() {
                    continue;
                }
                let content = session.content();
                clients.retain(|c| {
                    !c.attached.contains(&session.id) || c.sender.send(content.clone()).is_ok()
                });
            }
        }
    }

    fn insert(&self, id: u32, command: &[String], cwd: String, agent: Agent, state: State) {
        let session = Session {
            id,
            name: command.join(" "),
            cwd,
            agent,
            state: Mutex::new(state),
        };
        self.sessions.lock().unwrap().insert(id, Arc::new(session));
    }

    fn new_terminal(
        self: &Arc<Self>,
        command: Vec<String>,
        cwd: String,
        cols: u16,
        rows: u16,
    ) -> Result<u32> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let exe = std::env::current_exe()?.display().to_string();
        let mut full = command.clone();
        // Claude Code tells us its state through hooks. Other programs stay "unknown".
        if command[0].rsplit('/').next() == Some("claude") {
            full.extend(["--settings".into(), claude_hooks(&exe).to_string()]);
        }
        let env = [
            ("MUSTERCODE_SESSION".into(), id.to_string()),
            ("MUSTERCODE_DIR".into(), proto::dir()?.display().to_string()),
        ];
        let this = self.clone();
        let on_exit = move || {
            // The program can end before the session is registered.
            for _ in 0..100 {
                if let Ok(session) = this.session(id) {
                    *session.state.lock().unwrap() = State::Exited;
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let terminal = Terminal::spawn(&full, &cwd, &env, cols, rows, on_exit)?;
        self.insert(id, &command, cwd, Agent::Terminal(terminal), State::Unknown);
        Ok(id)
    }

    fn new_acp(self: &Arc<Self>, command: Vec<String>, cwd: String) -> Result<u32> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let log = private_file(&format!("acp-{id}.log"))?;
        let acp = Acp::spawn(&command, &cwd, log, || {})?;
        self.insert(id, &command, cwd, Agent::Acp(acp), State::Unknown);
        Ok(id)
    }

    fn handle(self: &Arc<Self>, client: u32, message: ToDaemon) -> Result<Option<FromDaemon>> {
        let with_client = |f: &mut dyn FnMut(&mut Client)| {
            self.clients
                .lock()
                .unwrap()
                .iter_mut()
                .filter(|c| c.id == client)
                .for_each(f)
        };
        match message {
            ToDaemon::Watch => {
                with_client(&mut |c| c.watching = true);
                return Ok(Some(FromDaemon::Sessions(self.infos())));
            }
            ToDaemon::NewTerminal {
                command,
                cwd,
                cols,
                rows,
            } => {
                let id = self.new_terminal(command, cwd, cols, rows)?;
                return Ok(Some(FromDaemon::Created { id }));
            }
            ToDaemon::NewAcp { command, cwd } => {
                return Ok(Some(FromDaemon::Created {
                    id: self.new_acp(command, cwd)?,
                }));
            }
            ToDaemon::Attach { id } => {
                let session = self.session(id)?;
                with_client(&mut |c| {
                    c.attached.insert(id);
                });
                return Ok(Some(session.content()));
            }
            ToDaemon::Input { id, data } => self.terminal(id, |t| t.input(&data))??,
            ToDaemon::Resize { id, cols, rows } => {
                self.terminal(id, |t| t.resize(cols.max(2), rows.max(1)))??
            }
            ToDaemon::Scroll { id, delta } => self.terminal(id, |t| t.scroll(delta))?,
            ToDaemon::Prompt { id, text } => self.acp(id)?.prompt(text)?,
            ToDaemon::Permit {
                id,
                request,
                option,
            } => self.acp(id)?.permit(request, option)?,
            ToDaemon::Report { id, state } => *self.session(id)?.state.lock().unwrap() = state,
            ToDaemon::Close { id } => {
                let session = self.session(id)?;
                match &session.agent {
                    Agent::Acp(a) => a.kill(),
                    Agent::Terminal(t) => hang_up(t.pid),
                }
                self.sessions.lock().unwrap().remove(&id);
            }
            ToDaemon::Stop => {
                for session in self.sessions.lock().unwrap().values() {
                    match &session.agent {
                        Agent::Acp(a) => a.kill(),
                        Agent::Terminal(t) => hang_up(t.pid),
                    }
                }
                let _ = fs::remove_file(proto::socket()?);
                std::process::exit(0);
            }
        }
        Ok(None)
    }

    fn serve_client(self: Arc<Self>, stream: UnixStream) -> Result<()> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, receiver) = channel();
        let mut writer = stream.try_clone()?;
        std::thread::spawn(move || {
            for message in receiver {
                if proto::send(&mut writer, &message).is_err() {
                    break;
                }
            }
        });
        let client = Client {
            id,
            sender: sender.clone(),
            watching: false,
            attached: HashSet::new(),
        };
        self.clients.lock().unwrap().push(client);
        let result = proto::receive(stream, |message| {
            match self.handle(id, message) {
                Ok(Some(reply)) => drop(sender.send(reply)),
                Ok(None) => {}
                Err(error) => drop(sender.send(FromDaemon::Error(format!("{error:#}")))),
            }
            true
        });
        self.clients.lock().unwrap().retain(|c| c.id != id);
        result
    }
}

fn hang_up(pid: Option<u32>) {
    if let Some(pid) = pid {
        // The program leads its own process group, so this reaches its children.
        unsafe { libc::kill(-(pid as i32), libc::SIGHUP) };
    }
}

fn claude_hooks(exe: &str) -> serde_json::Value {
    let report = |state: &str| json!([{ "hooks": [{ "type": "command", "command": format!("'{exe}' report {state}") }] }]);
    json!({ "hooks": {
        "SessionStart": report("idle"),
        "UserPromptSubmit": report("working"),
        "PostToolUse": report("working"),
        "PermissionRequest": report("needs-you"),
        "Stop": report("done"),
    }})
}

fn private_file(name: &str) -> Result<File> {
    let path = proto::dir()?.join(name);
    Ok(OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?)
}

fn serve() -> Result<()> {
    let dir = proto::dir()?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let socket = proto::socket()?;
    match UnixStream::connect(&socket) {
        Ok(_) => bail!("already running"),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => fs::remove_file(&socket)?,
        Err(_) => {}
    }
    let listener = UnixListener::bind(&socket)?;
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    let daemon = Arc::new(Daemon::default());
    std::thread::spawn({
        let daemon = daemon.clone();
        move || daemon.publish_loop()
    });
    for stream in listener.incoming() {
        let (daemon, stream) = (daemon.clone(), stream?);
        std::thread::spawn(move || {
            if let Err(error) = daemon.serve_client(stream) {
                eprintln!("client: {error:#}");
            }
        });
    }
    Ok(())
}

/// Sends one message and returns the first reply that `pick` accepts.
fn ask<T>(message: ToDaemon, mut pick: impl FnMut(FromDaemon) -> Option<T>) -> Result<T> {
    let mut stream = UnixStream::connect(proto::socket()?).context("the daemon is not running")?;
    proto::send(&mut stream, &message)?;
    let mut found = None;
    let mut error = None;
    proto::receive(stream, |reply| {
        match reply {
            FromDaemon::Error(e) => error = Some(e),
            other => found = pick(other),
        }
        found.is_none() && error.is_none()
    })?;
    match error {
        Some(error) => bail!(error),
        None => found.context("the daemon closed the connection"),
    }
}

/// Sends a message that has no reply, then waits until it has been handled.
fn tell(message: ToDaemon) -> Result<()> {
    let mut stream = UnixStream::connect(proto::socket()?).context("the daemon is not running")?;
    proto::send(&mut stream, &message)?;
    proto::send(&mut stream, &ToDaemon::Watch)?;
    let mut error = None;
    proto::receive(stream, |reply: FromDaemon| {
        if let FromDaemon::Error(e) = reply {
            error = Some(e);
        }
        false
    })?;
    error.map_or(Ok(()), |e| bail!(e))
}

const USAGE: &str = "usage: stage0-daemon serve | stop | list
       terminal <cwd> <command>... | acp <cwd> <command>...
       read <id> | send <id> <text> | prompt <id> <text> | permit <id> <request> <option>
       scroll <id> <lines> | close <id> | report <state>";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let owned = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let created = |reply| match reply {
        FromDaemon::Created { id } => Some(id),
        _ => None,
    };
    match args.as_slice() {
        ["serve"] => serve()?,
        ["stop"] => drop(tell(ToDaemon::Stop)),
        ["list"] => {
            let sessions = ask(ToDaemon::Watch, |reply| match reply {
                FromDaemon::Sessions(s) => Some(s),
                _ => None,
            })?;
            for s in sessions {
                let pid = s.pid.unwrap_or_default();
                println!(
                    "{}\t{:?}\t{}\tpid {pid}\t{}\t{}",
                    s.id,
                    s.kind,
                    s.state.label(),
                    s.cwd,
                    s.title
                );
            }
        }
        ["terminal", cwd, command @ ..] if !command.is_empty() => {
            let command = owned(command);
            let new = ToDaemon::NewTerminal {
                command,
                cwd: cwd.to_string(),
                cols: 100,
                rows: 30,
            };
            println!("{}", ask(new, created)?);
        }
        ["acp", cwd, command @ ..] if !command.is_empty() => {
            let new = ToDaemon::NewAcp {
                command: owned(command),
                cwd: cwd.to_string(),
            };
            println!("{}", ask(new, created)?);
        }
        ["read", id] => println!(
            "{}",
            ask(ToDaemon::Attach { id: id.parse()? }, |reply| match reply {
                FromDaemon::Frame { frame, .. } => Some(frame.text()),
                FromDaemon::Transcript { items, .. } => Some(format!("{items:#?}")),
                _ => None,
            })?
        ),
        ["send", id, text] => tell(ToDaemon::Input {
            id: id.parse()?,
            data: text.replace("\\r", "\r"),
        })?,
        ["prompt", id, text] => tell(ToDaemon::Prompt {
            id: id.parse()?,
            text: text.to_string(),
        })?,
        ["permit", id, request, option] => tell(ToDaemon::Permit {
            id: id.parse()?,
            request: request.parse()?,
            option: option.to_string(),
        })?,
        ["scroll", id, delta] => tell(ToDaemon::Scroll {
            id: id.parse()?,
            delta: delta.parse()?,
        })?,
        ["close", id] => tell(ToDaemon::Close { id: id.parse()? })?,
        ["report", state] => tell(ToDaemon::Report {
            id: std::env::var("MUSTERCODE_SESSION")?.parse()?,
            state: State::parse(state).context("unknown state")?,
        })?,
        _ => bail!(USAGE),
    }
    Ok(())
}

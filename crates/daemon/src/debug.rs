//! Runs programs under the user's own debuggers, over the Debug Adapter Protocol.
//!
//! Whoever reaches a debugger can run anything as the user. So none of them
//! listens on a port that others could use, except where noted.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{DebugState, DebugStep, Debugging, StackFrame, TaskId, private_dir};
use serde_json::{Value, json};

use crate::{
    environment::Environment,
    language::{Chosen, receive, write},
    lock, platform,
};

const CONNECT_LIMIT: Duration = Duration::from_secs(20);
/// The program is built in this time too.
const LAUNCH_LIMIT: Duration = Duration::from_secs(300);
const ANSWER_LIMIT: Duration = Duration::from_secs(15);
/// The end of what a program wrote is kept.
const MAX_OUTPUT: usize = 256 * 1024;
const MAX_FRAMES: u32 = 50;

/// What a client may ask while a program stands still.
const QUESTIONS: &[&str] = &["scopes", "variables", "evaluate"];

/// How to talk to an adapter.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// It connects to us, and gets our address after its arguments.
    DialsIn,
    /// Over its input and output.
    Pipes,
    /// It waits at an address that we choose, for several connections.
    Listens,
}

struct Known {
    endings: &'static [&'static str],
    way: Way,
    /// Best first.
    commands: &'static [&'static [&'static str]],
    /// What the user can do if there is none.
    advice: &'static str,
}

const KNOWN: &[Known] = &[
    Known {
        endings: &["go"],
        way: Way::DialsIn,
        commands: &[&["dlv", "dap", "--client-addr"]],
        advice: "install Delve (dlv)",
    },
    Known {
        endings: &["py"],
        way: Way::Pipes,
        commands: &[
            &["debugpy-adapter"],
            &["python3", "-m", "debugpy.adapter"],
            &["python", "-m", "debugpy.adapter"],
        ],
        advice: "install debugpy for your Python",
    },
    Known {
        endings: &["js", "mjs", "cjs", "ts", "mts", "cts"],
        way: Way::Listens,
        commands: &[&["js-debug-adapter"], &["js-debug"]],
        advice: "install js-debug-adapter, or name yours under [debuggers] in the settings",
    },
];

pub type Lines = BTreeMap<PathBuf, Vec<u32>>;
/// Tells the clients that there is something new.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// What to run, and how.
pub struct Launch<'a> {
    pub task: TaskId,
    /// The file as the user knows it.
    pub path: String,
    pub folder: PathBuf,
    pub file: PathBuf,
    pub arguments: Vec<String>,
    pub breakpoints: Lines,
    pub chosen: &'a Chosen,
    pub environment: &'a Environment,
    /// A folder for what the debugger needs meanwhile.
    pub scratch: PathBuf,
}

#[derive(Default)]
pub struct Debuggers {
    runs: Mutex<BTreeMap<TaskId, Arc<Run>>>,
}

struct Run {
    path: String,
    /// Of the adapter, and of the group that the program is in.
    pid: u32,
    /// Where another connection can be made.
    address: Option<Address>,
    scratch: PathBuf,
    inner: Mutex<Inner>,
    /// Changes when the adapter has ended.
    ended: Condvar,
    changed: Changed,
}

struct Inner {
    state: DebugState,
    code: Option<i64>,
    /// Goes up whenever the program stops or continues.
    turn: u64,
    /// The thread that stopped.
    thread: Option<u64>,
    /// The first belongs to the adapter. js-debug adds one for each process.
    connections: Vec<Arc<Connection>>,
    breakpoints: Lines,
    output: String,
    written: u64,
    /// The clients know that there is more.
    told: bool,
    gone: bool,
}

struct Connection {
    outgoing: Sender<Value>,
    last_id: AtomicU64,
    waiting: Mutex<HashMap<u64, Sender<Result<Value, String>>>>,
    /// What the adapter can do.
    features: Mutex<Value>,
}

#[derive(Clone)]
enum Address {
    #[cfg(unix)]
    Socket(PathBuf),
    /// Only on Windows, where Node has no private sockets that we can open.
    /// Another user of the computer could connect to it.
    #[cfg_attr(unix, allow(dead_code))]
    Port(u16),
}

type Streams = (Box<dyn Read + Send>, Box<dyn Write + Send>);

impl Address {
    fn new(scratch: &Path) -> Result<Self> {
        #[cfg(unix)]
        return Ok(Self::Socket(scratch.join("socket")));
        #[cfg(not(unix))]
        {
            let _ = scratch;
            // Free again once this is dropped.
            Ok(Self::Port(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port()))
        }
    }

    fn arguments(&self) -> Vec<String> {
        match self {
            #[cfg(unix)]
            Self::Socket(path) => vec![path.to_string_lossy().into_owned()],
            Self::Port(port) => vec![port.to_string(), "127.0.0.1".into()],
        }
    }

    fn connect(&self) -> std::io::Result<Streams> {
        match self {
            #[cfg(unix)]
            Self::Socket(path) => {
                let stream = std::os::unix::net::UnixStream::connect(path)?;
                Ok((Box::new(stream.try_clone()?), Box::new(stream)))
            }
            Self::Port(port) => tcp(TcpStream::connect(("127.0.0.1", *port))?),
        }
    }
}

fn tcp(stream: TcpStream) -> std::io::Result<Streams> {
    let _ = stream.set_nodelay(true);
    Ok((Box::new(stream.try_clone()?), Box::new(stream)))
}

/// What the adapter is told to run.
fn configuration(launch: &Launch, way: Way) -> Value {
    let name = launch.file.file_name().unwrap_or_default().to_string_lossy();
    let folder = launch.file.parent().unwrap_or(&launch.folder);
    match way {
        Way::DialsIn => {
            let test = name.ends_with("_test.go");
            json!({
                "mode": if test { "test" } else { "debug" },
                "program": folder,
                // Tests expect to run in their package.
                "cwd": if test { folder } else { &launch.folder },
                "output": launch.scratch.join("program"),
                "args": launch.arguments,
                // Otherwise the output is lost.
                "outputMode": "remote",
            })
        }
        Way::Pipes => {
            let mut configuration = json!({
                "type": "python",
                "program": launch.file,
                "cwd": launch.folder,
                "console": "internalConsole",
                "args": launch.arguments,
            });
            let python = if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" };
            let own = [".venv", "venv"].map(|name| launch.folder.join(name).join(python));
            if let Some(own) = own.iter().find(|python| python.is_file()) {
                configuration["python"] = json!([own]);
            }
            configuration
        }
        Way::Listens => json!({
            "type": "pwa-node",
            "name": name,
            "program": launch.file,
            "cwd": launch.folder,
            "console": "internalConsole",
            "args": launch.arguments,
            "skipFiles": ["<node_internals>/**"],
        }),
    }
}

impl Debuggers {
    /// Starts a program, and returns once it runs or could not be started.
    pub fn start(&self, launch: &Launch, changed: Changed) -> Result<()> {
        let ending = launch.file.extension().and_then(|ending| ending.to_str()).unwrap_or_default();
        let ending = ending.to_lowercase();
        let known = KNOWN.iter().find(|known| known.endings.contains(&ending.as_str()));
        let known = known.context("Mustercode cannot debug this kind of file yet")?;
        let words = |words: &&[&str]| words.iter().map(|word| (*word).to_owned()).collect();
        let commands: Vec<Vec<String>> = match launch.chosen.get(&ending) {
            Some(own) if !own.is_empty() => vec![own.clone()],
            _ => known.commands.iter().map(words).collect(),
        };
        let path = launch.environment.iter().find(|(name, _)| name.eq_ignore_ascii_case("PATH"));
        let path = path.map(|(_, value)| value);
        let (program, command) = commands
            .iter()
            .find_map(|command| {
                Some((which::which_in_global(&command[0], path).ok()?.next()?, command))
            })
            .with_context(|| format!("no debugger was found: {}", known.advice))?;

        self.forget(launch.task);
        let _ = std::fs::remove_dir_all(&launch.scratch);
        private_dir(&launch.scratch)?;
        let mut arguments = command[1..].to_vec();
        let mut listener = None;
        let mut address = None;
        match known.way {
            Way::DialsIn => {
                let ours = TcpListener::bind(("127.0.0.1", 0))?;
                arguments.push(ours.local_addr()?.to_string());
                listener = Some(ours);
            }
            Way::Listens => {
                let theirs = Address::new(&launch.scratch)?;
                arguments.extend(theirs.arguments());
                address = Some(theirs);
            }
            Way::Pipes => {}
        }
        let mut process = Command::new(program);
        process.args(arguments).current_dir(&launch.folder);
        process.env_clear().envs(launch.environment);
        let pipe = || if known.way == Way::Pipes { Stdio::piped() } else { Stdio::null() };
        process.stdin(pipe()).stdout(pipe()).stderr(Stdio::null());
        platform::own_group(&mut process);
        let mut child = process.spawn().context("could not start the debugger")?;
        let pipes = child.stdout.take().zip(child.stdin.take());

        let run = Arc::new(Run {
            path: launch.path.clone(),
            pid: child.id(),
            address,
            scratch: launch.scratch.clone(),
            inner: Mutex::new(Inner {
                state: DebugState::Starting,
                code: None,
                turn: 0,
                thread: None,
                connections: vec![],
                breakpoints: launch.breakpoints.clone(),
                output: String::new(),
                written: 0,
                told: false,
                gone: false,
            }),
            ended: Condvar::new(),
            changed,
        });
        // Two starts at once: the later one counts.
        if let Some(other) = lock(&self.runs).insert(launch.task, run.clone()) {
            other.kill();
        }
        run.wait_for(child);
        (run.changed)();

        let started = run
            .connect(listener, pipes)
            .and_then(|streams| run.open(streams, "launch", configuration(launch, known.way)));
        if let Err(error) = started {
            let gone = lock(&run.inner).gone;
            run.kill();
            return Err(match known.way {
                // It ends at once if the module is missing.
                Way::Pipes if gone => error.context(format!("no debugger: {}", known.advice)),
                _ => error,
            });
        }
        Ok(())
    }

    fn run(&self, task: TaskId) -> Result<Arc<Run>> {
        lock(&self.runs).get(&task).cloned().context("nothing is being debugged in this task")
    }

    pub fn step(&self, task: TaskId, step: DebugStep) -> Result<()> {
        let run = self.run(task)?;
        if step != DebugStep::Stop {
            return run.step(step);
        }
        if matches!(lock(&run.inner).state, DebugState::Ended { .. }) {
            self.forget(task);
        } else {
            run.end();
        }
        (run.changed)();
        Ok(())
    }

    pub fn ask(&self, task: TaskId, method: &str, params: Value) -> Result<Value> {
        if !QUESTIONS.contains(&method) {
            bail!("{method} is not a question for a debugger");
        }
        self.run(task)?.current()?.request(method, params, ANSWER_LIMIT)
    }

    /// What the program wrote after a place, and the place where that ends.
    pub fn output(&self, task: TaskId, from: u64) -> Result<(String, u64)> {
        let run = self.run(task)?;
        let mut inner = lock(&run.inner);
        inner.told = false;
        let first = inner.written - inner.output.len() as u64;
        let mut start = from.clamp(first, inner.written).saturating_sub(first) as usize;
        while !inner.output.is_char_boundary(start) {
            start += 1;
        }
        Ok((inner.output[start..].to_owned(), inner.written))
    }

    /// The lines of one file, from 1.
    pub fn set_breakpoints(&self, task: TaskId, file: &Path, lines: Vec<u32>) {
        let Ok(run) = self.run(task) else { return };
        let connections = {
            let mut inner = lock(&run.inner);
            inner.breakpoints.insert(file.to_owned(), lines.clone());
            inner.connections.clone()
        };
        for connection in connections {
            connection.send("setBreakpoints", breakpoints(file, &lines));
        }
    }

    pub fn all(&self) -> Vec<Debugging> {
        let runs = lock(&self.runs);
        let info = |(task, run): (&TaskId, &Arc<Run>)| {
            let inner = lock(&run.inner);
            Debugging {
                task: *task,
                path: run.path.clone(),
                state: inner.state.clone(),
                written: inner.written,
            }
        };
        runs.iter().map(info).collect()
    }

    /// Ends what runs for a task, and waits until its folder is free.
    pub fn forget(&self, task: TaskId) {
        if let Some(run) = self.leave(task) {
            run.wait(Duration::from_secs(4));
        }
    }

    /// The same without waiting.
    fn leave(&self, task: TaskId) -> Option<Arc<Run>> {
        let run = lock(&self.runs).remove(&task);
        run.inspect(|run| run.end())
    }

    /// Ends what runs for tasks that are gone.
    pub fn keep(&self, there: impl Fn(TaskId) -> bool) {
        let gone: Vec<_> = lock(&self.runs).keys().copied().filter(|id| !there(*id)).collect();
        for task in gone {
            self.leave(task);
        }
    }

    pub fn end_all(&self) {
        let runs: Vec<_> = lock(&self.runs).values().cloned().collect();
        for run in runs {
            run.kill();
            run.wait(Duration::from_secs(1));
        }
    }
}

fn breakpoints(file: &Path, lines: &[u32]) -> Value {
    let points: Vec<_> = lines.iter().map(|line| json!({ "line": line })).collect();
    json!({ "source": { "path": file }, "breakpoints": points })
}

impl Run {
    fn wait_for(self: &Arc<Self>, mut child: Child) {
        let this = self.clone();
        std::thread::spawn(move || {
            let _ = child.wait();
            // Whatever is left of its group.
            platform::kill(this.pid);
            let connections = {
                let mut inner = lock(&this.inner);
                inner.gone = true;
                inner.state = DebugState::Ended { code: inner.code };
                std::mem::take(&mut inner.connections)
            };
            for connection in connections {
                lock(&connection.waiting).clear();
            }
            let _ = std::fs::remove_dir_all(&this.scratch);
            this.ended.notify_all();
            (this.changed)();
        });
    }

    fn wait(&self, limit: Duration) {
        drop(self.ended.wait_timeout_while(lock(&self.inner), limit, |inner| !inner.gone));
    }

    /// Whether it was still there.
    fn kill(&self) {
        if !lock(&self.inner).gone {
            platform::kill(self.pid);
        }
    }

    /// Asks the debugger to end the program, and makes sure that it does.
    fn end(self: &Arc<Self>) {
        let this = self.clone();
        std::thread::spawn(move || {
            let connections = lock(&this.inner).connections.clone();
            // The program's own connection comes before that of the adapter.
            for connection in connections.iter().rev() {
                let params = json!({ "terminateDebuggee": true });
                let _ = connection.request("disconnect", params, Duration::from_secs(2));
            }
            this.wait(Duration::from_millis(500));
            this.kill();
        });
    }

    fn connect(
        &self,
        listener: Option<TcpListener>,
        pipes: Option<(std::process::ChildStdout, std::process::ChildStdin)>,
    ) -> Result<Streams> {
        if let Some((from, to)) = pipes {
            return Ok((Box::new(from), Box::new(to)));
        }
        if let Some(listener) = &listener {
            listener.set_nonblocking(true)?;
        }
        let started = Instant::now();
        loop {
            let streams = match (&listener, &self.address) {
                (Some(listener), _) => listener.accept().and_then(|(stream, _)| {
                    stream.set_nonblocking(false)?;
                    tcp(stream)
                }),
                (None, Some(address)) => address.connect(),
                (None, None) => bail!("the debugger cannot be reached"),
            };
            if let Ok(streams) = streams {
                return Ok(streams);
            }
            if lock(&self.inner).gone {
                bail!("the debugger ended at once");
            }
            if started.elapsed() > CONNECT_LIMIT {
                bail!("the debugger did not answer");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Talks to the adapter until the program runs.
    fn open(self: &Arc<Self>, (from, to): Streams, how: &str, configuration: Value) -> Result<()> {
        let (outgoing, messages) = mpsc::channel();
        let connection = Arc::new(Connection {
            outgoing,
            last_id: AtomicU64::new(0),
            waiting: Mutex::default(),
            features: Mutex::default(),
        });
        std::thread::spawn(move || write(to, &messages));
        {
            let mut inner = lock(&self.inner);
            if inner.gone {
                bail!("the debugger has ended");
            }
            inner.connections.push(connection.clone());
        }
        std::thread::spawn({
            let (this, connection) = (self.clone(), connection.clone());
            move || {
                let mut from = BufReader::new(from);
                while let Ok(Some(message)) = receive(&mut from) {
                    this.handle(&connection, message);
                }
                this.closed(&connection);
            }
        });
        let greeting = json!({
            "clientID": "mustercode", "adapterID": "mustercode", "pathFormat": "path",
            "linesStartAt1": true, "columnsStartAt1": true, "supportsVariableType": true,
            "supportsStartDebuggingRequest": true,
        });
        let features = connection.request("initialize", greeting, CONNECT_LIMIT)?;
        *lock(&connection.features) = features;
        connection.request(how, configuration, LAUNCH_LIMIT)?;
        let mut inner = lock(&self.inner);
        if inner.state == DebugState::Starting {
            inner.state = DebugState::Running;
            drop(inner);
            (self.changed)();
        }
        Ok(())
    }

    /// Without its last connection the adapter has nothing left to do.
    fn closed(self: &Arc<Self>, connection: &Arc<Connection>) {
        lock(&connection.waiting).clear();
        let mut inner = lock(&self.inner);
        inner.connections.retain(|other| !Arc::ptr_eq(other, connection));
        if inner.connections.is_empty() && !inner.gone {
            drop(inner);
            let this = self.clone();
            std::thread::spawn(move || {
                this.wait(Duration::from_millis(500));
                this.kill();
            });
        }
    }

    fn handle(self: &Arc<Self>, connection: &Arc<Connection>, mut message: Value) {
        match message["type"].as_str() {
            Some("response") => {
                let id = message["request_seq"].as_u64().unwrap_or_default();
                let Some(waiting) = lock(&connection.waiting).remove(&id) else { return };
                let answer = if message["success"] == true {
                    Ok(message["body"].take())
                } else {
                    let more = message["body"]["error"]["format"].as_str();
                    let short = message["message"].as_str();
                    Err(more.or(short).unwrap_or("the debugger refused").to_owned())
                };
                let _ = waiting.send(answer);
            }
            Some("event") => {
                let body = message["body"].take();
                self.event(connection, message["event"].as_str().unwrap_or_default(), body);
            }
            Some("request") => {
                // js-debug wants a connection of its own for each process.
                let starts = message["command"] == "startDebugging" && self.address.is_some();
                let _ = connection.outgoing.send(json!({
                    "seq": connection.next(), "type": "response", "success": starts,
                    "request_seq": message["seq"], "command": message["command"],
                }));
                if starts {
                    let mut arguments = message["arguments"].take();
                    let this = self.clone();
                    std::thread::spawn(move || {
                        let how = arguments["request"].as_str().unwrap_or("launch").to_owned();
                        let configuration = arguments["configuration"].take();
                        if let Ok(streams) = this.connect(None, None) {
                            let _ = this.open(streams, &how, configuration);
                        }
                    });
                }
            }
            _ => {}
        }
    }

    fn event(self: &Arc<Self>, connection: &Arc<Connection>, event: &str, body: Value) {
        match event {
            "initialized" => {
                let (this, connection) = (self.clone(), connection.clone());
                // It waits for answers, which this thread reads.
                std::thread::spawn(move || this.configure(&connection));
            }
            "stopped" => {
                let turn = {
                    let mut inner = lock(&self.inner);
                    inner.turn += 1;
                    inner.thread = body["threadId"].as_u64();
                    // Questions go to the one that stopped.
                    let at = inner.connections.iter().position(|c| Arc::ptr_eq(c, connection));
                    if let Some(at) = at {
                        let stopped = inner.connections.remove(at);
                        inner.connections.push(stopped);
                    }
                    inner.turn
                };
                let (this, connection) = (self.clone(), connection.clone());
                std::thread::spawn(move || this.stopped(&connection, turn, &body));
            }
            "continued" => self.runs_since(None),
            "output" => {
                if body["category"] != "telemetry"
                    && let Some(text) = body["output"].as_str()
                {
                    self.write(text);
                }
            }
            "exited" => lock(&self.inner).code = body["exitCode"].as_i64(),
            "terminated" => {
                let last = lock(&self.inner).connections.len() <= 1;
                // js-debug says it for each process, and then for itself.
                if last || self.address.is_none() {
                    self.end();
                } else {
                    connection.send("disconnect", json!({}));
                }
            }
            _ => {}
        }
    }

    fn configure(&self, connection: &Connection) {
        let files = lock(&self.inner).breakpoints.clone();
        for (file, lines) in files.iter().filter(|(_, lines)| !lines.is_empty()) {
            connection.send("setBreakpoints", breakpoints(file, lines));
        }
        let features = lock(&connection.features).clone();
        let filters = features["exceptionBreakpointFilters"].as_array();
        let usual = filters.into_iter().flatten().filter(|filter| filter["default"] == true);
        let usual: Vec<_> = usual.map(|filter| filter["filter"].clone()).collect();
        connection.send("setExceptionBreakpoints", json!({ "filters": usual }));
        if features["supportsConfigurationDoneRequest"] == true {
            connection.send("configurationDone", json!({}));
        }
    }

    fn stopped(&self, connection: &Connection, turn: u64, body: &Value) {
        let threads = |answer: Value| answer["threads"][0]["id"].as_u64();
        let thread = body["threadId"].as_u64().or_else(|| {
            connection.request("threads", json!({}), ANSWER_LIMIT).ok().and_then(threads)
        });
        let params = json!({ "threadId": thread, "startFrame": 0, "levels": MAX_FRAMES });
        let answer = connection.request("stackTrace", params, ANSWER_LIMIT).unwrap_or_default();
        let frames = answer["stackFrames"].as_array().into_iter().flatten().map(|frame| {
            // A source without a file has a number instead.
            let source = &frame["source"];
            let own = source["sourceReference"].as_u64().unwrap_or(0) == 0;
            StackFrame {
                id: frame["id"].as_u64().unwrap_or_default(),
                name: frame["name"].as_str().unwrap_or_default().to_owned(),
                file: source["path"].as_str().filter(|_| own).map(PathBuf::from),
                line: frame["line"].as_u64().unwrap_or_default() as u32,
            }
        });
        let frames = frames.take(MAX_FRAMES as usize).collect();
        let more = body["text"].as_str().or(body["description"].as_str());
        let reason = body["reason"].as_str().unwrap_or("stopped");
        // Exceptions say what they are about.
        let reason = match more.filter(|_| reason == "exception") {
            Some(more) => format!("{reason}: {more}"),
            None => reason.to_owned(),
        };
        {
            let mut inner = lock(&self.inner);
            if inner.turn != turn || inner.gone {
                return;
            }
            inner.thread = thread;
            inner.state = DebugState::Stopped { reason, frames };
        }
        (self.changed)();
    }

    /// The program continued, unless it stopped again after that turn.
    fn runs_since(&self, turn: Option<u64>) {
        {
            let mut inner = lock(&self.inner);
            let stopped = matches!(inner.state, DebugState::Stopped { .. });
            if inner.gone || !stopped || turn.is_some_and(|turn| turn != inner.turn) {
                return;
            }
            inner.turn += 1;
            inner.state = DebugState::Running;
        }
        (self.changed)();
    }

    fn write(&self, text: &str) {
        let tell = {
            let mut inner = lock(&self.inner);
            inner.output.push_str(text);
            inner.written += text.len() as u64;
            // Not each time, because it moves all of the rest.
            if inner.output.len() > MAX_OUTPUT * 2 {
                let mut cut = inner.output.len() - MAX_OUTPUT;
                while !inner.output.is_char_boundary(cut) {
                    cut += 1;
                }
                inner.output.drain(..cut);
            }
            !std::mem::replace(&mut inner.told, true)
        };
        if tell {
            (self.changed)();
        }
    }

    /// The connection to the program that stopped last, or was added last.
    fn current(&self) -> Result<Arc<Connection>> {
        lock(&self.inner).connections.last().cloned().context("the program has ended")
    }

    fn step(&self, step: DebugStep) -> Result<()> {
        let connection = self.current()?;
        let (turn, thread, stopped) = {
            let inner = lock(&self.inner);
            let stopped = matches!(inner.state, DebugState::Stopped { .. });
            (inner.turn, inner.thread, stopped)
        };
        let command = match step {
            DebugStep::Continue => "continue",
            DebugStep::Over => "next",
            DebugStep::Into => "stepIn",
            DebugStep::Out => "stepOut",
            DebugStep::Pause | DebugStep::Stop => {
                let answer = connection.request("threads", json!({}), ANSWER_LIMIT)?;
                let thread = answer["threads"][0]["id"].clone();
                connection.request("pause", json!({ "threadId": thread }), ANSWER_LIMIT)?;
                return Ok(());
            }
        };
        if !stopped {
            bail!("the program is running");
        }
        connection.request(command, json!({ "threadId": thread }), ANSWER_LIMIT)?;
        self.runs_since(Some(turn));
        Ok(())
    }
}

impl Connection {
    fn next(&self) -> u64 {
        self.last_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Without waiting for the answer.
    fn send(&self, command: &str, arguments: Value) {
        self.send_as(self.next(), command, arguments);
    }

    fn send_as(&self, id: u64, command: &str, arguments: Value) {
        let _ = self.outgoing.send(json!({
            "seq": id, "type": "request", "command": command, "arguments": arguments,
        }));
    }

    fn request(&self, command: &str, arguments: Value, limit: Duration) -> Result<Value> {
        let id = self.next();
        let (sender, answer) = mpsc::channel();
        lock(&self.waiting).insert(id, sender);
        self.send_as(id, command, arguments);
        match answer.recv_timeout(limit) {
            Ok(answer) => answer.map_err(anyhow::Error::msg),
            Err(RecvTimeoutError::Disconnected) => bail!("the debugger has ended"),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.waiting).remove(&id);
                bail!("the debugger gave no answer in time")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a program with a debugger that is installed: stops at a line, looks
    /// at `total` there, steps, and goes on to the end.
    fn try_out(name: &str, text: &str, line: u32, command: Option<&str>) {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        std::fs::write(folder.join("go.mod"), "module example.com/x\n\ngo 1.21\n").unwrap();
        let file = folder.join(name);
        std::fs::write(&file, text).unwrap();
        let mut chosen = Chosen::new();
        if let Some(command) = command {
            let ending = file.extension().unwrap().to_str().unwrap().to_owned();
            chosen.insert(ending, command.split(' ').map(str::to_owned).collect());
        }
        let environment: Environment = std::env::vars().collect();
        let debuggers = Arc::new(Debuggers::default());
        let launch = Launch {
            task: 1,
            path: name.into(),
            folder: folder.clone(),
            file: file.clone(),
            arguments: vec!["seven".into()],
            breakpoints: Lines::from([(file.clone(), vec![line])]),
            chosen: &chosen,
            environment: &environment,
            scratch: folder.join("scratch"),
        };
        let started = Instant::now();
        debuggers.start(&launch, Arc::new(|| {})).unwrap();
        println!("{name}: runs after {:?}", started.elapsed());
        let until = |what: &str, right: &dyn Fn(&DebugState) -> bool| {
            let started = Instant::now();
            loop {
                let state = debuggers.all().remove(0).state;
                if right(&state) {
                    return state;
                }
                assert!(started.elapsed() < Duration::from_secs(20), "no {what}: {state:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let at = |line: u32| move |state: &DebugState| matches!(state, DebugState::Stopped { frames, .. } if frames[0].line == line);
        let state = until("stop", &at(line));
        println!("{name}: stopped after {:?}", started.elapsed());
        let DebugState::Stopped { frames, .. } = state else { unreachable!() };
        assert_eq!(frames[0].file.as_deref(), Some(&*file));
        let params = json!({ "expression": "total", "frameId": frames[0].id, "context": "watch" });
        assert_eq!(debuggers.ask(1, "evaluate", params).unwrap()["result"], "3");
        let scopes = debuggers.ask(1, "scopes", json!({ "frameId": frames[0].id })).unwrap();
        let params = json!({ "variablesReference": scopes["scopes"][0]["variablesReference"] });
        let variables = debuggers.ask(1, "variables", params).unwrap();
        assert!(variables.to_string().contains("total"), "{variables}");
        debuggers.step(1, DebugStep::Over).unwrap();
        until("step", &at(line + 1));
        debuggers.step(1, DebugStep::Continue).unwrap();
        let state = until("end", &|state| matches!(state, DebugState::Ended { .. }));
        println!("{name}: {state:?} after {:?}", started.elapsed());
        let (output, end) = debuggers.output(1, 0).unwrap();
        assert!(output.contains("seven 3"), "{output:?}");
        assert_eq!(debuggers.output(1, end).unwrap(), (String::new(), end));
        assert!(!folder.join("scratch").exists());
    }

    const GO: &str = "package main\n\nimport (\n\t\"fmt\"\n\t\"os\"\n)\n\nfunc main() {\n\
        \ttotal := 1 + 2\n\tname := os.Args[1]\n\tfmt.Println(name, total)\n}\n";

    #[test]
    #[ignore = "needs dlv"]
    fn debugs_go() {
        try_out("main.go", GO, 10, None);
    }

    #[test]
    #[ignore = "needs debugpy, named by DEBUGPY"]
    fn debugs_python() {
        let text = "import sys\ntotal = 1 + 2\nname = sys.argv[1]\nprint(name, total)\n";
        try_out("main.py", text, 3, std::env::var("DEBUGPY").ok().as_deref());
    }

    #[test]
    #[ignore = "needs js-debug, named by JS_DEBUG"]
    fn debugs_typescript() {
        let text = "const total: number = 1 + 2;\nconst name = process.argv[2];\n\
            console.log(name, total);\n";
        try_out("main.ts", text, 2, std::env::var("JS_DEBUG").ok().as_deref());
    }
}

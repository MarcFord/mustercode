//! Runs the real program: a daemon in its own directory for each test, and
//! the command line tool to control it.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use mustercode_protocol::{
    About, Against, Call, Changes, CheckState, Comment, Content, DIR_VARIABLE, DebugState,
    DebugStep, DocumentEdit, Event, Help, Kind, Leftover, Listener, Overview, PROTOCOL, Request,
    Response, Review, SESSION_VARIABLE, ServerMessage, SessionInfo, Standing, State, connect,
    receive, send,
};

const PATIENCE: Duration = Duration::from_secs(20);

struct Daemon {
    dir: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.command(&["daemon", "stop"]).output();
    }
}

/// Like `Command::output`, but a command that hangs fails the test.
fn finish(mut command: Command, arguments: &[&str]) -> Output {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let id = child.id();
    let (sender, receiver) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        let read = |mut from: Box<dyn std::io::Read>| {
            let mut bytes = Vec::new();
            from.read_to_end(&mut bytes).unwrap();
            bytes
        };
        let (stdout, stderr) = (read(Box::new(stdout)), read(Box::new(stderr)));
        let _ = sender.send(Output { status: child.wait().unwrap(), stdout, stderr });
    });
    receiver.recv_timeout(PATIENCE).unwrap_or_else(|_| {
        let _ = match cfg!(windows) {
            true => Command::new("taskkill").args(["/F", "/PID", &id.to_string()]).output(),
            false => Command::new("kill").arg(id.to_string()).output(),
        };
        panic!("{arguments:?} did not finish")
    })
}

fn text(output: &[u8]) -> String {
    String::from_utf8_lossy(output).trim().to_owned()
}

impl Daemon {
    /// Tests must not show notifications. This writes them to a file instead.
    fn quiet(self) -> Self {
        let settings = match cfg!(windows) {
            true => "notifications = false".to_owned(),
            false => {
                let script = r#"printf '%s|%s\n' "$1" "$2" >> "$0""#;
                let told = self.path().join("told");
                format!("notify_command = {:?}", ["sh", "-c", script, told.to_str().unwrap()])
            }
        };
        std::fs::write(self.path().join("config.toml"), settings).unwrap();
        self
    }

    fn client(&self) -> mustercode_protocol::Stream {
        let mut stream = connect(&self.path().join("daemon.sock")).unwrap();
        self.ask(&mut stream, Request::Hello { protocol: PROTOCOL, session: None });
        stream
    }

    /// Sends a request and returns its answer, skipping events.
    fn ask(&self, stream: &mut mustercode_protocol::Stream, request: Request) -> Response {
        send(stream, &Call { id: 1, request }).unwrap();
        let mut reader = std::io::BufReader::new(&*stream);
        loop {
            match receive(&mut reader).unwrap().unwrap() {
                ServerMessage::Reply { result, .. } => return result.unwrap(),
                ServerMessage::Event(_) => {}
            }
        }
    }

    fn overview(&self) -> Overview {
        match self.ask(&mut self.client(), Request::Watch) {
            Response::Overview(overview) => overview,
            other => panic!("{other:?}"),
        }
    }

    fn new() -> Self {
        // The default directory on macOS makes the socket's path too long.
        let base = if cfg!(target_os = "macos") { "/tmp".into() } else { std::env::temp_dir() };
        Self { dir: tempfile::Builder::new().prefix("mc").tempdir_in(base).unwrap() }.quiet()
    }

    /// A repository with one commit.
    fn repository(&self) -> PathBuf {
        let path = self.path().join("project");
        let settings = "[user]\nname = a\nemail = a@example.com\n[core]\nautocrlf = false\n";
        std::fs::write(self.path().join("gitconfig"), settings).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("a.txt"), "one\ntwo\n").unwrap();
        self.git(&path, &["init", "--quiet", "--initial-branch=main"]);
        self.git(&path, &["add", "."]);
        self.git(&path, &["commit", "--quiet", "--message=first"]);
        path
    }

    fn git(&self, path: &Path, arguments: &[&str]) -> String {
        let mut command = Command::new("git");
        command.arg("-C").arg(path).args(arguments);
        command.env("GIT_CONFIG_GLOBAL", self.path().join("gitconfig"));
        let output = finish(command, arguments);
        assert!(output.status.success(), "{arguments:?}: {}", text(&output.stderr));
        text(&output.stdout)
    }

    fn changes(&self, task: u64) -> Changes {
        let request = Request::Changes { task, against: Against::Base };
        match self.ask(&mut self.client(), request) {
            Response::Changes(changes) => changes,
            other => panic!("{other:?}"),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mustercode"));
        command.args(arguments).current_dir(self.path()).env(DIR_VARIABLE, self.path());
        command.env_remove(SESSION_VARIABLE).stdin(Stdio::null());
        // Without the developer's settings for git.
        command.env("GIT_CONFIG_GLOBAL", self.path().join("gitconfig"));
        // Where a test puts programs. A login shell sets a path of its own.
        let programs = self.path().join("programs");
        if programs.exists() {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let all = std::iter::once(programs).chain(std::env::split_paths(&path));
            command.env("PATH", std::env::join_paths(all).unwrap()).env("HOME", self.path());
        }
        // Not the developer's own shell, which can be slow and noisy.
        if cfg!(unix) {
            command.env("SHELL", "/bin/sh");
        }
        command
    }

    fn try_run(&self, arguments: &[&str]) -> Output {
        finish(self.command(arguments), arguments)
    }

    fn run(&self, arguments: &[&str]) -> String {
        let output = self.try_run(arguments);
        assert!(output.status.success(), "{arguments:?}: {}", text(&output.stderr));
        text(&output.stdout)
    }

    fn refused(&self, arguments: &[&str]) -> String {
        let output = self.try_run(arguments);
        assert!(!output.status.success(), "{arguments:?} should have been refused");
        text(&output.stderr)
    }

    fn list(&self) -> Vec<SessionInfo> {
        serde_json::from_str(&self.run(&["list", "--json"])).unwrap()
    }

    fn info(&self, session: &str) -> SessionInfo {
        self.list().into_iter().find(|info| info.id.to_string() == session).unwrap()
    }

    fn until<T>(&self, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(value) = check() {
                return value;
            }
            if Instant::now() > deadline {
                let list = self.list();
                let screens: Vec<_> = list
                    .iter()
                    .map(|info| text(&self.try_run(&["read", &info.id.to_string()]).stdout))
                    .collect();
                panic!("gave up waiting for {what}\n{list:#?}\n{screens:#?}");
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn until_state(&self, session: &str, state: State) -> SessionInfo {
        self.until(state.label(), || Some(self.info(session)).filter(|info| info.state == state))
    }

    fn until_shows(&self, session: &str, wanted: &str) -> String {
        self.until(wanted, || {
            Some(self.run(&["read", session])).filter(|shown| shown.contains(wanted))
        })
    }

    /// Ends the daemon without giving it a chance to save or clean up.
    fn crash(&self) {
        let pid = self.pid().to_string();
        let killed = match cfg!(windows) {
            true => Command::new("taskkill").args(["/F", "/PID", &pid]).output(),
            false => Command::new("kill").args(["-9", &pid]).output(),
        };
        assert!(killed.unwrap().status.success());
        self.until("the daemon to be gone", || {
            // It can still take a connection while it dies, which then breaks.
            let output = self.try_run(&["daemon", "status"]);
            (text(&output.stdout) == "not running").then_some(())
        });
    }

    fn read_json(&self, session: &str) -> Content {
        serde_json::from_str(&self.run(&["read", "--json", session])).unwrap()
    }

    fn pid(&self) -> u32 {
        let mut stream = connect(&self.path().join("daemon.sock")).unwrap();
        match self.ask(&mut stream, Request::Hello { protocol: PROTOCOL, session: None }) {
            Response::Hello { pid, .. } => pid,
            other => panic!("{other:?}"),
        }
    }

    fn fake(&self, name: &str) -> String {
        // Cargo leaves an old one in place when it runs only some of the tests.
        static BUILT: std::sync::Once = std::sync::Once::new();
        BUILT.call_once(|| {
            let mut cargo = Command::new(env!("CARGO"));
            cargo.args(["build", "--quiet", "--example", "fake_agent"]);
            assert!(cargo.current_dir(env!("CARGO_MANIFEST_DIR")).status().unwrap().success());
        });
        let extension = std::env::consts::EXE_SUFFIX;
        let built = PathBuf::from(env!("CARGO_BIN_EXE_mustercode"));
        let built = built.with_file_name("examples").join(format!("fake_agent{extension}"));
        let copy = self.path().join(format!("{name}{extension}"));
        if !copy.exists() {
            std::fs::copy(built, &copy).unwrap();
        }
        copy.to_str().unwrap().to_owned()
    }
}

fn shell() -> &'static str {
    if cfg!(windows) { "cmd.exe" } else { "sh" }
}

/// A command that adds a line to `log` and then stays.
fn log_and_stay() -> [&'static str; 3] {
    match cfg!(windows) {
        true => ["cmd.exe", "/c", "echo ran>>log& pause"],
        false => ["sh", "-c", "echo ran >> log; read line"],
    }
}

#[test]
fn a_terminal_works_and_is_found_by_name() {
    let daemon = Daemon::new();
    assert_eq!(daemon.run(&["new", "--name", "box", "--", shell()]), "1");
    daemon.run(&["send", "box", "echo a-$((20+3))-%OS%\r"]);
    daemon.until_shows("box", if cfg!(windows) { "-Windows_NT" } else { "a-23-" });
    assert_eq!(daemon.info("1").state, State::Unknown);
    daemon.run(&["rename", "box", "bin"]);
    daemon.run(&["send", "bin", "exit\r"]);
    assert_eq!(daemon.until_state("1", State::Exited).exit_code, Some(0));
    daemon.run(&["close", "bin"]);
    assert_eq!(daemon.list(), []);
    // Numbers are not used again.
    assert_eq!(daemon.run(&["new", "--", shell()]), "2");
}

#[test]
fn an_agent_reports_its_state() {
    let daemon = Daemon::new();
    let claude = daemon.fake("claude");
    let id = daemon.run(&["new", "--", &claude]);
    daemon.until_shows(&id, "ready");
    let info = daemon.until_state(&id, State::Idle);
    assert_eq!(info.agent.as_deref(), Some("claude"));
    assert_eq!(info.title.as_deref(), Some("Claude Code"));

    assert_eq!(daemon.run(&["prompt", "--wait", &id, "hello"]), "done");
    let info = daemon.info(&id);
    assert_eq!((info.turns, info.unattended), (1, Some(false)));

    assert_eq!(daemon.run(&["prompt", "--wait", &id, "ask me"]), "needs-you");
    // Enter would approve, so a prompt must not get through.
    assert!(daemon.refused(&["prompt", &id, "next"]).contains("waiting for your answer"));
    daemon.run(&["send", &id, "y\r"]);
    daemon.until_state(&id, State::Done);
    assert!(daemon.run(&["read", &id]).contains("you said y"));
}

#[test]
fn sessions_come_back_after_a_crash() {
    let daemon = Daemon::new();
    let claude = daemon.fake("claude");
    daemon.run(&["new", "--", &claude, "--model", "x"]);
    daemon.until_shows("1", "ready");
    daemon.run(&["prompt", "--wait", "1", "hello"]);
    daemon.run(&["new", "--name", "mine", "--", shell()]);
    let mut other = vec!["new", "--"];
    other.extend(log_and_stay());
    daemon.run(&other);
    let agent = daemon.fake("agent");
    daemon.run(&["new", "--acp", "--", &agent, "acp"]);
    daemon.until_state("4", State::Idle);
    assert!(matches!(daemon.read_json("1"), Content::Frame(_)));
    let log = daemon.path().join("log");
    daemon.until("the command to run", || log.exists().then_some(()));

    daemon.crash();
    daemon.run(&["daemon", "start"]);

    daemon.until_shows("1", "resumed: conversation-1");
    assert!(
        daemon.until("a shell", || Some(daemon.info("2")).filter(|i| i.pid.is_some())).name
            == Some("mine".into())
    );
    let left = daemon.until_state("3", State::Exited);
    assert!(left.note.unwrap().contains("repeat its effects"));
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
    let transcript = daemon.until_shows("4", "old answer");
    assert!(transcript.contains("> old prompt"));

    // Only the user may run it again.
    daemon.run(&["restart", "3"]);
    daemon.until("the second run", || {
        (std::fs::read_to_string(&log).unwrap().lines().count() == 2).then_some(())
    });
}

#[test]
fn a_stopped_daemon_brings_sessions_back_but_not_ended_ones() {
    let daemon = Daemon::new();
    daemon.run(&["new", "--", shell()]);
    daemon.run(&["new", "--", shell()]);
    daemon.run(&["send", "1", "exit\r"]);
    daemon.until_state("1", State::Exited);
    // An ending counts only once the daemon has outlived it for a while.
    std::thread::sleep(Duration::from_secs(6));
    daemon.run(&["daemon", "stop"]);
    assert_eq!(daemon.run(&["daemon", "status"]), "not running");
    daemon.run(&["daemon", "start"]);
    daemon.until("the shell", || daemon.info("2").pid);
    assert_eq!(daemon.info("1").state, State::Exited);
}

/// The shell's environment is still loading when the first session arrives.
#[cfg(unix)]
#[test]
fn a_session_started_with_the_daemon_runs_once() {
    use std::os::unix::fs::PermissionsExt as _;
    let daemon = Daemon::new();
    let slow = daemon.path().join("slow-sh");
    std::fs::write(&slow, "#!/bin/sh\nsleep 1\nexec /bin/sh \"$@\"\n").unwrap();
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o700)).unwrap();
    let agent = daemon.fake("agent");
    let arguments = ["new", "--acp", "--", &agent, "acp"];
    let mut command = daemon.command(&arguments);
    command.env("SHELL", &slow);
    assert!(finish(command, &arguments).status.success());
    daemon.until_state("1", State::Idle);
    std::thread::sleep(Duration::from_millis(300));
    let starts = std::fs::read_to_string(daemon.path().join("starts")).unwrap();
    assert_eq!(starts.lines().count(), 1);
}

#[test]
fn an_acp_agent_asks_and_is_answered() {
    let daemon = Daemon::new();
    let agent = daemon.fake("agent");
    let id = daemon.run(&["new", "--acp", "--", &agent, "acp"]);
    assert_eq!(daemon.run(&["prompt", "--wait", &id, "write a file"]), "needs-you");
    let shown = daemon.run(&["read", &id]);
    assert!(shown.contains("let me write that"), "{shown}");
    assert!(shown.contains("Write a.txt\n    yes: Allow"), "{shown}");
    let request = shown.split_once("? request ").unwrap().1.split_once(':').unwrap().0;
    assert!(daemon.refused(&["answer", &id, request, "maybe"]).contains("no such request"));
    let asks = daemon.info(&id).asks;
    assert_eq!((asks.len(), asks[0].options.len()), (1, 2), "{asks:?}");
    assert!(asks[0].request.is_some());
    daemon.run(&["answer", &id, request, "yes"]);
    daemon.until_state(&id, State::Done);
    let shown = daemon.run(&["read", &id]);
    assert!(shown.contains("you chose yes") && shown.contains("[completed]"), "{shown}");
    assert!(daemon.refused(&["answer", &id, request, "no"]).contains("already answered"));
}

#[test]
fn programs_in_a_session_can_look_but_not_control() {
    let daemon = Daemon::new();
    daemon.run(&["new", "--", shell()]);
    daemon.run(&["new", "--", shell()]);
    let inside =
        |arguments: &[&str]| daemon.command(arguments).env(SESSION_VARIABLE, "2").output().unwrap();
    assert!(inside(&["read", "1"]).status.success());
    for arguments in [
        &["send", "1", "x"][..],
        &["close", "1"],
        &["new", "--", "sh"],
        &["copies", ".env"],
        &["daemon", "stop"],
    ] {
        let output = inside(arguments);
        assert!(!output.status.success(), "{arguments:?}");
        assert!(text(&output.stderr).contains("may not control"), "{arguments:?}");
    }
    assert_eq!(daemon.list().len(), 2);
}

/// As a program in that session does it.
fn from_session(daemon: &Daemon, session: &str, arguments: &[&str]) -> Result<String, String> {
    let output = daemon.command(arguments).env(SESSION_VARIABLE, session).output().unwrap();
    match output.status.success() {
        true => Ok(text(&output.stdout)),
        false => Err(text(&output.stderr)),
    }
}

#[test]
fn agents_prompt_each_other_until_the_limit() {
    let daemon = Daemon::new().quiet();
    let project = daemon.repository();
    let claude = daemon.fake("claude");
    let cwd = project.to_str().unwrap();
    for _ in 0..2 {
        daemon.run(&["new", "--here", "--cwd", cwd, "--", &claude]);
    }
    let settled = |session: &str| {
        daemon.until("settled", || {
            matches!(daemon.info(session).state, State::Idle | State::Done).then_some(())
        });
    };
    let tell = |from: &str, to: &str, text: &str| {
        settled(to);
        from_session(&daemon, from, &["prompt", to, text])
    };
    settled("1");
    settled("2");
    assert!(from_session(&daemon, "1", &["peers"]).unwrap().contains("claude"));
    daemon.run_in(&project, &["chains", "3"]);
    assert_eq!(daemon.run_in(&project, &["chains"]), "3");

    daemon.run(&["prompt", "1", "begin"]);
    tell("1", "2", "one").unwrap();
    let shown = daemon.until_shows("2", "one");
    assert!(shown.contains("not from the user"), "{shown}");
    tell("2", "1", "two").unwrap();
    // The count outlives the daemon.
    daemon.until_shows("1", "two");
    daemon.run(&["daemon", "stop"]);
    daemon.run(&["daemon", "start"]);
    tell("1", "2", "three").unwrap();
    assert!(tell("2", "1", "four").unwrap_err().contains("the limit"));
    assert!(tell("2", "1", "five").unwrap_err().contains("still waits"));
    let held = daemon.overview().held;
    assert_eq!((held.len(), held[0].text.as_str(), held[0].depth), (1, "four", 4));
    assert!(!daemon.run(&["read", "1"]).contains("four"));

    // Only the user decides, and then the agents can go on.
    let id = held[0].id.to_string();
    assert!(from_session(&daemon, "2", &["release", &id]).is_err());
    assert!(from_session(&daemon, "2", &["chains", "99"]).is_err());
    settled("1");
    daemon.run(&["release", &id]);
    daemon.until_shows("1", "four");
    assert!(daemon.overview().held.is_empty());
    tell("1", "2", "six").unwrap();

    let log = daemon.run_in(&project, &["messages"]);
    assert_eq!(log.lines().filter(|line| line.contains("sent, step")).count(), 5, "{log}");
    assert!(log.contains("six") && !log.contains("five"), "{log}");

    // A prompt of the user starts a new chain, and 0 forbids all.
    settled("2");
    daemon.run(&["prompt", "2", "again"]);
    tell("2", "1", "seven").unwrap();
    daemon.run_in(&project, &["chains", "0"]);
    assert!(tell("1", "2", "eight").unwrap_err().contains("does not let"));
}

#[test]
fn the_user_decides_about_messages_to_an_agent_that_acts_without_asking() {
    let daemon = Daemon::new().quiet();
    let project = daemon.repository();
    let claude = daemon.fake("claude");
    let cwd = project.to_str().unwrap();
    daemon.run(&["new", "--here", "--cwd", cwd, "--", &claude]);
    let free = ["--permission-mode", "bypassPermissions"];
    daemon.run(&["new", "--here", "--cwd", cwd, "--", &claude, free[0], free[1]]);
    daemon.until_state("1", State::Idle);
    // It has not told its mode yet, but it was started like that.
    assert_eq!(daemon.until_state("2", State::Idle).unattended, Some(true));
    let tell =
        |from: &str, to: &str, text: &str| from_session(&daemon, from, &["prompt", to, text]);
    assert!(tell("1", "2", "one").unwrap_err().contains("acts without asking"));
    assert!(tell("1", "2", "two").unwrap_err().contains("still waits"));
    let held = daemon.overview().held;
    assert_eq!((held.len(), held[0].unattended, held[0].depth), (1, true, 1));
    assert!(!daemon.run(&["read", "2"]).contains("one"));

    daemon.run(&["release", &held[0].id.to_string()]);
    daemon.until_shows("2", "finished");
    assert!(daemon.run(&["read", "2"]).contains("one"));
    daemon.until_state("2", State::Done);
    // One yes is for one message, and the other direction stays free.
    assert!(tell("1", "2", "three").unwrap_err().contains("acts without asking"));
    tell("2", "1", "four").unwrap();
}

#[test]
fn an_extension_brings_a_language() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    std::fs::write(project.join("a.toy"), "wrong\n").unwrap();
    let programs = daemon.path().join("programs");
    std::fs::create_dir(&programs).unwrap();
    let server = PathBuf::from(daemon.fake("toy-server"));
    std::fs::rename(&server, programs.join(server.file_name().unwrap())).unwrap();
    let extension = daemon.path().join("toy");
    std::fs::create_dir(&extension).unwrap();
    let manifest = "name = 'toy'\n[[languages]]\nendings = ['toy']\nid = 'toy'\n\
                    server = ['toy-server', 'lsp']\n";
    std::fs::write(extension.join("extension.toml"), manifest).unwrap();
    let source = extension.to_str().unwrap();

    daemon.run(&["new", "--here", "--cwd", project.to_str().unwrap(), "--", shell()]);
    let help = || {
        let request = Request::Help { task: 1, path: "a.toy".into(), trusted: false };
        match daemon.ask(&mut daemon.client(), request) {
            Response::Help(help) => help,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(help(), Help::Unknown);
    // Nobody has agreed yet, and an agent may not.
    assert!(daemon.refused(&["extension", "add", source]).contains("not added"));
    assert!(from_session(&daemon, "1", &["extension", "add", "--yes", source]).is_err());
    assert_eq!(help(), Help::Unknown);

    let shown = daemon.run(&["extension", "add", "--yes", source]);
    assert!(shown.contains("runs `toy-server lsp` for .toy files"), "{shown}");
    assert!(matches!(help(), Help::Ready { server, .. } if server == "toy-server"));
    assert!(daemon.run(&["extension", "list"]).contains("toy"));
    daemon.run(&["extension", "remove", "toy"]);
    assert_eq!(help(), Help::Unknown);
    assert!(daemon.refused(&["extension", "add", "ext::sh -c x"]).contains("give a folder"));
}

#[test]
fn messages_reach_only_agents_that_can_take_them() {
    let daemon = Daemon::new().quiet();
    let project = daemon.repository();
    let claude = daemon.fake("claude");
    let cwd = project.to_str().unwrap();
    daemon.run(&["new", "--here", "--cwd", cwd, "--", &claude]);
    daemon.run(&["new", "--here", "--cwd", cwd, "--", &claude]);
    daemon.run(&["new", "--here", "--cwd", cwd, "--", shell()]);
    let elsewhere = daemon.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    daemon.run(&["new", "--here", "--cwd", elsewhere.to_str().unwrap(), "--", &claude]);
    for session in ["1", "2", "4"] {
        daemon.until_state(session, State::Idle);
    }
    let tell = |to: &str| from_session(&daemon, "1", &["prompt", to, "hello"]);
    // In a shell it would run as a command.
    assert!(tell("3").unwrap_err().contains("not an agent"));
    assert!(tell("4").unwrap_err().contains("another project"));
    assert!(tell("1").unwrap_err().contains("itself"));
    // It would be sent together with what the user has typed so far.
    daemon.run(&["send", "2", "half a sen"]);
    assert!(tell("2").unwrap_err().contains("the user is writing"));
    daemon.run(&["send", "2", "tence, ask\r"]);
    daemon.until_state("2", State::NeedsYou);
    assert!(tell("2").unwrap_err().contains("waiting for"));
    daemon.run(&["send", "2", "yes\r"]);
    daemon.until_state("2", State::Done);
    tell("2").unwrap();
    let log = daemon.run_in(&project, &["messages"]);
    assert_eq!(log.matches("refused, step").count(), 2, "{log}");
}

/// The test is the daemon here, to send news at the worst moment.
#[test]
fn old_news_does_not_end_the_wait_for_an_agent() {
    let dir = Daemon::new();
    let listener = Listener::bind(dir.path().join("daemon.sock")).unwrap();
    let overview = |state| Overview {
        sessions: vec![SessionInfo {
            id: 1,
            task: 1,
            kind: Kind::Acp,
            command: vec!["agent".into()],
            cwd: dir.path().to_owned(),
            name: None,
            title: None,
            agent: None,
            state,
            since: 0,
            asks: vec![],
            turns: 0,
            unattended: None,
            pid: None,
            exit_code: None,
            note: None,
        }],
        ..Overview::default()
    };
    let tell = |mut to: &mustercode_protocol::Stream, state| {
        send(&mut to, &ServerMessage::Event(Event::Overview(overview(state)))).unwrap();
    };
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| dir.run(&["prompt", "--wait", "1", "go"]));
        let (stream, _) = listener.accept().unwrap();
        let mut input = std::io::BufReader::new(&stream);
        let mut prompted = false;
        while let Ok(Some(Call { id, request })) = receive(&mut input) {
            let answer = match request {
                Request::Hello { .. } => {
                    Response::Hello { protocol: PROTOCOL, version: String::new(), pid: 1 }
                }
                Request::Watch if prompted => Response::Overview(overview(State::Working)),
                Request::Watch => Response::Overview(overview(State::Idle)),
                _ => {
                    prompted = true;
                    tell(&stream, State::Idle);
                    Response::Done
                }
            };
            send(&mut &stream, &ServerMessage::Reply { id, result: Ok(answer) }).unwrap();
            if prompted {
                // Time for a client that asks again to do so.
                let later = stream.try_clone().unwrap();
                scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(500));
                    for state in [State::Working, State::NeedsYou] {
                        let news = ServerMessage::Event(Event::Overview(overview(state)));
                        // It may have stopped already.
                        let _ = send(&mut &later, &news);
                    }
                });
            }
        }
        assert_eq!(waiting.join().unwrap(), "needs-you");
    });
}

#[test]
fn only_one_daemon_runs() {
    let daemon = Daemon::new();
    daemon.run(&["daemon", "start"]);
    assert!(daemon.refused(&["daemon", "run"]).contains("already running"));
    assert_eq!(daemon.run(&["daemon", "status"]), "running, 0 sessions");
}

#[test]
fn a_client_that_does_not_read_holds_up_nobody() {
    let daemon = Daemon::new();
    daemon.run(&["new", "--", shell()]);
    let mut stuck = connect(&daemon.path().join("daemon.sock")).unwrap();
    let hello = Request::Hello { protocol: PROTOCOL, session: None };
    for (id, request) in [(1, hello), (2, Request::Watch), (3, Request::Attach { session: 1 })] {
        send(&mut stuck, &Call { id, request }).unwrap();
    }
    let lots = match cfg!(windows) {
        true => "for /l %i in (1,1,20000) do @echo line %i\r",
        false => "i=0; while [ $i -lt 100000 ]; do i=$((i+1)); echo line $i; done; echo over $i\r",
    };
    daemon.run(&["send", "1", lots]);
    daemon.until_shows("1", if cfg!(windows) { "line 20000" } else { "over 100000" });
}

#[test]
fn an_invalid_message_ends_only_that_connection() {
    let daemon = Daemon::new();
    daemon.run(&["daemon", "start"]);
    let mut stream = connect(&daemon.path().join("daemon.sock")).unwrap();
    stream.write_all(b"not json\n").unwrap();
    let mut rest = Vec::new();
    let _ = std::io::Read::read_to_end(&mut stream, &mut rest);
    assert_eq!(text(&rest), "");
    assert_eq!(daemon.run(&["daemon", "status"]), "running, 0 sessions");
}

/// Guards what `scripts/measure.sh` measures in detail.
#[cfg(target_os = "linux")]
#[test]
fn full_terminals_take_little_memory() {
    let daemon = Daemon::new();
    let text: String =
        (0..12_000).map(|n| format!("{n} {:x} {}\n", n * 7919, "x".repeat(n % 70))).collect();
    std::fs::write(daemon.path().join("text"), text).unwrap();
    for id in ["1", "2", "3", "4", "5"] {
        daemon.run(&["new", "--", shell()]);
        daemon.run(&["send", id, "cat text; echo over $((1+1))\r"]);
    }
    for id in ["1", "2", "3", "4", "5"] {
        daemon.until_shows(id, "over 2");
    }
    let memory = || {
        let status = std::fs::read_to_string(format!("/proc/{}/smaps_rollup", daemon.pid()));
        let status = status.unwrap();
        let line = status.lines().find(|line| line.starts_with("Private_Dirty:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse::<u32>().unwrap()
    };
    // Terminals are made smaller once they have been quiet for a second.
    daemon.until("memory use below 10 MB", || (memory() < 10_000).then_some(()));
}

#[cfg(unix)]
#[test]
fn files_are_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let daemon = Daemon::new();
    daemon.run(&["new", "--", shell()]);
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(daemon.path()), 0o700);
    for name in ["daemon.sock", "sessions.json", "daemon.log"] {
        assert_eq!(mode(&daemon.path().join(name)), 0o600, "{name}");
    }
}

/// Prompts arrive while the agent gets ready, and just as its turn ends.
#[test]
fn a_prompt_is_noticed_at_any_moment() {
    for wait in [0, 5, 20, 40, 70] {
        let daemon = Daemon::new();
        let agent = daemon.fake("agent");
        daemon.run(&["new", "--acp", "--", &agent, "acp"]);
        std::thread::sleep(Duration::from_millis(wait));
        assert_eq!(daemon.run(&["prompt", "--wait", "1", "a"]), "needs-you", "first, {wait}");
        let shown = daemon.run(&["read", "1"]);
        let request = shown.split_once("? request ").unwrap().1.split_once(':').unwrap().0;
        daemon.run(&["answer", "1", request, "yes"]);
        std::thread::sleep(Duration::from_millis(wait));
        daemon.run(&["prompt", "1", "b"]);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(daemon.info("1").state, State::NeedsYou, "second, {wait}");
    }
}

#[test]
fn sessions_belong_to_tasks_and_projects() {
    let daemon = Daemon::new();
    let inner = daemon.path().join("repo/src");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::create_dir(daemon.path().join("repo/.git")).unwrap();
    daemon.run(&["new", "--cwd", inner.to_str().unwrap(), "--", shell()]);
    daemon.run(&["new", "--with", "1", "--", shell()]);
    daemon.run(&["new", "--", shell()]);

    let overview = daemon.overview();
    let names: Vec<_> = overview.projects.iter().map(|project| project.name()).collect();
    assert_eq!(names[0], "repo");
    assert_eq!(names.len(), 2);
    let tasks: Vec<_> = overview.sessions.iter().map(|session| session.task).collect();
    assert_eq!(tasks, [1, 1, 2]);
    assert_eq!(overview.tasks[0].project, overview.projects[0].path);

    let mut client = daemon.client();
    daemon.ask(&mut client, Request::RenameTask { task: 1, name: Some("Login".into()) });
    daemon.run(&["daemon", "stop"]);
    daemon.run(&["daemon", "start"]);
    let overview = daemon.overview();
    assert_eq!(overview.tasks[0].name.as_deref(), Some("Login"));

    // A task ends with its last session. The project stays until it is closed.
    let mut client = daemon.client();
    daemon.ask(&mut client, Request::CloseTask { task: 1, leftover: Leftover::Refuse });
    let overview = daemon.overview();
    assert_eq!((overview.tasks.len(), overview.projects.len()), (1, 2));
    let path = overview.projects[0].path.clone();
    daemon.ask(&mut client, Request::CloseProject { path });
    assert_eq!(daemon.overview().projects.len(), 1);
}

#[test]
fn prompts_and_drafts_are_kept() {
    let daemon = Daemon::new();
    let claude = daemon.fake("claude");
    daemon.run(&["new", "--", &claude]);
    daemon.until_shows("1", "ready");
    let mut client = daemon.client();
    daemon.ask(&mut client, Request::SetDraft { session: 1, text: "half a th".into() });
    let draft = daemon.ask(&mut daemon.client(), Request::Draft { session: 1 });
    assert_eq!(draft, Response::Text("half a th".into()));

    daemon.run(&["prompt", "--wait", "1", "first thing"]);
    daemon.run(&["prompt", "--wait", "1", "second thing"]);
    assert_eq!(daemon.run(&["history"]), "second thing\n\nfirst thing");
    assert_eq!(daemon.run(&["history", "FIRST"]), "first thing");
    let draft = daemon.ask(&mut client, Request::Draft { session: 1 });
    assert_eq!(draft, Response::Text(String::new()));
}

#[cfg(unix)]
#[test]
fn the_user_is_told_unless_they_are_looking() {
    let daemon = Daemon::new();
    let claude = daemon.fake("claude");
    daemon.run(&["new", "--name", "api", "--", &claude]);
    daemon.until_shows("1", "ready");
    let told = || std::fs::read_to_string(daemon.path().join("told")).unwrap_or_default();
    let project = daemon.overview().projects[0].name();

    daemon.run(&["prompt", "--wait", "1", "ask me"]);
    let expected = format!("api · {project}|Needs you: Bash: make\n");
    daemon.until("the question", || (told() == expected).then_some(()));
    assert_eq!(daemon.info("1").asks[0].title, "Bash: make");
    daemon.run(&["send", "1", "y\r"]);
    daemon.until("the end", || told().ends_with("|Finished\n").then_some(()));

    let mut window = daemon.client();
    daemon.ask(&mut window, Request::Look { session: Some(1) });
    let before = told();
    daemon.run(&["prompt", "--wait", "1", "hello"]);
    // Watched to its end, so there is nothing left to look at.
    daemon.until_state("1", State::Idle);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(told(), before);
}

#[test]
fn an_agent_works_in_its_own_worktree_until_its_work_has_landed() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    let claude = daemon.fake("claude");
    let cwd = project.to_str().unwrap();
    let id = daemon.run(&["new", "--name", "Fix it", "--cwd", cwd, "--", &claude]);
    let task = daemon.overview().tasks.remove(0);
    let tree = task.worktree.clone().unwrap();
    assert_eq!((tree.branch.as_str(), tree.base.as_str()), ("mustercode/fix-it", "main"));
    assert_eq!(task.project.canonicalize().unwrap(), project.canonicalize().unwrap());
    assert_eq!(daemon.info(&id).cwd, tree.path);
    // What is added to the task works there too, and shells do not get their own.
    let with = daemon.run(&["new", "--with", &id, "--cwd", cwd, "--", shell()]);
    assert_eq!(daemon.info(&with).cwd, tree.path);
    let other = daemon.run(&["new", "--cwd", cwd, "--", shell()]);
    assert_eq!(daemon.info(&other).cwd, task.project);
    let inside = daemon.run(&["new", "--cwd", tree.path.to_str().unwrap(), "--", &claude]);
    assert_eq!(daemon.info(&inside).task, task.id);

    std::fs::write(tree.path.join("a.txt"), "one\n2\n").unwrap();
    assert!(daemon.run(&["diff", "1"]).contains("+2"));
    assert_eq!(std::fs::read_to_string(project.join("a.txt")).unwrap(), "one\ntwo\n");
    let refused = daemon.refused(&["finish", "1"]);
    assert!(refused.contains("1 changed file not committed"), "{refused}");
    assert_eq!(daemon.list().len(), 4);

    daemon.run(&["commit", "1", "-m", "Use a number"]);
    assert!(daemon.refused(&["finish", "1"]).contains("1 commit not merged"));
    // The task outlives its sessions, and the daemon.
    for session in [&id, &with, &inside] {
        daemon.run(&["close", session]);
    }
    daemon.run(&["daemon", "stop"]);
    daemon.run(&["daemon", "start"]);
    assert!(daemon.overview().tasks.contains(&task));
    daemon.run(&["land", "1"]);
    assert_eq!(std::fs::read_to_string(project.join("a.txt")).unwrap(), "one\n2\n");
    daemon.run(&["finish", "1"]);
    assert!(!tree.path.exists());
    assert_eq!(daemon.git(&project, &["branch", "--format=%(refname:short)"]), "main");
    assert!(daemon.overview().tasks.iter().all(|other| other.id != task.id));
}

#[test]
fn a_language_server_knows_what_the_window_has_open() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    let server = daemon.fake("words");
    let settings = std::fs::read_to_string(daemon.path().join("config.toml")).unwrap();
    let settings = format!("{settings}\n[languages]\ntxt = ['{server}', 'lsp']\n");
    std::fs::write(daemon.path().join("config.toml"), settings).unwrap();
    daemon.run(&["new", "--cwd", project.to_str().unwrap(), "--", shell()]);
    let path = || String::from("a.txt");
    let help = |path: &str| Request::Help { task: 1, path: path.into(), trusted: false };
    let mut client = daemon.client();
    assert_eq!(daemon.ask(&mut client, help("a.unknown")), Response::Help(Help::Unknown));
    let Response::Help(Help::Ready { capabilities, .. }) = daemon.ask(&mut client, help("a.txt"))
    else {
        panic!("no language server");
    };
    assert_eq!(capabilities["hoverProvider"], true);

    let mut answers = std::io::BufReader::new(client.try_clone().unwrap());
    // The problems come by themselves, for what is typed and not yet saved.
    let mut problems = |request| {
        send(&mut client, &Call { id: 9, request }).unwrap();
        loop {
            match receive::<ServerMessage>(&mut answers).unwrap().unwrap() {
                ServerMessage::Event(Event::Problems { problems, .. }) => return problems,
                ServerMessage::Reply { result, .. } => assert_eq!(result, Ok(Response::Done)),
                other => panic!("{other:?}"),
            }
        }
    };
    let open = Request::OpenDocument { task: 1, path: path(), text: "fine\nwrong\n".into() };
    let found = problems(open);
    assert_eq!(found[0]["range"]["start"]["line"], 1);
    let edits = vec![DocumentEdit { range: None, text: "fine\n".into() }];
    assert_eq!(
        problems(Request::ChangeDocument { task: 1, path: path(), edits }),
        serde_json::json!([])
    );
    // What an agent writes is told once the window asks to look.
    std::fs::write(project.join("b.txt"), "new").unwrap();
    let found = problems(Request::FilesChanged { task: 1 });
    assert_eq!((&found[0]["message"], &found[0]["severity"]), (&"b.txt".into(), &1.into()));

    let ask = |method: &str| Request::AskLanguage {
        task: 1,
        path: path(),
        method: method.into(),
        params: serde_json::json!({}),
    };
    let answer = daemon.ask(&mut client, ask("textDocument/hover"));
    assert_eq!(answer, Response::Answer(serde_json::json!({ "contents": "what it means" })));
    // A question may not become a command, or reach another file.
    for request in [
        ask("workspace/executeCommand"),
        help("../a.txt"),
        Request::OpenDocument { task: 1, path: "/etc/hosts".into(), text: String::new() },
    ] {
        send(&mut client, &Call { id: 1, request }).unwrap();
        let answer = receive::<ServerMessage>(&mut answers).unwrap().unwrap();
        assert!(matches!(answer, ServerMessage::Reply { result: Err(_), .. }), "{answer:?}");
    }
    // What a window had open is free once it is gone.
    drop((client, answers));
    let mut other = daemon.client();
    let mut answers = std::io::BufReader::new(other.try_clone().unwrap());
    daemon.until("the file to be free", || {
        let request = Request::OpenDocument { task: 1, path: path(), text: String::new() };
        send(&mut other, &Call { id: 1, request }).unwrap();
        loop {
            if let ServerMessage::Reply { result, .. } = receive(&mut answers).unwrap().unwrap() {
                return result.ok();
            }
        }
    });
}

#[test]
fn a_debugger_stops_where_the_user_wants() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    std::fs::write(project.join("a.py"), "1\n2\n3\n").unwrap();
    let debugger = daemon.fake("bugs");
    let settings = std::fs::read_to_string(daemon.path().join("config.toml")).unwrap();
    let settings = format!("{settings}\n[debuggers]\npy = ['{debugger}', 'dap']\n");
    std::fs::write(daemon.path().join("config.toml"), settings).unwrap();
    daemon.run(&["new", "--cwd", project.to_str().unwrap(), "--", shell()]);
    let mut client = daemon.client();
    let path = || String::from("a.py");
    let lines = vec![3, 1, 3];
    daemon.ask(&mut client, Request::SetBreakpoints { task: 1, path: path(), lines });
    assert_eq!(daemon.overview().tasks[0].breakpoints[&path()], [1, 3]);

    let arguments = vec!["one two".into()];
    daemon.ask(&mut client, Request::Debug { task: 1, path: path(), arguments });
    let stops = |line: u32| {
        daemon.until("the program to stop", || match daemon.overview().debugging.pop()?.state {
            DebugState::Stopped { frames, .. } if frames[0].line == line => frames[0].file.clone(),
            _ => None,
        })
    };
    assert!(stops(1).ends_with("a.py"));
    let step = |step| Request::DebugStep { task: 1, step };
    daemon.ask(&mut client, step(DebugStep::Continue));
    stops(3);
    let ask = |method: &str| Request::AskDebugger {
        task: 1,
        method: method.into(),
        params: serde_json::json!({}),
    };
    let Response::Answer(answer) = daemon.ask(&mut client, ask("evaluate")) else { panic!() };
    assert_eq!(answer["result"], "3");
    daemon.ask(&mut client, step(DebugStep::Continue));
    let ended = DebugState::Ended { code: Some(7) };
    daemon.until("the program to end", || {
        (daemon.overview().debugging[0].state == ended).then_some(())
    });
    let output = daemon.ask(&mut client, Request::DebugOutput { task: 1, from: 0 });
    let text = r#"["one two"]"#;
    assert_eq!(output, Response::DebugOutput { text: text.into(), end: text.len() as u64 });
    daemon.ask(&mut client, step(DebugStep::Stop));
    assert_eq!(daemon.overview().debugging, []);
}

/// A server can run what a project tells it to.
#[test]
fn code_from_a_fork_gets_no_language_server_by_itself() {
    use serde_json::json;
    let daemon = Daemon::new();
    let project = daemon.on_forge("https://gitlab.com/", json!([]));
    let commit = daemon.git(&project, &["rev-parse", "HEAD"]);
    daemon.git(&project, &["push", "--quiet", "origin", "main:refs/merge-requests/5/head"]);
    let merge = json!({ "iid": 5, "title": "Theirs", "state": "opened", "sha": commit,
        "source_branch": "theirs", "target_branch": "main", "author": { "username": "bob" },
        "source_project_id": 2, "target_project_id": 1, "description": "",
        "diff_refs": { "base_sha": "b", "start_sha": "s", "head_sha": commit } });
    let answers = json!([
        ["merge_requests/5/discussions?", []],
        ["merge_requests/5/approvals", {}],
        ["merge_requests/5", merge],
        ["projects/a%2Fb", { "default_branch": "main" }],
    ]);
    std::fs::write(daemon.path().join("programs/forge.json"), answers.to_string()).unwrap();
    let server = daemon.fake("words");
    let settings = std::fs::read_to_string(daemon.path().join("config.toml")).unwrap();
    let settings = format!("{settings}\n[languages]\ntxt = ['{server}', 'lsp']\n");
    std::fs::write(daemon.path().join("config.toml"), settings).unwrap();
    daemon.run(&["new", "--mr", "5", "--cwd", project.to_str().unwrap(), "--", shell()]);
    let help = |trusted| Request::Help { task: 1, path: "a.txt".into(), trusted };
    let mut client = daemon.client();
    let asks = |answer| matches!(answer, Response::Help(Help::NeedsTrust(_)));
    let ready = |answer| matches!(answer, Response::Help(Help::Ready { .. }));
    assert!(asks(daemon.ask(&mut client, help(false))));
    assert!(ready(daemon.ask(&mut client, help(true))));
    assert!(ready(daemon.ask(&mut client, help(false))));
}

#[test]
fn new_tasks_get_only_the_ignored_files_that_the_user_chose() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    std::fs::write(project.join(".gitignore"), ".env*\n").unwrap();
    daemon.git(&project, &["add", "."]);
    daemon.git(&project, &["commit", "--quiet", "--message=ignore"]);
    std::fs::write(project.join(".env"), "KEY=1\n").unwrap();
    std::fs::write(project.join(".env.live"), "KEY=2\n").unwrap();
    daemon.run(&["daemon", "start"]);
    let cwd = project.to_str().unwrap();
    let new = || {
        daemon.run(&["new", "--worktree", "--cwd", cwd, "--", shell()]);
        daemon.overview().tasks.pop().unwrap().worktree.unwrap().path
    };
    assert!(!new().join(".env").exists());

    assert_eq!(daemon.run_in(&project, &["copies", ".env"]), "");
    assert_eq!(daemon.run_in(&project, &["copies"]), ".env");
    // The choice outlives the daemon.
    daemon.run(&["daemon", "stop"]);
    daemon.run(&["daemon", "start"]);
    let tree = new();
    assert_eq!(std::fs::read_to_string(tree.join(".env")).unwrap(), "KEY=1\n");
    assert!(!tree.join(".env.live").exists());

    let mut wrong = daemon.command(&["copies", "a.txt"]);
    let output = wrong.current_dir(&project).output().unwrap();
    assert!(text(&output.stderr).contains("a.txt is not a file in the project that git ignores"));
    let mut outside = daemon.command(&["copies", "../gitconfig"]);
    assert!(!outside.current_dir(&project).output().unwrap().status.success());
    daemon.run_in(&project, &["copies", "--none"]);
    assert!(!new().join(".env").exists());
}

#[cfg(unix)]
#[test]
fn a_project_reached_through_a_link_is_the_same_project() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    let link = daemon.path().join("link");
    std::os::unix::fs::symlink(&project, &link).unwrap();
    std::fs::create_dir(project.join("inside")).unwrap();
    std::fs::write(project.join("inside/b.txt"), "b\n").unwrap();
    daemon.git(&project, &["add", "."]);
    daemon.git(&project, &["commit", "--quiet", "--message=inside"]);
    daemon.run(&["daemon", "start"]);
    let new = |folder: &Path| {
        let cwd = folder.to_str().unwrap();
        daemon.run(&["new", "--worktree", "--cwd", cwd, "--", shell()]);
    };
    new(&project);
    new(&link.join("inside"));
    let overview = daemon.overview();
    assert_eq!(overview.projects.len(), 1);
    assert_eq!(overview.tasks[0].project, overview.tasks[1].project);
    // It runs in the worktree and not in the project itself.
    let tree = &overview.tasks[1].worktree.as_ref().unwrap().path;
    assert_eq!(overview.sessions[1].cwd, tree.join("inside"));
}

#[test]
fn unfinished_work_is_kept_or_removed_only_when_asked() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    let start = |name: &str| {
        let cwd = project.to_str().unwrap();
        daemon.run(&["new", "--worktree", "--name", name, "--cwd", cwd, "--", shell()]);
        let tree = daemon.overview().tasks.pop().unwrap().worktree.unwrap();
        std::fs::write(tree.path.join("new"), "x\n").unwrap();
        tree
    };
    let (kept, gone) = (start("keep"), start("lose"));
    daemon.run(&["finish", "1", "--keep"]);
    assert!(kept.path.join("new").exists());
    daemon.run(&["finish", "2", "--discard"]);
    assert!(!gone.path.exists());
    assert_eq!(daemon.overview().tasks, []);
    let branches = daemon.git(&project, &["branch", "--format=%(refname:short)"]);
    assert_eq!(branches.lines().collect::<Vec<_>>(), ["main", "mustercode/keep"]);

    // A program that cannot start leaves nothing behind.
    let cwd = project.to_str().unwrap();
    daemon.refused(&["new", "--worktree", "--name", "bad", "--cwd", cwd, "--", "no-such-program"]);
    assert_eq!(daemon.overview().tasks, []);
    assert!(!daemon.git(&project, &["branch"]).contains("bad"));
}

#[test]
fn comments_go_to_the_agent_as_one_prompt() {
    let daemon = Daemon::new();
    let project = daemon.repository();
    let agent = daemon.fake("agent");
    daemon.run(&["new", "--acp", "--cwd", project.to_str().unwrap(), "--", &agent, "acp"]);
    daemon.until_state("1", State::Idle);
    let tree = daemon.overview().tasks[0].worktree.clone().unwrap();
    std::fs::write(tree.path.join("a.txt"), "one\n2\n").unwrap();
    assert!(daemon.changes(1).patch.contains("+2"));
    let comment = Comment {
        path: "a.txt".into(),
        line: 2,
        old: false,
        quote: "2".into(),
        text: "Spell it out".into(),
    };
    let review = Review { comments: vec![comment], accepted: vec![7] };
    let mut client = daemon.client();
    daemon.ask(&mut client, Request::SetReview { task: 1, review: review.clone() });
    // It survives a crash.
    daemon.crash();
    daemon.run(&["daemon", "start"]);
    assert_eq!(daemon.overview().tasks[0].review, review);
    daemon.until_state("1", State::Idle);
    let mut client = daemon.client();
    daemon.ask(&mut client, Request::SendComments { task: 1, session: 1 });
    daemon.until_shows("1", "Spell it out");
    assert!(daemon.run(&["history", "--all"]).contains("`a.txt`, line 2\n   > 2\n   Spell it"));
    let left = daemon.overview().tasks[0].review.clone();
    assert_eq!((left.comments, left.accepted), (vec![], vec![7]));
}

impl Daemon {
    /// Puts a project on a server that is a folder, with stand-ins for `gh` and
    /// `glab` that give these answers.
    fn on_forge(&self, address: &str, answers: serde_json::Value) -> PathBuf {
        let project = self.repository();
        let server = self.path().join("server");
        for name in ["b.git", "b.wiki.git"] {
            let bare = server.join("a").join(name);
            std::fs::create_dir_all(&bare).unwrap();
            self.git(&bare, &["init", "--quiet", "--bare", "--initial-branch=main"]);
        }
        let root = server.to_str().unwrap().replace('\\', "/");
        let settings = self.path().join("gitconfig");
        let old = std::fs::read_to_string(&settings).unwrap();
        let more = format!("[url \"{root}/\"]\ninsteadOf = {address}\n");
        std::fs::write(settings, old + &more).unwrap();
        self.git(&project, &["remote", "add", "origin", &format!("{address}a/b.git")]);
        self.git(&project, &["push", "--quiet", "--set-upstream", "origin", "main"]);

        let programs = self.path().join("programs");
        std::fs::create_dir_all(&programs).unwrap();
        for name in ["gh", "glab"] {
            let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
            std::fs::copy(self.fake("tool"), programs.join(file)).unwrap();
        }
        let line = format!("PATH='{}':\"$PATH\"\nexport PATH\n", programs.display());
        std::fs::write(self.path().join(".profile"), line).unwrap();
        std::fs::write(programs.join("forge.json"), answers.to_string()).unwrap();
        let config = self.path().join("config.toml");
        let old = std::fs::read_to_string(&config).unwrap();
        std::fs::write(config, format!("pipeline_interval = 1\n{old}")).unwrap();
        project
    }

    fn forge_log(&self) -> String {
        std::fs::read_to_string(self.path().join("programs/forge.log")).unwrap_or_default()
    }

    /// Runs the command line tool in a folder.
    fn run_in(&self, folder: &Path, arguments: &[&str]) -> String {
        let mut command = self.command(arguments);
        command.current_dir(folder);
        let output = finish(command, arguments);
        assert!(output.status.success(), "{arguments:?}: {}", text(&output.stderr));
        text(&output.stdout)
    }
}

fn github(fields: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "data": { "repository": fields } })
}

#[test]
fn an_issue_becomes_a_task_and_then_a_pull_request() {
    use serde_json::json;
    let daemon = Daemon::new();
    let issue = json!({ "number": 12, "title": "Greet the user", "state": "OPEN", "url": "u",
        "author": { "login": "ann" }, "createdAt": "2026-01-01T00:00:00Z", "body": "Say hello.",
        "labels": { "nodes": [] }, "comments": { "totalCount": 0, "nodes": [] } });
    let failed = json!({ "state": "OPEN", "headRefOid": "x", "commits": { "nodes": [
        { "commit": { "statusCheckRollup": { "state": "FAILURE" } } }] } });
    let answers = json!([
        ["issue(number", github(json!({ "issue": issue }))],
        ["issues(first", github(json!({ "issues": { "nodes": [issue] } }))],
        ["pullRequests(first", github(json!({ "pullRequests": { "nodes": [] } }))],
        ["pullRequest(number", github(json!({ "pullRequest": failed }))],
        ["repos/a/b/pulls", { "number": 30 }],
        ["actions/jobs/7/logs", "\u{1b}[31mfirst\u{1b}[0m\nlast\n"],
    ]);
    let project = daemon.on_forge("https://github.com/", answers);
    let claude = daemon.fake("claude");
    daemon.run(&["daemon", "start"]);
    assert!(daemon.run_in(&project, &["issues"]).contains("#12  Greet the user  ann"));

    let cwd = project.to_str().unwrap();
    daemon.run(&["new", "--issue", "12", "--cwd", cwd, "--", &claude]);
    let task = daemon.overview().tasks.remove(0);
    let tree = task.worktree.clone().unwrap();
    assert_eq!((task.issue, task.name.as_deref()), (Some(12), Some("#12 Greet the user")));
    assert_eq!(tree.branch, "mustercode/12-greet-the-user");
    // The user decides what the agent is told.
    let draft = daemon.ask(&mut daemon.client(), Request::Draft { session: 1 });
    let expected = "Work on issue #12: Greet the user\nu\n\n> Say hello.\n";
    assert_eq!(draft, Response::Text(expected.into()));
    assert_eq!(daemon.info("1").turns, 0);

    std::fs::write(tree.path.join("a.txt"), "hello\n").unwrap();
    assert!(daemon.refused(&["propose", "1"]).contains("commit the changes first"));
    daemon.run(&["commit", "1", "-m", "Say hello"]);
    assert_eq!(daemon.forge_log(), "");
    assert_eq!(daemon.run(&["propose", "1"]), "!30");
    let log = daemon.forge_log();
    let sent: serde_json::Value = serde_json::from_str(&log[log.find('{').unwrap()..]).unwrap();
    let expected = json!({ "title": "Greet the user", "body": "Closes #12", "draft": false,
        "head": "mustercode/12-greet-the-user", "base": "main" });
    assert_eq!(sent, expected);
    let server = daemon.path().join("server/a/b.git");
    assert_eq!(daemon.git(&server, &["show", &format!("{}:a.txt", tree.branch)]), "hello");

    let merge = daemon.until("the pipeline", || {
        let merge = daemon.overview().tasks[0].merge.clone().unwrap();
        (merge.checks == Some(CheckState::Failed)).then_some(merge)
    });
    assert_eq!((merge.number, merge.standing), (30, Standing::Open));
    if cfg!(unix) {
        let told = daemon.path().join("told");
        daemon.until("the message", || {
            let told = std::fs::read_to_string(&told).ok()?;
            told.contains("#12 Greet the user · project|Pipeline: failed").then_some(())
        });
    }
    let about = About::Check { id: "7".into(), name: "test".into() };
    let brief =
        daemon.ask(&mut daemon.client(), Request::Brief { project: project.clone(), about });
    assert!(matches!(brief, Response::Text(text) if text.ends_with("```\nfirst\nlast\n```\n")));

    // More work goes to the same place, and nothing is lost by closing.
    std::fs::write(tree.path.join("a.txt"), "hello!\n").unwrap();
    daemon.run(&["commit", "1", "-m", "Say it louder"]);
    daemon.run(&["push", "1"]);
    assert_eq!(daemon.git(&server, &["show", &format!("{}:a.txt", tree.branch)]), "hello!");
    daemon.run(&["finish", "1"]);
    assert!(!tree.path.exists());
}

#[test]
fn a_merge_request_is_reviewed_in_a_worktree() {
    use serde_json::json;
    let daemon = Daemon::new();
    let project = daemon.on_forge("https://gitlab.com/", json!([]));
    // Someone else's branch, while main went on.
    daemon.git(&project, &["switch", "--quiet", "--create", "theirs"]);
    std::fs::write(project.join("a.txt"), "one\n2\n").unwrap();
    daemon.git(&project, &["commit", "--quiet", "--all", "--message=number"]);
    let commit = daemon.git(&project, &["rev-parse", "HEAD"]);
    daemon.git(&project, &["push", "--quiet", "origin", "theirs:refs/merge-requests/5/head"]);
    daemon.git(&project, &["switch", "--quiet", "main"]);
    daemon.git(&project, &["branch", "--quiet", "-D", "theirs"]);
    std::fs::write(project.join("new"), "x\n").unwrap();
    daemon.git(&project, &["add", "."]);
    daemon.git(&project, &["commit", "--quiet", "--message=main goes on"]);
    daemon.git(&project, &["push", "--quiet", "origin", "main"]);

    let merge = json!({ "iid": 5, "title": "Use a number", "state": "opened", "sha": commit,
        "source_branch": "theirs", "target_branch": "main", "author": { "username": "bob" },
        "source_project_id": 1, "target_project_id": 1, "description": "",
        "diff_refs": { "base_sha": "b", "start_sha": "s", "head_sha": commit } });
    let answers = json!([
        ["merge_requests/5/discussions?", []],
        ["merge_requests/5/discussions", {}],
        ["merge_requests/5/approvals", {}],
        ["merge_requests/5", merge],
        ["projects/a%2Fb", { "default_branch": "main" }],
    ]);
    std::fs::write(daemon.path().join("programs/forge.json"), answers.to_string()).unwrap();
    let cwd = project.to_str().unwrap();
    // The code of others could read a copy.
    std::fs::write(project.join(".git/info/exclude"), ".env\n").unwrap();
    std::fs::write(project.join(".env"), "KEY=1\n").unwrap();
    daemon.run(&["daemon", "start"]);
    daemon.run_in(&project, &["copies", ".env"]);
    daemon.run(&["new", "--mr", "5", "--cwd", cwd, "--", shell()]);
    let task = daemon.overview().tasks.remove(0);
    assert!(!task.worktree.as_ref().unwrap().path.join(".env").exists());
    assert_eq!(task.worktree.as_ref().unwrap().base, "origin/main");
    let changes = daemon.changes(1);
    assert!(changes.patch.contains("+2") && !changes.patch.contains("new"), "{}", changes.patch);
    assert_eq!((changes.ahead, changes.behind), (1, 1));
    assert!(daemon.refused(&["new", "--mr", "5", "--cwd", cwd]).contains("task 1 is about it"));

    let comment = |line, quote: &str, text: &str| Comment {
        path: "a.txt".into(),
        line,
        old: false,
        quote: quote.into(),
        text: text.into(),
    };
    let comments = vec![comment(1, "one", "Keep"), comment(2, "2", "Why?")];
    let mut client = daemon.client();
    let review = Review { comments, accepted: vec![] };
    daemon.ask(&mut client, Request::SetReview { task: 1, review });
    daemon.ask(&mut client, Request::SendReview { task: 1 });
    let log = daemon.forge_log();
    let positions: Vec<_> = log
        .lines()
        .map(|line| {
            let sent = &line[line.find('{').unwrap()..];
            let sent: serde_json::Value = serde_json::from_str(sent).unwrap();
            (sent["body"].clone(), sent["position"]["old_line"].clone())
        })
        .collect();
    assert_eq!(positions, [(json!("Keep"), json!(1)), (json!("Why?"), json!(null))]);
    assert_eq!(daemon.overview().tasks[0].review.comments, []);

    // What is pushed goes to their branch.
    let tree = task.worktree.unwrap();
    std::fs::write(tree.path.join("a.txt"), "one\nzwei\n").unwrap();
    daemon.run(&["commit", "1", "-m", "Another language"]);
    daemon.run(&["push", "1"]);
    let server = daemon.path().join("server/a/b.git");
    assert_eq!(daemon.git(&server, &["show", "theirs:a.txt"]), "one\nzwei");
    assert!(daemon.refused(&["land", "1"]).contains("on the server"));
}

#[test]
fn a_wiki_is_edited_like_files() {
    let daemon = Daemon::new();
    let project = daemon.on_forge("https://github.com/", serde_json::json!([]));
    let server = daemon.path().join("server/a/b.wiki.git");
    let theirs = daemon.path().join("theirs");
    daemon.git(daemon.path(), &["clone", "--quiet", server.to_str().unwrap(), "theirs"]);
    let write = |name: &str, content: &str| {
        std::fs::write(theirs.join(name), content).unwrap();
        daemon.git(&theirs, &["add", "."]);
        daemon.git(&theirs, &["commit", "--quiet", "--message=x"]);
        daemon.git(&theirs, &["push", "--quiet", "origin", "HEAD:main"]);
    };
    write("Home.md", "# Home\n");
    write("picture.png", "x");
    daemon.run(&["daemon", "start"]);
    assert_eq!(daemon.run_in(&project, &["wiki"]), "Home.md");
    let wiki = || {
        let request = Request::Wiki { project: project.clone() };
        match daemon.ask(&mut daemon.client(), request) {
            Response::Wiki(wiki) => wiki,
            other => panic!("{other:?}"),
        }
    };
    std::fs::write(wiki().folder.join("Home.md"), "# Welcome\n").unwrap();
    write("Setup.md", "do this\n");
    assert_eq!(wiki().edited, ["Home.md"]);
    daemon.ask(&mut daemon.client(), Request::PublishWiki { project: project.clone() });
    assert_eq!(daemon.git(&server, &["show", "main:Home.md"]), "# Welcome");
    assert_eq!(daemon.git(&server, &["log", "-1", "--format=%s", "main"]), "Update Home");
    let now = wiki();
    assert_eq!((now.pages.len(), now.edited.len()), (2, 0));
    assert_eq!(daemon.run_in(&project, &["wiki", "Setup"]), "do this");
}

/// Run it with `--ignored --nocapture`. It uses a Unix shell.
#[test]
#[ignore]
fn speed_of_a_key_during_output() {
    let daemon = Daemon::new();
    daemon.run(&["new", "--detach", "--", shell()]);
    let stream = connect(&daemon.path().join("daemon.sock")).unwrap();
    let mut output = &stream;
    let hello = Request::Hello { protocol: PROTOCOL, session: None };
    for (id, request) in [(1, hello), (2, Request::Attach { session: 1 })] {
        send(&mut output, &Call { id, request }).unwrap();
    }
    daemon.run(&["send", "1", "while :; do echo output; sleep 0.01; done\r"]);
    let mut input = std::io::BufReader::new(&stream);
    let mut times = Vec::new();
    for key in 'A'..='T' {
        // Long enough for updates to be rare again.
        let quiet = Instant::now();
        while quiet.elapsed() < Duration::from_millis(700) {
            receive::<ServerMessage>(&mut input).unwrap();
        }
        let start = Instant::now();
        let request = Request::Input { session: 1, data: key.to_string() };
        send(&mut output, &Call { id: 3, request }).unwrap();
        while !format!("{:?}", receive::<ServerMessage>(&mut input).unwrap()).contains(key) {}
        times.push(start.elapsed());
    }
    times.sort();
    println!(
        "a key shows after {:?}, at worst {:?}",
        times[times.len() / 2],
        times[times.len() - 1]
    );
}

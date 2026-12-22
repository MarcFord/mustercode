//! Runs the real program: a daemon in its own directory for each test, and
//! the command line tool to control it.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use mustercode_protocol::{
    Against, Call, Changes, Comment, Content, DIR_VARIABLE, Leftover, Overview, PROTOCOL, Request,
    Response, Review, SESSION_VARIABLE, ServerMessage, SessionInfo, State, connect, receive, send,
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
            (self.run(&["daemon", "status"]) == "not running").then_some(())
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
        &["prompt", "1", "x"],
        &["close", "1"],
        &["new", "--", "sh"],
        &["daemon", "stop"],
    ] {
        let output = inside(arguments);
        assert!(!output.status.success(), "{arguments:?}");
        assert!(text(&output.stderr).contains("may not control"), "{arguments:?}");
    }
    assert_eq!(daemon.list().len(), 2);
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
    assert_eq!(task.project, project);
    assert_eq!(daemon.info(&id).cwd, tree.path);
    // What is added to the task works there too, and shells do not get their own.
    let with = daemon.run(&["new", "--with", &id, "--cwd", cwd, "--", shell()]);
    assert_eq!(daemon.info(&with).cwd, tree.path);
    let other = daemon.run(&["new", "--cwd", cwd, "--", shell()]);
    assert_eq!(daemon.info(&other).cwd, project);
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

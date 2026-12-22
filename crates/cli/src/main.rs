//! The `mustercode` command: runs the daemon, and controls it from a terminal.

mod attach;
mod keys;

use std::{
    io::{IsTerminal as _, Read as _},
    path::PathBuf,
};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use mustercode_daemon::{agents, environment, platform};
use mustercode_protocol::{
    Client, Content, Event, Item, Kind, Outcome, Overview, Request, Response, Screen, SessionId,
    SessionInfo, SessionSpec, State, TerminalSize, Transcript, own_session,
};

/// Run and watch many coding agents. Without a command, lists the sessions.
#[derive(Parser)]
#[command(name = "mustercode", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Open the window
    Open {
        /// A project to show
        directory: Option<PathBuf>,
    },
    /// Control the background process that owns the sessions
    #[command(subcommand)]
    Daemon(DaemonCommand),
    /// List the sessions
    List {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Start a session, and attach to it if this is a terminal
    New {
        /// The agent speaks the Agent Client Protocol
        #[arg(long)]
        acp: bool,
        #[arg(long)]
        name: Option<String>,
        /// Directory to start in [default: this one]
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Add it to the task of this session, instead of starting a new task
        #[arg(long, value_name = "SESSION")]
        with: Option<String>,
        /// Do not attach
        #[arg(long, short)]
        detach: bool,
        /// What to run [default: your shell]
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Use a session's terminal. Ctrl+] leaves it running
    Attach { session: String },
    /// Print what a session shows
    Read {
        session: String,
        #[arg(long)]
        json: bool,
    },
    /// Type text into a session's terminal, exactly as given
    Send { session: String, text: String },
    /// Give an agent its next prompt
    Prompt {
        session: String,
        /// "-" reads it from standard input
        text: String,
        /// Wait until the agent has finished or needs you
        #[arg(long)]
        wait: bool,
    },
    /// List earlier prompts, newest first
    History {
        /// Only those that contain this
        #[arg(default_value = "")]
        contains: String,
        /// Of every project, not only this one
        #[arg(long)]
        all: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Answer an agent's permission request. `read` shows the choices
    Answer { session: String, request: u64, option: String },
    /// Stop an ACP agent's current turn
    Cancel { session: String },
    /// Wait until an agent is not working, and print its state
    Wait { session: String },
    /// Name a session. Without a name, removes it
    Rename { session: String, name: Option<String> },
    /// Start an exited session again
    Restart { session: String },
    /// End a session's program and forget the session
    Close { session: String },
    #[command(name = agents::HOOK_COMMAND, hide = true)]
    Hook,
    #[command(name = environment::PRINT_COMMAND, hide = true)]
    PrintEnvironment,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Start it in the background
    Start,
    /// End every session's program, and the daemon. They come back on next start
    Stop,
    Status,
    /// Run it in the foreground
    Run,
}

fn main() -> Result<()> {
    match Cli::parse().command.unwrap_or(Command::List { json: false }) {
        Command::Daemon(command) => daemon(command),
        Command::List { json } => {
            let sessions = match Client::connect()? {
                Some(mut client) => sessions(&mut client)?,
                None => vec![],
            };
            match json {
                true => println!("{}", serde_json::to_string_pretty(&sessions)?),
                false => print_sessions(&sessions),
            }
            Ok(())
        }
        Command::New { acp, name, cwd, with, detach, command } => {
            let cwd = std::path::absolute(cwd.unwrap_or(std::env::current_dir()?))?;
            let command = match command.is_empty() {
                true if acp => bail!("give the agent's command"),
                true => vec![platform::default_shell()],
                false => command,
            };
            let attach = !acp && !detach && std::io::stdout().is_terminal();
            let size = match crossterm::terminal::size() {
                Ok((cols, rows)) if attach => TerminalSize { cols, rows },
                _ => TerminalSize::default(),
            };
            let kind = if acp { Kind::Acp } else { Kind::Terminal };
            let task = with.map(|other| find(&other)).transpose()?.map(|(_, info)| info.task);
            let mut client = Client::connect_or_start(&std::env::current_exe()?)?;
            let spec = SessionSpec { kind, command, cwd, name, task };
            let Response::Started { session } = client.call(Request::Start { spec, size })? else {
                bail!("unexpected answer");
            };
            if attach {
                return show(client, session);
            }
            println!("{session}");
            Ok(())
        }
        Command::Attach { session } => {
            let (client, info) = find(&session)?;
            show(client, info.id)
        }
        Command::Read { session, json } => {
            let (mut client, info) = find(&session)?;
            let request = Request::Read { session: info.id };
            let Response::Content(content) = client.call(request)? else {
                bail!("unexpected answer");
            };
            match content {
                _ if json => println!("{}", serde_json::to_string_pretty(&content)?),
                Content::Frame(frame) => {
                    let mut screen = Screen::default();
                    screen.update(frame);
                    println!("{}", screen.text().trim_end());
                }
                Content::Transcript(transcript) => print_transcript(&transcript),
            }
            Ok(())
        }
        Command::Send { session, text } => {
            act(&session, |session| Request::Input { session, data: text })
        }
        Command::Prompt { session, mut text, wait } => {
            if text == "-" {
                text.clear();
                std::io::stdin().read_to_string(&mut text)?;
            }
            let (mut client, before) = find(&session)?;
            if wait && before.kind == Kind::Terminal && before.agent.is_none() {
                bail!("cannot tell when this program has finished");
            }
            client.call(Request::Prompt { session: before.id, text })?;
            if !wait {
                return Ok(());
            }
            let mut worked = false;
            wait_until(client, before.id, |info| {
                worked |= info.state == State::Working;
                let stopped = worked && info.state != State::Working;
                stopped || info.turns > before.turns || info.state == State::NeedsYou
            })
        }
        Command::Open { directory } => open(directory),
        Command::History { contains, all, limit } => {
            let mut client = Client::connect()?.context("the daemon is not running")?;
            let here = std::env::current_dir()?;
            let projects = overview(&mut client)?.projects.into_iter().map(|project| project.path);
            let project = projects
                .filter(|path| here.starts_with(path))
                .max_by_key(|path| path.components().count());
            let project = if all { None } else { Some(project.unwrap_or(here)) };
            let Response::Prompts(prompts) =
                client.call(Request::Prompts { project, contains, limit })?
            else {
                bail!("unexpected answer");
            };
            for prompt in prompts {
                println!("{}\n", safe(&prompt.text));
            }
            Ok(())
        }
        Command::Answer { session, request, option } => {
            act(&session, |session| Request::Answer { session, request, option })
        }
        Command::Cancel { session } => act(&session, |session| Request::Cancel { session }),
        Command::Wait { session } => {
            let (client, info) = find(&session)?;
            wait_until(client, info.id, |info| info.state != State::Working)
        }
        Command::Rename { session, name } => {
            act(&session, |session| Request::Rename { session, name })
        }
        Command::Restart { session } => act(&session, |session| Request::Restart { session }),
        Command::Close { session } => act(&session, |session| Request::Close { session }),
        Command::Hook => {
            // An agent must never fail or wait because of us.
            let _ = hook();
            Ok(())
        }
        Command::PrintEnvironment => environment::print(),
    }
}

fn daemon(command: DaemonCommand) -> Result<()> {
    match command {
        DaemonCommand::Run => mustercode_daemon::run(),
        DaemonCommand::Start => {
            Client::connect_or_start(&std::env::current_exe()?)?;
            Ok(())
        }
        DaemonCommand::Status => {
            match Client::connect()? {
                Some(mut client) => {
                    let count = sessions(&mut client)?.len();
                    println!("running, {count} sessions");
                }
                None => println!("not running"),
            }
            Ok(())
        }
        DaemonCommand::Stop => {
            // Without a greeting, so that this also stops a different version.
            let greeted = own_session().is_some();
            let client = if greeted { Client::connect()? } else { Client::open()? };
            let Some(mut client) = client else {
                println!("not running");
                return Ok(());
            };
            match client.call(Request::Shutdown) {
                // It ends without a goodbye.
                Err(_) if Client::open()?.is_none() => Ok(()),
                Err(error) => Err(error),
                Ok(_) => bail!("unexpected answer"),
            }
        }
    }
}

fn hook() -> Result<()> {
    let session = own_session().context("not in a session")?;
    let input = serde_json::from_reader(std::io::stdin().lock())?;
    let mut client = Client::connect()?.context("no daemon")?;
    client.call(Request::Report { session, report: agents::report_from_hook(&input) })?;
    Ok(())
}

fn show(client: Client, session: SessionId) -> Result<()> {
    let reason = attach::attach(client, session)?;
    println!("[{reason}: session {session}]");
    Ok(())
}

fn act(session: &str, request: impl FnOnce(SessionId) -> Request) -> Result<()> {
    let (mut client, info) = find(session)?;
    client.call(request(info.id))?;
    Ok(())
}

/// Starts the window, which is a program of its own so that this one stays small.
fn open(directory: Option<PathBuf>) -> Result<()> {
    let name = format!("mustercode-window{}", std::env::consts::EXE_SUFFIX);
    let program = std::env::current_exe()?.with_file_name(name);
    let mut command = std::process::Command::new(&program);
    if let Some(directory) = directory {
        let directory = std::path::absolute(directory)?;
        if !directory.is_dir() {
            bail!("{} is not a directory", directory.display());
        }
        command.arg(directory);
    }
    let nowhere = std::process::Stdio::null;
    command.stdin(nowhere()).stdout(nowhere()).stderr(nowhere());
    mustercode_protocol::detach(&mut command);
    command.spawn().with_context(|| format!("could not start {}", program.display()))?;
    Ok(())
}

fn overview(client: &mut Client) -> Result<Overview> {
    match client.call(Request::Watch)? {
        Response::Overview(overview) => Ok(overview),
        _ => bail!("unexpected answer"),
    }
}

fn sessions(client: &mut Client) -> Result<Vec<SessionInfo>> {
    Ok(overview(client)?.sessions)
}

/// Finds a session by its number or its name.
fn find(wanted: &str) -> Result<(Client, SessionInfo)> {
    let mut client = Client::connect()?.context("the daemon is not running")?;
    let sessions = sessions(&mut client)?;
    let number = wanted.parse().ok();
    if let Some(info) = sessions.iter().find(|info| Some(info.id) == number) {
        return Ok((client, info.clone()));
    }
    let mut named = sessions.into_iter().filter(|info| info.name.as_deref() == Some(wanted));
    match (named.next(), named.next()) {
        (Some(info), None) => Ok((client, info)),
        (Some(_), Some(_)) => bail!("several sessions are named {wanted}; use the number"),
        (None, _) => bail!("no session {wanted}"),
    }
}

fn wait_until(
    mut client: Client,
    session: SessionId,
    mut enough: impl FnMut(&SessionInfo) -> bool,
) -> Result<()> {
    let mut sessions = sessions(&mut client)?;
    loop {
        let info = sessions.iter().find(|info| info.id == session);
        let info = info.context("the session was closed")?;
        if enough(info) || info.state == State::Exited {
            println!("{}", info.state.label());
            return Ok(());
        }
        sessions = loop {
            if let Event::Overview(overview) = client.receiver.event()? {
                break overview.sessions;
            }
        };
    }
}

fn print_sessions(sessions: &[SessionInfo]) {
    if sessions.is_empty() {
        println!("No sessions. Start one with `mustercode new claude`.");
        return;
    }
    println!("{:>3}  {:<9}  {:<9}  {:<32}  DIRECTORY", "ID", "STATE", "AGENT", "TITLE");
    for info in sessions {
        let title: String = safe(&info.label()).chars().take(32).collect();
        let agent = info.agent.as_deref().unwrap_or("-");
        let cwd = safe(&info.cwd.to_string_lossy());
        println!("{:>3}  {:<9}  {agent:<9}  {title:<32}  {cwd}", info.id, info.state.label());
        if info.unattended == Some(true) {
            println!("     acts without asking");
        }
        if let Some(note) = &info.note {
            println!("     {}", safe(note));
        }
    }
}

fn print_transcript(transcript: &Transcript) {
    for (_, item) in &transcript.changes {
        let text = match item {
            Item::User(text) => format!("> {text}"),
            Item::Agent(text) => text.clone(),
            Item::Thought(text) => format!("(thinking) {text}"),
            Item::Tool { title, status, .. } => format!("[{status}] {title}"),
            Item::Note(text) => format!("! {text}"),
            Item::Permission { request, title, options, outcome } => match outcome {
                Outcome::Waiting => {
                    let options = options.iter().map(|o| format!("\n    {}: {}", o.id, o.name));
                    format!("? request {request}: {title}{}", options.collect::<String>())
                }
                Outcome::Chosen(option) => format!("? {title}: {option}"),
                Outcome::Cancelled => format!("? {title}: cancelled"),
            },
        };
        println!("{}\n", safe(&text));
    }
}

/// An agent's text must not be able to control the user's terminal.
fn safe(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

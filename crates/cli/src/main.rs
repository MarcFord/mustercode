//! The `mustercode` command: runs the daemon, and controls it from a terminal.

mod attach;
mod forge;
mod keys;

use std::{
    io::{IsTerminal as _, Read as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use mustercode_daemon::{agents, environment, platform};
use mustercode_protocol::{
    Against, CHAIN_LIMIT, CheckState, Client, Content, Event, Extension, Item, Kind, Leftover,
    Message, Outcome, Overview, Project, Proposal, Request, Response, Screen, Search, SessionId,
    SessionInfo, SessionSpec, State, TaskId, TerminalSize, TopicId, TopicKind, Transcript,
    own_session,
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
        /// Give it a git worktree of its own [default for agents]
        #[arg(long, conflicts_with_all = ["here", "with"])]
        worktree: bool,
        /// Let it work in this folder, not in a worktree of its own
        #[arg(long)]
        here: bool,
        /// Start a task about this issue, which becomes the draft of its prompt
        #[arg(long, value_name = "NUMBER", conflicts_with_all = ["here", "with"])]
        issue: Option<u64>,
        /// Start a task with the commits of this merge or pull request
        #[arg(long, visible_alias = "pr", value_name = "NUMBER",
              conflicts_with_all = ["here", "with", "issue"])]
        mr: Option<u64>,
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
    /// List the other agents in this project. Inside a session, `prompt` sends
    /// them a message, `wait` waits for them and `read` shows what they did
    Peers,
    /// List what the agents of this project told each other, newest first
    Messages {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Send a message between agents that was held back. `messages` shows them
    Release { message: u64 },
    /// Drop a message between agents that was held back
    Discard { message: u64 },
    /// Set how often this project's agents may prompt each other after a prompt
    /// of yours. 0 is never. Without a number, prints it
    Chains { limit: Option<u32> },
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
    /// List the tasks and where their files are
    Tasks,
    /// Print what a task has changed
    Diff {
        task: TaskId,
        /// Only what is staged
        #[arg(long)]
        staged: bool,
    },
    /// Commit everything that a task has changed
    Commit {
        task: TaskId,
        #[arg(long, short)]
        message: String,
    },
    /// Merge what is new in the base branch into a task's branch
    Update { task: TaskId },
    /// Move the base branch to a task's branch
    Land { task: TaskId },
    /// Close a task and remove its worktree
    Finish {
        task: TaskId,
        /// Leave its worktree and branch where they are
        #[arg(long, conflicts_with = "discard")]
        keep: bool,
        /// Remove them, even with work that is not committed or merged
        #[arg(long)]
        discard: bool,
    },
    /// Give this project's new tasks a copy of ignored files, such as `.env`
    ///
    /// Agents can read the copies. A task for a merge request gets none. Without
    /// files, prints which ones are copied.
    Copies {
        /// All of them, as seen from the project's top folder
        files: Vec<String>,
        /// Copy no files any more
        #[arg(long, conflicts_with = "files")]
        none: bool,
    },
    /// List this project's issues on GitHub or GitLab
    Issues {
        #[command(flatten)]
        search: SearchArguments,
    },
    /// Print an issue and its comments
    Issue { number: u64 },
    /// List this project's merge or pull requests
    #[command(visible_alias = "prs")]
    Mrs {
        #[command(flatten)]
        search: SearchArguments,
    },
    /// Print a merge or pull request, its pipeline and its comments
    #[command(visible_alias = "pr")]
    Mr { number: u64 },
    /// Push a task's branch and open a merge or pull request for it
    Propose {
        task: TaskId,
        /// [default: from the issue or the commits]
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        draft: bool,
    },
    /// Send a task's new commits to the server
    Push { task: TaskId },
    /// Print the newest pipeline, and fail if it failed
    Pipeline {
        /// [default: the project's default branch]
        #[arg(long)]
        branch: Option<String>,
    },
    /// Print the end of a job's log. `mr` and `pipeline` show its number
    Log { job: String },
    /// List the pages of this project's wiki, or print one
    Wiki { page: Option<String> },
    /// Add languages and themes, or remove them
    #[command(subcommand)]
    Extension(ExtensionCommand),
    #[command(name = agents::HOOK_COMMAND, hide = true)]
    Hook,
    #[command(name = environment::PRINT_COMMAND, hide = true)]
    PrintEnvironment,
}

#[derive(clap::Args)]
struct SearchArguments {
    /// Only those that contain this
    #[arg(default_value = "")]
    contains: String,
    /// The closed ones
    #[arg(long)]
    closed: bool,
    /// Only those assigned to you
    #[arg(long)]
    mine: bool,
}

#[derive(Subcommand)]
enum ExtensionCommand {
    /// List those that are installed, and what they do
    List,
    /// Show what an extension does, and add it if you agree. The same again
    /// brings it up to date
    Add {
        /// A folder, or the address of a git repository
        source: String,
        /// Do not ask
        #[arg(long)]
        yes: bool,
    },
    Remove {
        name: String,
    },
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
        Command::New { acp, name, cwd, with, worktree, here, issue, mr, detach, command } => {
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
            let agent = acp || agents::identify(&command).is_some();
            let worktree = worktree || (agent && !here);
            let mut client = Client::connect_or_start(&std::env::current_exe()?)?;
            let spec = SessionSpec { kind, command, cwd, name, task };
            let topic = issue.map(TopicId::issue).or(mr.map(TopicId::merge));
            let start = Request::Start { spec, size, worktree, topic };
            let Response::Started { session } = client.call(start)? else {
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
            wait_until(client, before.clone(), |info| {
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
                .filter(|path| is_in(&here, path))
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
            wait_until(client, info, |info| info.state != State::Working)
        }
        Command::Rename { session, name } => {
            act(&session, |session| Request::Rename { session, name })
        }
        Command::Restart { session } => act(&session, |session| Request::Restart { session }),
        Command::Close { session } => act(&session, |session| Request::Close { session }),
        Command::Tasks => {
            let mut client = Client::connect()?.context("the daemon is not running")?;
            for task in overview(&mut client)?.tasks {
                let branch = task.worktree.as_ref().map_or("shared", |tree| &tree.branch);
                let name = task.name.as_deref().unwrap_or("-");
                let folder = task.folder().to_string_lossy();
                println!("{:>3}  {}  {}  {}", task.id, safe(name), safe(branch), safe(&folder));
            }
            Ok(())
        }
        Command::Diff { task, staged } => {
            let against = if staged { Against::Staged } else { Against::Base };
            let Response::Changes(changes) = ask(Request::Changes { task, against })? else {
                bail!("unexpected answer");
            };
            for path in &changes.conflicts {
                println!("conflict: {}", safe(path));
            }
            print!("{}", safe(&changes.patch));
            if changes.cut {
                bail!("the rest was too long to show");
            }
            Ok(())
        }
        Command::Commit { task, message } => {
            ask(Request::Commit { task, message, all: true }).map(drop)
        }
        Command::Update { task } => {
            ask(Request::Update { task })?;
            let against = Against::Staged;
            match ask(Request::Changes { task, against })? {
                Response::Changes(changes) if !changes.conflicts.is_empty() => {
                    bail!("resolve the conflicts in {}", safe(&changes.conflicts.join(", ")))
                }
                _ => Ok(()),
            }
        }
        Command::Land { task } => ask(Request::Land { task }).map(drop),
        Command::Finish { task, keep, discard } => {
            let leftover = match (keep, discard) {
                (true, _) => Leftover::Keep,
                (_, true) => Leftover::Discard,
                _ => Leftover::Refuse,
            };
            ask(Request::CloseTask { task, leftover })
                .context("not closed; --keep leaves its files, and --discard removes them")
                .map(drop)
        }
        Command::Issues { search } => topics(TopicKind::Issue, search),
        Command::Mrs { search } => topics(TopicKind::Merge, search),
        Command::Issue { number } => topic(TopicId::issue(number)),
        Command::Mr { number } => topic(TopicId::merge(number)),
        Command::Propose { task, title, text, draft } => {
            let suggested = match ask(Request::Proposal { task })? {
                Response::Proposal(proposal) => proposal,
                Response::Topic(found) => bail!("the task has {found} already"),
                _ => bail!("unexpected answer"),
            };
            let proposal = Proposal {
                title: title.unwrap_or(suggested.title),
                text: text.unwrap_or(suggested.text),
            };
            let Response::Topic(made) = ask(Request::Propose { task, proposal, draft })? else {
                bail!("unexpected answer");
            };
            println!("{made}");
            Ok(())
        }
        Command::Extension(command) => extension(command),
        Command::Peers => peers(),
        Command::Messages { limit } => {
            let project = std::env::current_dir()?;
            let Response::Messages(messages) = ask(Request::Messages { project, limit })? else {
                bail!("unexpected answer");
            };
            for message in &messages {
                let (from, to) = (safe(&message.sender), safe(&message.receiver));
                let Message { id, depth, fate, .. } = message;
                println!("{id}  {from} to {to}  {}, step {depth}", fate.label());
                message.text.lines().for_each(|line| println!("    {}", safe(line)));
            }
            Ok(())
        }
        Command::Release { message } => ask(Request::Release { message, send: true }).map(drop),
        Command::Discard { message } => ask(Request::Release { message, send: false }).map(drop),
        Command::Chains { limit } => {
            let here = std::env::current_dir()?;
            if limit.is_some() {
                return ask(Request::SetChainLimit { project: here, limit }).map(drop);
            }
            let mut client = Client::connect()?.context("the daemon is not running")?;
            let project = project_at(&overview(&mut client)?, &here);
            println!("{}", project.and_then(|project| project.chain_limit).unwrap_or(CHAIN_LIMIT));
            Ok(())
        }
        Command::Push { task } => ask(Request::Push { task }).map(drop),
        Command::Copies { files, none } => {
            let project = std::env::current_dir()?;
            if none || !files.is_empty() {
                return ask(Request::SetCopies { project, files }).map(drop);
            }
            let Response::Overview(overview) = ask(Request::Watch)? else {
                bail!("unexpected answer");
            };
            project_at(&overview, &project)
                .iter()
                .flat_map(|found| &found.copies)
                .for_each(|file| println!("{}", safe(file)));
            Ok(())
        }
        Command::Pipeline { branch } => {
            let project = std::env::current_dir()?;
            let Response::Checks(checks) = ask(Request::Checks { project, branch })? else {
                bail!("unexpected answer");
            };
            forge::print_checks(&checks);
            match checks.state {
                Some(CheckState::Failed) => bail!("the pipeline failed"),
                _ => Ok(()),
            }
        }
        Command::Log { job } => {
            let project = std::env::current_dir()?;
            let Response::Text(log) = ask(Request::CheckLog { project, check: job })? else {
                bail!("unexpected answer");
            };
            print!("{}", safe(&log));
            Ok(())
        }
        Command::Wiki { page } => {
            let project = std::env::current_dir()?;
            let Response::Wiki(wiki) = ask(Request::Wiki { project })? else {
                bail!("unexpected answer");
            };
            let Some(page) = page else {
                wiki.pages.iter().for_each(|page| println!("{}", safe(page)));
                return Ok(());
            };
            let is = |name: &&String| {
                **name == page || name.rsplit_once('.').is_some_and(|(name, _)| name == page)
            };
            let name = wiki.pages.iter().find(is).context("the wiki has no such page")?;
            print!("{}", safe(&std::fs::read_to_string(wiki.folder.join(name))?));
            Ok(())
        }
        Command::Hook => {
            // An agent must never fail or wait because of us.
            let _ = hook();
            Ok(())
        }
        Command::PrintEnvironment => environment::print(),
    }
}

fn print_extension(extension: &Extension) {
    println!("{}  {}", extension.name, safe(&extension.description));
    extension.effects().iter().for_each(|effect| println!("    {}", safe(effect)));
}

fn extension(command: ExtensionCommand) -> Result<()> {
    let mut client = Client::connect_or_start(&std::env::current_exe()?)?;
    match command {
        ExtensionCommand::List => {
            let Response::Extensions(all) = client.call(Request::Extensions)? else {
                bail!("unexpected answer");
            };
            all.iter().for_each(print_extension);
        }
        ExtensionCommand::Add { source, yes } => {
            let source = match Path::new(&source).is_dir() {
                true => std::path::absolute(source)?.to_string_lossy().into_owned(),
                false => source,
            };
            let request = Request::InspectExtension { source: source.clone() };
            let Response::Extension(agreed) = client.call(request)? else {
                bail!("unexpected answer");
            };
            print_extension(&agreed);
            if !yes {
                if !std::io::stdin().is_terminal() {
                    bail!("not added; use --yes if you agree with this");
                }
                eprint!("Add it? [y/N] ");
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes") {
                    bail!("not added");
                }
            }
            client.call(Request::AddExtension { source, agreed })?;
        }
        ExtensionCommand::Remove { name } => {
            client.call(Request::RemoveExtension { name })?;
        }
    }
    Ok(())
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

fn ask(request: Request) -> Result<Response> {
    Client::connect()?.context("the daemon is not running")?.call(request)
}

fn topics(kind: TopicKind, search: SearchArguments) -> Result<()> {
    let SearchArguments { contains, closed, mine } = search;
    let (project, search) = (std::env::current_dir()?, Search { contains, closed, mine });
    let Response::Topics(topics) = ask(Request::Topics { project, kind, search })? else {
        bail!("unexpected answer");
    };
    forge::print_topics(&topics);
    Ok(())
}

fn topic(topic: TopicId) -> Result<()> {
    let project = std::env::current_dir()?;
    let Response::Discussion(found) = ask(Request::Topic { project, topic })? else {
        bail!("unexpected answer");
    };
    forge::print_discussion(&found);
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
    // The tool can be a link into the folder where both are.
    let program = std::env::current_exe()?.canonicalize()?.with_file_name(name);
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

/// `info` is what the client was told first. Asking again would give an answer
/// that is newer than events which are still to be read.
fn wait_until(
    mut client: Client,
    mut info: SessionInfo,
    mut enough: impl FnMut(&SessionInfo) -> bool,
) -> Result<()> {
    while !enough(&info) && info.state != State::Exited {
        if let Event::Overview(overview) = client.receiver.event()? {
            let same = overview.sessions.into_iter().find(|other| other.id == info.id);
            info = same.context("the session was closed")?;
        }
    }
    println!("{}", info.state.label());
    Ok(())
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

/// The project of a folder: the innermost one, if one is in another.
fn project_at(overview: &Overview, folder: &Path) -> Option<Project> {
    let holding = overview.projects.iter().filter(|project| is_in(folder, &project.path));
    holding.max_by_key(|project| project.path.as_os_str().len()).cloned()
}

fn peers() -> Result<()> {
    let mut client = Client::connect()?.context("the daemon is not running")?;
    let overview = overview(&mut client)?;
    let own = own_session();
    let task = |id| overview.tasks.iter().find(|task| task.id == id);
    let inside = overview.sessions.iter().find(|session| Some(session.id) == own);
    let project = match inside.and_then(|session| task(session.task)) {
        Some(task) => Some(task.project.clone()),
        None => project_at(&overview, &std::env::current_dir()?).map(|project| project.path),
    };
    let agents = overview.sessions.iter().filter(|session| {
        (session.agent.is_some() || session.kind == Kind::Acp)
            && Some(session.id) != own
            && task(session.task).map(|task| &task.project) == project.as_ref()
    });
    let agents: Vec<SessionInfo> = agents.cloned().collect();
    match agents.is_empty() {
        true => println!("No other agents in this project."),
        false => print_sessions(&agents),
    }
    Ok(())
}

/// Links and the short names of Windows give a folder more than one name.
fn is_in(folder: &Path, project: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    real(folder).starts_with(real(project))
}

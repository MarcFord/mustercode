//! Talks to clients over the socket.

use std::{
    collections::{BTreeMap, VecDeque},
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Write as _},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{
    Call, Event, Listener, PROTOCOL, Paths, Request, Response, ServerMessage, SessionId, Stream,
    TaskId, receive, send,
};
use serde_json::Value;

use crate::{
    core::{Daemon, Position},
    lock,
};

/// The least time between two updates of what a client shows.
const FRAME: Duration = Duration::from_millis(15);
/// The same while the user only watches. Each update makes a window draw, which
/// costs about the same however little changed.
const WATCHED_FRAME: Duration = Duration::from_millis(50);
/// How long after a key or a scroll updates come at full speed.
const ACTIVE: Duration = Duration::from_millis(500);
/// A client that asks this much without reading the answers is broken.
const MAX_REPLIES: usize = 1000;

/// Runs the daemon until it is told to stop.
pub fn run() -> Result<()> {
    let paths = Paths::find()?;
    paths.create()?;
    let _lock = only_one(&paths)?;
    crate::open_log(&paths)?;
    let socket = paths.socket();
    // We hold the lock, so nobody is using a socket that is still there.
    let _ = std::fs::remove_file(&socket);
    let listener = Listener::bind(&socket).context("could not open the socket")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    let daemon = Daemon::new(paths)?;
    ctrlc::set_handler({
        let daemon = daemon.clone();
        move || stop(&daemon)
    })?;
    daemon.begin();
    crate::log(format_args!("started, version {}", env!("CARGO_PKG_VERSION")));
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let daemon = daemon.clone();
                std::thread::spawn(move || serve(&daemon, stream));
            }
            Err(error) => {
                crate::log(format_args!("could not accept a client: {error}"));
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn only_one(paths: &Paths) -> Result<File> {
    let file = OpenOptions::new().write(true).create(true).truncate(false).open(paths.lock())?;
    file.try_lock().ok().context("the daemon is already running")?;
    Ok(file)
}

fn stop(daemon: &Daemon) -> ! {
    daemon.stop();
    let _ = std::fs::remove_file(daemon.paths.socket());
    crate::log(format_args!("stopped"));
    std::process::exit(0);
}

/// Everyone who is connected.
#[derive(Default)]
pub struct Clients(Mutex<Vec<Arc<Client>>>);

/// What a client has yet to be sent. It holds that something changed, not
/// what, so a slow client skips states instead of falling behind.
#[derive(Default)]
struct Client {
    pending: Mutex<Pending>,
    wake: Condvar,
    /// Tells apart who has a file open.
    number: u64,
}

#[derive(Default)]
struct Pending {
    closed: bool,
    replies: VecDeque<ServerMessage>,
    watching: bool,
    overview_changed: bool,
    /// The session that the user has in front of them.
    looking: Option<SessionId>,
    /// When the user last did something that changes what a session shows.
    acted: Option<Instant>,
    attached: BTreeMap<SessionId, Attachment>,
    /// Only the newest ones of each file.
    problems: BTreeMap<(TaskId, String), Value>,
}

#[derive(Default)]
struct Attachment {
    /// The id of the request, which tells two attachments apart.
    call: u64,
    changed: bool,
    position: Position,
}

struct Work {
    replies: VecDeque<ServerMessage>,
    overview: bool,
    content: Vec<(SessionId, u64, Position)>,
    problems: BTreeMap<(TaskId, String), Value>,
}

impl Clients {
    pub fn are_looking_at(&self, session: SessionId) -> bool {
        lock(&self.0).iter().any(|client| lock(&client.pending).looking == Some(session))
    }

    pub fn overview_changed(&self) {
        for client in lock(&self.0).iter() {
            client.update(|pending| pending.overview_changed = pending.watching);
        }
    }

    pub fn content_changed(&self, session: SessionId) {
        for client in lock(&self.0).iter() {
            // Called for every piece of output, so wake nobody without need.
            if let Some(attachment) = lock(&client.pending).attached.get_mut(&session)
                && !std::mem::replace(&mut attachment.changed, true)
            {
                client.wake.notify_one();
            }
        }
    }
}

impl Client {
    fn update(&self, change: impl FnOnce(&mut Pending)) {
        change(&mut lock(&self.pending));
        self.wake.notify_one();
    }

    /// Returns how many answers wait to be sent.
    fn reply(&self, id: u64, result: Result<Response>) -> usize {
        let result = result.map_err(|error| format!("{error:#}"));
        let mut waiting = 0;
        self.update(|pending| {
            pending.replies.push_back(ServerMessage::Reply { id, result });
            waiting = pending.replies.len();
        });
        waiting
    }

    /// Waits after an update, so that the next one holds more. Ends early for an
    /// answer, and when the user does something.
    fn rest(&self) {
        std::thread::sleep(FRAME);
        let watched = |pending: &mut Pending| {
            let active = pending.acted.is_some_and(|acted| acted.elapsed() < ACTIVE);
            !pending.closed && pending.replies.is_empty() && !active
        };
        let more = WATCHED_FRAME - FRAME;
        drop(self.wake.wait_timeout_while(lock(&self.pending), more, watched));
    }

    /// Waits until there is something to send. `None` once the client is gone.
    fn next(&self) -> Option<Work> {
        let idle = |pending: &mut Pending| {
            !pending.closed
                && pending.replies.is_empty()
                && !pending.overview_changed
                && pending.problems.is_empty()
                && !pending.attached.values().any(|attachment| attachment.changed)
        };
        let mut pending = self.wake.wait_while(lock(&self.pending), idle).ok()?;
        if pending.closed {
            return None;
        }
        let changed = pending.attached.iter_mut().filter(|(_, attachment)| attachment.changed);
        let content = changed.map(|(id, attachment)| {
            attachment.changed = false;
            (*id, attachment.call, std::mem::take(&mut attachment.position))
        });
        Some(Work {
            content: content.collect(),
            overview: std::mem::take(&mut pending.overview_changed),
            replies: std::mem::take(&mut pending.replies),
            problems: std::mem::take(&mut pending.problems),
        })
    }
}

fn serve(daemon: &Arc<Daemon>, stream: Stream) {
    let Ok(output) = stream.try_clone() else {
        return;
    };
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let client = Arc::new(Client { number, ..Client::default() });
    lock(&daemon.clients.0).push(client.clone());
    let writer = std::thread::spawn({
        let (daemon, client) = (daemon.clone(), client.clone());
        move || {
            let _ = write(&daemon, &client, &output);
            // Also ends the reader below.
            let _ = output.shutdown(std::net::Shutdown::Both);
        }
    });
    if let Err(error) = read(daemon, &client, &stream) {
        // The error of a damaged message could quote what is in it.
        let _ = error;
        crate::log(format_args!("disconnected a client that sent an invalid message"));
    }
    client.update(|pending| pending.closed = true);
    daemon.languages.leave(client.number);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = writer.join();
    lock(&daemon.clients.0).retain(|other| !Arc::ptr_eq(other, &client));
}

fn write(daemon: &Daemon, client: &Client, stream: &Stream) -> Result<()> {
    let mut output = BufWriter::new(stream);
    while let Some(work) = client.next() {
        for reply in work.replies {
            send(&mut output, &reply)?;
        }
        if work.overview {
            send(&mut output, &ServerMessage::Event(Event::Overview(daemon.overview())))?;
        }
        for ((task, path), problems) in work.problems {
            let event = Event::Problems { task, path, problems };
            send(&mut output, &ServerMessage::Event(event))?;
        }
        let limit = !work.content.is_empty();
        for (session, call, position) in work.content {
            // It may have been closed in the meantime.
            let Ok((content, position)) = daemon.content(session, position) else {
                continue;
            };
            client.update(|pending| {
                if let Some(attachment) = pending.attached.get_mut(&session)
                    && attachment.call == call
                {
                    attachment.position = position;
                }
            });
            send(&mut output, &ServerMessage::Event(Event::Content { session, content }))?;
        }
        output.flush()?;
        if limit {
            client.rest();
        }
    }
    Ok(())
}

fn read(daemon: &Arc<Daemon>, client: &Arc<Client>, stream: &Stream) -> Result<()> {
    let mut input = BufReader::new(stream);
    let mut greeted = false;
    let mut caller = None;
    while let Some(Call { id, request }) = receive(&mut input)? {
        if matches!(
            request,
            Request::Input { .. } | Request::Scroll { .. } | Request::Resize { .. }
        ) {
            client.update(|pending| pending.acted = Some(Instant::now()));
        }
        let result = match &request {
            Request::Hello { protocol, session } => {
                greeted = *protocol == PROTOCOL;
                caller = *session;
                match greeted {
                    true => Ok(Response::Hello {
                        protocol: PROTOCOL,
                        version: env!("CARGO_PKG_VERSION").into(),
                        pid: std::process::id(),
                    }),
                    false => Err(anyhow::anyhow!(
                        "the running daemon is a different version; \
                         run `mustercode daemon stop` to replace it"
                    )),
                }
            }
            // Works for every version, or a new one could never replace an old one.
            Request::Shutdown if !greeted && caller.is_none() => {
                handle(daemon, client, None, id, request)
            }
            _ if !greeted => bail!("the first message was not a greeting"),
            _ if request.is_slow() => {
                let (daemon, client) = (daemon.clone(), client.clone());
                std::thread::spawn(move || {
                    let result = handle(&daemon, &client, caller, id, request);
                    client.reply(id, result);
                });
                continue;
            }
            _ => handle(daemon, client, caller, id, request),
        };
        if client.reply(id, result) > MAX_REPLIES {
            bail!("the client does not read its answers");
        }
    }
    Ok(())
}

/// `caller` is the session that the client runs in.
fn handle(
    daemon: &Arc<Daemon>,
    client: &Arc<Client>,
    caller: Option<SessionId>,
    id: u64,
    request: Request,
) -> Result<Response> {
    if let Some(caller) = caller {
        // Agents may prompt each other, but only by way of a message, which is
        // written down and counted.
        if let Request::Prompt { session, text } = request {
            daemon.message(caller, session, &text)?;
            return Ok(Response::Done);
        }
        let own_report = matches!(&request, Request::Report { session, .. } if *session == caller);
        if !request.observes() && !own_report {
            bail!("programs inside a session may not control sessions");
        }
    }
    match request {
        Request::Hello { .. } => bail!("already greeted"),
        Request::Watch => {
            client.update(|pending| pending.watching = true);
            return Ok(Response::Overview(daemon.overview()));
        }
        Request::Start { spec, size, worktree, topic } => {
            let session = daemon.start(spec, size, worktree, topic)?;
            return Ok(Response::Started { session });
        }
        Request::Read { session } => {
            return Ok(Response::Content(daemon.content(session, Position::default())?.0));
        }
        Request::Attach { session } => {
            daemon.content(session, Position::default())?;
            let attachment = Attachment { call: id, changed: true, position: Position::default() };
            client.update(|pending| {
                pending.attached.insert(session, attachment);
            });
        }
        Request::Detach { session } => {
            client.update(|pending| {
                pending.attached.remove(&session);
            });
        }
        Request::Input { session, data } => daemon.input(session, data)?,
        Request::Resize { session, size } => daemon.resize(session, size)?,
        Request::Scroll { session, lines } => daemon.scroll(session, lines)?,
        Request::Prompt { session, text } => daemon.prompt(session, text)?,
        Request::Answer { session, request, option } => daemon.answer(session, request, option)?,
        Request::Cancel { session } => daemon.cancel(session)?,
        Request::Seen { session } => daemon.seen(session)?,
        Request::Report { session, report } => daemon.report(session, report)?,
        Request::Rename { session, name } => daemon.rename(session, name)?,
        Request::RenameTask { task, name } => daemon.rename_task(task, name)?,
        Request::CloseTask { task, leftover } => daemon.close_task(task, leftover)?,
        Request::Unfinished { task } => return Ok(Response::Unfinished(daemon.unfinished(task)?)),
        Request::Changes { task, against } => {
            return Ok(Response::Changes(daemon.changes(task, &against)?));
        }
        Request::Apply { task, patch, staged, reverse } => {
            daemon.apply(task, &patch, staged, reverse)?;
        }
        Request::Stage { task, paths, staged } => daemon.stage(task, &paths, staged)?,
        Request::Commit { task, message, all } => daemon.commit(task, &message, all)?,
        Request::Log { task, limit } => return Ok(Response::Log(daemon.log(task, limit)?)),
        Request::Branches { task } => return Ok(Response::Branches(daemon.branches(task)?)),
        Request::Files { task } => return Ok(Response::Files(daemon.files(task)?)),
        Request::SwitchBranch { task, branch, create } => {
            daemon.switch_branch(task, &branch, create)?;
        }
        Request::Update { task } => daemon.update_task(task)?,
        Request::AbortMerge { task } => daemon.abort_merge(task)?,
        Request::Land { task } => daemon.land(task)?,
        Request::SetReview { task, review } => daemon.set_review(task, review)?,
        Request::SendComments { task, session } => daemon.send_comments(task, session)?,
        Request::Topics { project, kind, search } => {
            return Ok(Response::Topics(daemon.topics(&project, kind, &search)?));
        }
        Request::Topic { project, topic } => {
            return Ok(Response::Discussion(Box::new(daemon.topic(&project, topic)?)));
        }
        Request::NewIssue { project, title, text } => {
            return Ok(Response::Topic(daemon.new_issue(&project, &title, &text)?));
        }
        Request::ChangeTopic { project, topic, change } => {
            daemon.change_topic(&project, topic, &change)?;
        }
        Request::Brief { project, about } => {
            return Ok(Response::Text(daemon.brief(&project, &about)?));
        }
        Request::Proposal { task } => {
            return Ok(match daemon.proposal(task)? {
                Ok(found) => Response::Topic(found),
                Err(proposal) => Response::Proposal(proposal),
            });
        }
        Request::Propose { task, proposal, draft } => {
            return Ok(Response::Topic(daemon.propose(task, &proposal, draft)?));
        }
        Request::Push { task } => daemon.push(task)?,
        Request::SendReview { task } => daemon.send_review(task)?,
        Request::Checks { project, branch } => {
            return Ok(Response::Checks(daemon.checks(&project, branch.as_deref())?));
        }
        Request::CheckLog { project, check } => {
            return Ok(Response::Text(daemon.check_log(&project, &check)?));
        }
        Request::RunCheck { project, check } => daemon.run_check(&project, &check)?,
        Request::Pull { project } => daemon.pull(&project)?,
        Request::Wiki { project } => return Ok(Response::Wiki(daemon.wiki(&project)?)),
        Request::PublishWiki { project } => daemon.publish_wiki(&project)?,
        Request::OpenProject { path } => daemon.open_project(&path)?,
        Request::CloseProject { path } => daemon.close_project(&path)?,
        Request::Ignored { project } => return Ok(Response::Files(daemon.ignored(&project)?)),
        Request::SetCopies { project, files } => daemon.set_copies(&project, files)?,
        Request::Help { task, path, trusted } => {
            return Ok(Response::Help(daemon.help(task, &path, trusted)?));
        }
        Request::OpenDocument { task, path, text } => {
            let (client, name) = (Arc::downgrade(client), path.clone());
            let number = client.upgrade().map_or(0, |client| client.number);
            let tell = Arc::new(move |problems| {
                if let Some(client) = client.upgrade() {
                    let key = (task, name.clone());
                    client.update(|pending| drop(pending.problems.insert(key, problems)));
                }
            });
            daemon.open_document(task, &path, number, &text, tell)?;
        }
        Request::ChangeDocument { task, path, edits } => {
            daemon.change_document(task, &path, client.number, &edits)?;
        }
        Request::SavedDocument { task, path } => {
            daemon.saved_document(task, &path, client.number)?;
        }
        Request::CloseDocument { task, path } => {
            daemon.close_document(task, &path, client.number)?;
        }
        Request::FilesChanged { task } => daemon.files_changed(task)?,
        Request::SetBreakpoints { task, path, lines } => {
            daemon.set_breakpoints(task, &path, lines)?;
        }
        Request::Debug { task, path, arguments } => daemon.debug(task, path, arguments)?,
        Request::DebugStep { task, step } => daemon.debuggers.step(task, step)?,
        Request::DebugOutput { task, from } => {
            let (text, end) = daemon.debuggers.output(task, from)?;
            return Ok(Response::DebugOutput { text, end });
        }
        Request::AskDebugger { task, method, params } => {
            return Ok(Response::Answer(daemon.debuggers.ask(task, &method, params)?));
        }
        Request::AskLanguage { task, path, method, params } => {
            let answer = daemon.ask_language(task, &path, &method, params)?;
            return Ok(Response::Answer(answer));
        }
        Request::Look { session } => {
            client.update(|pending| pending.looking = session);
            if let Some(session) = session {
                daemon.seen(session)?;
            }
        }
        Request::Agents => return Ok(Response::Agents(daemon.agents())),
        Request::SetDraft { session, text } => daemon.set_draft(session, text)?,
        Request::Draft { session } => return Ok(Response::Text(daemon.draft(session)?)),
        Request::Prompts { project, contains, limit } => {
            return Ok(Response::Prompts(daemon.prompts(project.as_deref(), &contains, limit)));
        }
        Request::Messages { project, limit } => {
            return Ok(Response::Messages(daemon.messages(&project, limit)));
        }
        Request::Release { message, send } => daemon.release(message, send)?,
        Request::SetChainLimit { project, limit } => daemon.set_chain_limit(&project, limit)?,
        Request::Extensions => return Ok(Response::Extensions(daemon.paths.extensions())),
        Request::InspectExtension { source } => {
            return Ok(Response::Extension(daemon.inspect_extension(&source)?));
        }
        Request::AddExtension { source, agreed } => daemon.add_extension(&source, &agreed)?,
        Request::RemoveExtension { name } => daemon.paths.remove_extension(&name)?,
        Request::Restart { session } => daemon.restart(session)?,
        Request::Close { session } => daemon.close(session)?,
        // The client sees the connection close once everything has ended.
        Request::Shutdown => stop(daemon),
    }
    Ok(Response::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rests(client: &Client) -> Duration {
        let start = Instant::now();
        client.rest();
        start.elapsed()
    }

    /// A busy computer can make any wait longer, but not all of them.
    fn is_short(mut rest: impl FnMut() -> Duration) -> bool {
        (0..50).any(|_| rest() < WATCHED_FRAME)
    }

    #[test]
    fn updates_are_rarer_while_the_user_only_watches() {
        let client = Client::default();
        assert!(rests(&client) >= WATCHED_FRAME - Duration::from_millis(1));
        assert!(is_short(|| {
            client.update(|pending| pending.acted = Some(Instant::now()));
            rests(&client)
        }));
    }

    #[test]
    fn an_answer_does_not_wait_for_the_next_update() {
        let client = Client::default();
        client.reply(1, Ok(Response::Done));
        assert!(is_short(|| rests(&client)));
    }
}

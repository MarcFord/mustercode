//! A blocking connection to the daemon.

use std::{
    collections::VecDeque,
    io::{BufReader, Write as _},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use crate::{
    Call, Event, PROTOCOL, Paths, Request, Response, SESSION_VARIABLE, ServerMessage, SessionId,
    Stream, connect, detach, receive, send,
};
use anyhow::{Context as _, Result, anyhow, bail};

const START_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Client {
    pub sender: Sender,
    pub receiver: Receiver,
}

pub struct Sender {
    stream: Stream,
    last_id: u64,
}

pub struct Receiver {
    reader: BufReader<Stream>,
    /// Arrived while waiting for a reply.
    events: VecDeque<Event>,
}

/// The session this program runs in.
pub fn own_session() -> Option<SessionId> {
    std::env::var(SESSION_VARIABLE).ok()?.parse().ok()
}

/// Starts `mustercode daemon run` so that it outlives this program.
fn start(program: &Path) -> Result<()> {
    let mut command = Command::new(program);
    command.args(["daemon", "run"]);
    // Do not keep a directory in use that the user may want to remove.
    if let Some(home) = std::env::home_dir().filter(|home| home.is_dir()) {
        command.current_dir(home);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    detach(&mut command);
    let started = command.spawn();
    let mut child = started.with_context(|| format!("could not run {}", program.display()))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

impl Client {
    /// Connects without a greeting. `None` when no daemon is running.
    pub fn open() -> Result<Option<Self>> {
        let Ok(stream) = connect(&Paths::find()?.socket()) else {
            return Ok(None);
        };
        let receiver =
            Receiver { reader: BufReader::new(stream.try_clone()?), events: VecDeque::new() };
        Ok(Some(Self { sender: Sender { stream, last_id: 0 }, receiver }))
    }

    /// Connects to a daemon that is already running.
    pub fn connect() -> Result<Option<Self>> {
        let Some(mut client) = Self::open()? else {
            return Ok(None);
        };
        client.call(Request::Hello { protocol: PROTOCOL, session: own_session() })?;
        Ok(Some(client))
    }

    /// Connects, starting the daemon if needed. `program` is the command line tool.
    pub fn connect_or_start(program: &Path) -> Result<Self> {
        if let Some(client) = Self::connect()? {
            return Ok(client);
        }
        start(program)?;
        let deadline = Instant::now() + START_TIMEOUT;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
            if let Some(client) = Self::connect()? {
                return Ok(client);
            }
        }
        bail!("the daemon did not start; see {}", Paths::find()?.log().display())
    }

    pub fn call(&mut self, request: Request) -> Result<Response> {
        let id = self.sender.send(request)?;
        loop {
            match receive(&mut self.receiver.reader)?.context("the daemon has stopped")? {
                ServerMessage::Reply { id: of, result } if of == id => {
                    return result.map_err(|error| anyhow!(error));
                }
                ServerMessage::Reply { .. } => {}
                ServerMessage::Event(event) => self.receiver.events.push_back(event),
            }
        }
    }
}

impl Sender {
    /// For a client that chooses the ids itself.
    pub fn send_call(&mut self, call: &Call) -> Result<()> {
        let mut line = Vec::new();
        send(&mut line, call)?;
        self.stream.write_all(&line).context("the daemon has stopped")
    }

    pub fn send(&mut self, request: Request) -> Result<u64> {
        self.last_id += 1;
        self.send_call(&Call { id: self.last_id, request })?;
        Ok(self.last_id)
    }
}

impl Receiver {
    /// Waits for the next event or reply.
    pub fn message(&mut self) -> Result<ServerMessage> {
        if let Some(event) = self.events.pop_front() {
            return Ok(ServerMessage::Event(event));
        }
        receive(&mut self.reader)?.context("the daemon has stopped")
    }

    /// Waits for the next event. Replies are ignored.
    pub fn event(&mut self) -> Result<Event> {
        loop {
            if let ServerMessage::Event(event) = self.message()? {
                return Ok(event);
            }
        }
    }
}

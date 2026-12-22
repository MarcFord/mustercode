//! An agent that speaks the Agent Client Protocol: JSON-RPC over its stdio.
//! <https://agentclientprotocol.com>

use std::{
    collections::{BTreeMap, VecDeque},
    io::{BufRead as _, BufReader, Write as _},
    process::{ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{Ask, Item, Outcome, PermissionOption, State, Transcript};
use serde_json::{Value, json};

use crate::{lock, platform, terminal::Launch};

pub enum AcpEvent {
    /// The transcript changed.
    Items,
    State(State),
    /// Every request that is waiting for an answer.
    Asks(Vec<Ask>),
    Conversation(String),
    Unattended(Option<bool>),
    /// The exit code, and the last thing the agent printed as an error.
    Exited(Option<i32>, Option<String>),
}

type Notify = Box<dyn Fn(AcpEvent) + Send + Sync>;

pub struct Acp {
    inner: Mutex<Inner>,
    stdin: Mutex<ChildStdin>,
    notify: Notify,
    cwd: String,
    /// A conversation to continue.
    resume: Option<String>,
    pub pid: u32,
    alive: AtomicBool,
}

#[derive(Default)]
struct Inner {
    items: Vec<Versioned>,
    version: u64,
    conversation: Option<String>,
    /// The agent is repeating an old conversation to us.
    replaying: bool,
    next_id: u64,
    calls: BTreeMap<u64, Call>,
    /// The agent's own id for each permission request that is waiting.
    permissions: BTreeMap<u64, Value>,
    /// Sent once the conversation is ready, or the current turn has ended.
    queued: VecDeque<String>,
}

struct Versioned {
    version: u64,
    item: Item,
}

/// What we asked, so that the answer can be understood.
#[derive(Clone, Copy, PartialEq)]
enum Call {
    Initialize,
    New,
    Load,
    Prompt,
}

impl Inner {
    fn push(&mut self, item: Item) {
        self.version += 1;
        self.items.push(Versioned { version: self.version, item });
    }

    /// Changes the newest item that `change` accepts.
    fn change(&mut self, mut change: impl FnMut(&mut Item) -> bool) -> bool {
        for versioned in self.items.iter_mut().rev() {
            if change(&mut versioned.item) {
                self.version += 1;
                versioned.version = self.version;
                return true;
            }
        }
        false
    }

    /// Adds to the last item if it is the same kind of text.
    fn append(&mut self, text: &str, wrap: fn(String) -> Item) {
        if let Some(last) = self.items.last_mut() {
            let same =
                std::mem::discriminant(&last.item) == std::mem::discriminant(&wrap(String::new()));
            if let Item::User(old) | Item::Agent(old) | Item::Thought(old) = &mut last.item
                && same
            {
                old.push_str(text);
                self.version += 1;
                last.version = self.version;
                return;
            }
        }
        self.push(wrap(text.to_owned()));
    }

    fn call(&mut self, call: Call) -> u64 {
        self.next_id += 1;
        self.calls.insert(self.next_id, call);
        self.next_id
    }

    fn prompting(&self) -> bool {
        self.calls.values().any(|call| *call == Call::Prompt)
    }
}

impl Acp {
    pub fn start(
        launch: &Launch,
        resume: Option<String>,
        notify: impl Fn(AcpEvent) + Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        let mut command = Command::new(&launch.command[0]);
        command
            .args(&launch.command[1..])
            .current_dir(launch.cwd)
            .env_clear()
            .envs(launch.environment)
            .envs(launch.extra.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        platform::own_group(&mut command);
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().context("no output")?;
        let stderr = child.stderr.take().context("no error output")?;
        let this = Arc::new(Self {
            inner: Mutex::default(),
            stdin: Mutex::new(child.stdin.take().context("no input")?),
            notify: Box::new(notify),
            cwd: launch.cwd.to_string_lossy().into_owned(),
            resume,
            pid: child.id(),
            alive: AtomicBool::new(true),
        });
        // Kept in memory only, because it can hold anything.
        let last_error = std::thread::spawn(move || {
            let lines = BufReader::new(stderr).lines().map_while(Result::ok);
            lines.filter(|line| !line.trim().is_empty()).last()
        });
        this.request(
            Call::Initialize,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false,
                },
                "clientInfo": { "name": "mustercode", "version": env!("CARGO_PKG_VERSION") },
            }),
        )?;
        std::thread::spawn({
            let this = this.clone();
            move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    // Some agents print other text before they start.
                    let Ok(message) = serde_json::from_str(&line) else {
                        continue;
                    };
                    if let Err(error) = this.handle(&message) {
                        this.note(format!("{error:#}"));
                    }
                }
                let code = child.wait().ok().and_then(|status| status.code());
                this.alive.store(false, Ordering::Release);
                // A program the agent left running can hold its error output open.
                std::thread::sleep(std::time::Duration::from_millis(100));
                let error = last_error.is_finished().then(|| last_error.join().ok()).flatten();
                (this.notify)(AcpEvent::Exited(code, error.flatten()));
            }
        });
        Ok(this)
    }

    /// Items changed after `version`, and the current version.
    pub fn changes(&self, version: u64) -> (Transcript, u64) {
        let inner = lock(&self.inner);
        let changed = inner.items.iter().enumerate().filter(|(_, item)| item.version > version);
        let changes = changed.map(|(index, item)| (index, item.item.clone())).collect();
        (Transcript { len: inner.items.len(), changes }, inner.version)
    }

    /// Sends the prompt, after the current turn if there is one.
    pub fn prompt(&self, text: String) -> Result<()> {
        let (id, conversation) = {
            let mut inner = lock(&self.inner);
            match inner.conversation.clone().filter(|_| !inner.prompting()) {
                Some(conversation) => {
                    inner.push(Item::User(text.clone()));
                    (inner.call(Call::Prompt), conversation)
                }
                None => {
                    inner.queued.push_back(text);
                    return Ok(());
                }
            }
        };
        (self.notify)(AcpEvent::State(State::Working));
        (self.notify)(AcpEvent::Items);
        self.write(json!({
            "jsonrpc": "2.0", "id": id, "method": "session/prompt",
            "params": { "sessionId": conversation, "prompt": [{ "type": "text", "text": text }] },
        }))
    }

    pub fn answer(&self, request: u64, option: String) -> Result<()> {
        let (rpc_id, waiting) = {
            let mut inner = lock(&self.inner);
            let offered = inner.items.iter().any(|versioned| {
                matches!(&versioned.item, Item::Permission { request: r, options, .. }
                    if *r == request && options.iter().any(|o| o.id == option))
            });
            if !offered {
                bail!("there is no such request or option");
            }
            let rpc_id = inner.permissions.remove(&request).context("already answered")?;
            settle(&mut inner, request, Outcome::Chosen(option.clone()));
            (rpc_id, !inner.permissions.is_empty())
        };
        // Before the reply, because the agent can finish right after it.
        self.tell_asks();
        if !waiting {
            (self.notify)(AcpEvent::State(State::Working));
        }
        (self.notify)(AcpEvent::Items);
        self.reply(rpc_id, json!({ "outcome": { "outcome": "selected", "optionId": option } }))
    }

    /// Stops the current turn and forgets prompts that have not started.
    pub fn cancel(&self) -> Result<()> {
        let (conversation, waiting) = {
            let mut inner = lock(&self.inner);
            inner.queued.clear();
            let waiting = std::mem::take(&mut inner.permissions);
            for request in waiting.keys() {
                settle(&mut inner, *request, Outcome::Cancelled);
            }
            (inner.conversation.clone().context("the agent has not started")?, waiting)
        };
        self.tell_asks();
        self.write(json!({
            "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": conversation },
        }))?;
        for rpc_id in waiting.into_values() {
            self.reply(rpc_id, json!({ "outcome": { "outcome": "cancelled" } }))?;
        }
        (self.notify)(AcpEvent::Items);
        Ok(())
    }

    fn tell_asks(&self) {
        let ask = |versioned: &Versioned| match &versioned.item {
            Item::Permission { request, title, options, outcome: Outcome::Waiting } => Some(Ask {
                title: title.clone(),
                request: Some(*request),
                options: options.clone(),
            }),
            _ => None,
        };
        let asks = lock(&self.inner).items.iter().filter_map(ask).collect();
        (self.notify)(AcpEvent::Asks(asks));
    }

    pub fn note(&self, text: String) {
        lock(&self.inner).push(Item::Note(text));
        (self.notify)(AcpEvent::Items);
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn hang_up(&self) {
        if self.is_alive() {
            platform::hang_up(self.pid);
        }
    }

    pub fn kill(&self) {
        if self.is_alive() {
            platform::kill(self.pid);
        }
    }

    fn request(&self, call: Call, method: &str, params: Value) -> Result<()> {
        let id = lock(&self.inner).call(call);
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
    }

    fn reply(&self, id: Value, result: Value) -> Result<()> {
        self.write(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn write(&self, message: Value) -> Result<()> {
        let mut stdin = lock(&self.stdin);
        writeln!(stdin, "{message}").and_then(|()| stdin.flush()).context("the agent has ended")
    }

    fn handle(&self, message: &Value) -> Result<()> {
        let id = &message["id"];
        match message["method"].as_str() {
            Some("session/update") => self.update(&message["params"]["update"]),
            Some("session/request_permission") => {
                self.ask(id.clone(), &message["params"]);
                Ok(())
            }
            Some(method) if !id.is_null() => self.write(json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": format!("{method} is not supported") },
            })),
            Some(_) => Ok(()),
            None => self.answered(message),
        }
    }

    fn ask(&self, rpc_id: Value, params: &Value) {
        let option = |value: &Value| PermissionOption {
            id: text(&value["optionId"]).to_owned(),
            name: text(&value["name"]).to_owned(),
        };
        let mut inner = lock(&self.inner);
        let call = text(&params["toolCall"]["toolCallId"]);
        // The request may leave out what an earlier update already said.
        let title = params["toolCall"]["title"].as_str().map(str::to_owned).or_else(|| {
            inner.items.iter().rev().find_map(|versioned| match &versioned.item {
                Item::Tool { call: known, title, .. } if known == call => Some(title.clone()),
                _ => None,
            })
        });
        inner.next_id += 1;
        let request = inner.next_id;
        inner.permissions.insert(request, rpc_id);
        inner.push(Item::Permission {
            request,
            title: title.unwrap_or_else(|| "Use a tool".into()),
            options: params["options"].as_array().into_iter().flatten().map(option).collect(),
            outcome: Outcome::Waiting,
        });
        drop(inner);
        self.tell_asks();
        (self.notify)(AcpEvent::State(State::NeedsYou));
        (self.notify)(AcpEvent::Items);
    }

    fn answered(&self, message: &Value) -> Result<()> {
        let Some(id) = message["id"].as_u64() else { return Ok(()) };
        let Some(call) = lock(&self.inner).calls.get(&id).copied() else { return Ok(()) };
        if call == Call::Prompt {
            // Before the turn counts as over, or this could follow the
            // "working" of a prompt that arrives now.
            (self.notify)(AcpEvent::State(State::Done));
        }
        lock(&self.inner).calls.remove(&id);
        let error = message.get("error").filter(|error| !error.is_null());
        let result = &message["result"];
        match (call, error) {
            (Call::Initialize, None) => {
                if result["protocolVersion"] != 1 {
                    bail!("the agent speaks ACP version {}, not 1", result["protocolVersion"]);
                }
                let can_load = result["agentCapabilities"]["loadSession"] == true;
                match self.resume.clone() {
                    Some(conversation) if can_load => {
                        lock(&self.inner).replaying = true;
                        let params =
                            json!({ "sessionId": conversation, "cwd": self.cwd, "mcpServers": [] });
                        self.request(Call::Load, "session/load", params)?;
                    }
                    Some(_) => {
                        self.note("This agent cannot continue old conversations.".into());
                        self.new_conversation()?;
                    }
                    None => self.new_conversation()?,
                }
            }
            (Call::New, None) => {
                let conversation = result["sessionId"].as_str().context("no session id")?;
                self.ready(conversation.to_owned(), result)?;
            }
            (Call::Load, None) => {
                self.ready(self.resume.clone().context("nothing to load")?, result)?;
            }
            (Call::Load, Some(_)) => {
                lock(&self.inner).replaying = false;
                self.note("The earlier conversation could not be loaded.".into());
                self.new_conversation()?;
            }
            (Call::Prompt, _) => {
                let next = lock(&self.inner).queued.pop_front();
                if let Some(text) = next {
                    self.prompt(text)?;
                }
            }
            (Call::Initialize | Call::New, Some(_)) => {}
        }
        match error {
            Some(error) if call != Call::Load => {
                bail!("the agent answered: {}", text(&error["message"]))
            }
            _ => Ok(()),
        }
    }

    fn new_conversation(&self) -> Result<()> {
        self.request(Call::New, "session/new", json!({ "cwd": self.cwd, "mcpServers": [] }))
    }

    fn ready(&self, conversation: String, result: &Value) -> Result<()> {
        (self.notify)(AcpEvent::Conversation(conversation.clone()));
        self.mode(&result["modes"]["currentModeId"]);
        // Prompts are queued until the conversation is set, so that "idle"
        // cannot follow the "working" of one that arrives now.
        (self.notify)(AcpEvent::State(State::Idle));
        let next = {
            let mut inner = lock(&self.inner);
            inner.replaying = false;
            inner.conversation = Some(conversation);
            inner.queued.pop_front()
        };
        next.map_or(Ok(()), |text| self.prompt(text))
    }

    fn mode(&self, mode: &Value) {
        if let Some(mode) = mode.as_str() {
            (self.notify)(AcpEvent::Unattended(crate::agents::is_unattended(mode)));
        }
    }

    fn update(&self, update: &Value) -> Result<()> {
        let chunk = text(&update["content"]["text"]);
        let mut inner = lock(&self.inner);
        match update["sessionUpdate"].as_str() {
            // Outside a replay this repeats the prompt that we already have.
            Some("user_message_chunk") if inner.replaying => inner.append(chunk, Item::User),
            Some("agent_message_chunk") => inner.append(chunk, Item::Agent),
            Some("agent_thought_chunk") => inner.append(chunk, Item::Thought),
            Some("tool_call" | "tool_call_update") => {
                let id = text(&update["toolCallId"]);
                let new_title = update["title"].as_str();
                let new_status = update["status"].as_str();
                let known = inner.change(|item| match item {
                    Item::Tool { call, title, status } if call == id => {
                        if let Some(new) = new_title {
                            *title = new.into();
                        }
                        if let Some(new) = new_status {
                            *status = new.into();
                        }
                        true
                    }
                    _ => false,
                });
                if !known {
                    inner.push(Item::Tool {
                        call: id.into(),
                        title: new_title.unwrap_or("Tool").into(),
                        status: new_status.unwrap_or("pending").into(),
                    });
                }
            }
            Some("current_mode_update") => {
                drop(inner);
                self.mode(&update["currentModeId"]);
                return Ok(());
            }
            _ => return Ok(()),
        }
        drop(inner);
        (self.notify)(AcpEvent::Items);
        Ok(())
    }
}

fn settle(inner: &mut Inner, request: u64, result: Outcome) {
    inner.change(|item| match item {
        Item::Permission { request: r, outcome, .. } if *r == request => {
            *outcome = result.clone();
            true
        }
        _ => false,
    });
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

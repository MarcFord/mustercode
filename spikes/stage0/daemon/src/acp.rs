//! An agent speaking the Agent Client Protocol: JSON-RPC over its stdio.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use proto::{Item, State};
use serde_json::{Value, json};

const INITIALIZE: u64 = 1;
const NEW_SESSION: u64 = 2;

struct Inner {
    items: Vec<Item>,
    state: State,
    session: Option<String>,
    next_id: u64,
    /// Our number for each open permission request, and the agent's id for it.
    permissions: HashMap<u64, Value>,
    /// Prompts sent before the session was ready.
    queued: Vec<String>,
}

pub struct Acp {
    inner: Mutex<Inner>,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    cwd: String,
    pub dirty: AtomicBool,
    pub pid: u32,
}

impl Acp {
    pub fn spawn(
        command: &[String],
        cwd: &str,
        log: std::fs::File,
        on_change: impl Fn() + Send + 'static,
    ) -> Result<Arc<Self>> {
        let mut builder = Command::new(&command[0]);
        builder.args(&command[1..]).current_dir(cwd);
        for name in crate::HIDDEN_ENV {
            builder.env_remove(name);
        }
        let mut child = builder
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()?;
        let stdout = child.stdout.take().context("no stdout")?;
        let this = Arc::new(Self {
            stdin: Mutex::new(child.stdin.take().context("no stdin")?),
            pid: child.id(),
            child: Mutex::new(child),
            cwd: cwd.into(),
            dirty: AtomicBool::new(true),
            inner: Mutex::new(Inner {
                items: vec![],
                state: State::Unknown,
                session: None,
                next_id: 10,
                permissions: HashMap::new(),
                queued: vec![],
            }),
        });
        this.request(
            INITIALIZE,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "mustercode-stage0", "version": "0.0.0" },
            }),
        )?;
        std::thread::spawn({
            let this = this.clone();
            move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Err(error) = this.handle(message) {
                        this.note(format!("{error:#}"));
                    }
                    this.dirty.store(true, Ordering::Release);
                    on_change();
                }
                let _ = this.child.lock().unwrap().wait();
                this.inner.lock().unwrap().state = State::Exited;
                this.dirty.store(true, Ordering::Release);
                on_change();
            }
        });
        Ok(this)
    }

    pub fn state(&self) -> State {
        self.inner.lock().unwrap().state
    }

    pub fn items(&self) -> Vec<Item> {
        self.inner.lock().unwrap().items.clone()
    }

    pub fn prompt(&self, text: String) -> Result<()> {
        let (id, session) = {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.session.clone() else {
                inner.queued.push(text);
                return Ok(());
            };
            inner.items.push(Item::User(text.clone()));
            inner.state = State::Working;
            inner.next_id += 1;
            (inner.next_id, session)
        };
        self.dirty.store(true, Ordering::Release);
        self.request(
            id,
            "session/prompt",
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] }),
        )
    }

    pub fn permit(&self, request: u64, option: String) -> Result<()> {
        let rpc_id = {
            let mut inner = self.inner.lock().unwrap();
            let rpc_id = inner
                .permissions
                .remove(&request)
                .context("already answered")?;
            for item in &mut inner.items {
                if let Item::Permission {
                    request: r, chosen, ..
                } = item
                    && *r == request
                {
                    *chosen = Some(option.clone());
                }
            }
            if inner.permissions.is_empty() {
                inner.state = State::Working;
            }
            rpc_id
        };
        self.dirty.store(true, Ordering::Release);
        self.write(json!({
            "jsonrpc": "2.0", "id": rpc_id,
            "result": { "outcome": { "outcome": "selected", "optionId": option } },
        }))
    }

    pub fn kill(&self) {
        let _ = self.child.lock().unwrap().kill();
    }

    fn note(&self, text: String) {
        self.inner.lock().unwrap().items.push(Item::Note(text));
    }

    fn request(&self, id: u64, method: &str, params: Value) -> Result<()> {
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
    }

    fn write(&self, message: Value) -> Result<()> {
        let mut stdin = self.stdin.lock().unwrap();
        writeln!(stdin, "{message}")?;
        stdin.flush()?;
        Ok(())
    }

    fn handle(&self, message: Value) -> Result<()> {
        match message["method"].as_str() {
            Some("session/update") => self.update(&message["params"]["update"]),
            Some("session/request_permission") => {
                let params = &message["params"];
                let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
                let mut inner = self.inner.lock().unwrap();
                inner.next_id += 1;
                let request = inner.next_id;
                inner.permissions.insert(request, message["id"].clone());
                inner.state = State::NeedsYou;
                let options = params["options"].as_array().into_iter().flatten();
                let options = options
                    .map(|o| (text(&o["optionId"]), text(&o["name"])))
                    .collect();
                let title = text(&params["toolCall"]["title"]);
                inner.items.push(Item::Permission {
                    request,
                    title,
                    options,
                    chosen: None,
                });
            }
            Some(method) if !message["id"].is_null() => {
                self.write(json!({
                    "jsonrpc": "2.0", "id": message["id"],
                    "error": { "code": -32601, "message": format!("{method} is not supported") },
                }))?;
            }
            Some(_) => {}
            None => self.response(&message)?,
        }
        Ok(())
    }

    fn response(&self, message: &Value) -> Result<()> {
        if !message["error"].is_null() {
            self.inner.lock().unwrap().state = State::Idle;
            bail!(
                "agent error: {}",
                message["error"]["message"].as_str().unwrap_or("unknown")
            );
        }
        match message["id"].as_u64() {
            Some(INITIALIZE) => self.request(
                NEW_SESSION,
                "session/new",
                json!({ "cwd": self.cwd, "mcpServers": [] }),
            )?,
            Some(NEW_SESSION) => {
                let session = message["result"]["sessionId"]
                    .as_str()
                    .context("no session id")?;
                let queued = {
                    let mut inner = self.inner.lock().unwrap();
                    inner.session = Some(session.into());
                    inner.state = State::Idle;
                    std::mem::take(&mut inner.queued)
                };
                for text in queued {
                    self.prompt(text)?;
                }
            }
            // Everything else we send is a prompt. Its response ends the turn.
            _ => self.inner.lock().unwrap().state = State::Done,
        }
        Ok(())
    }

    fn update(&self, update: &Value) {
        let chunk = || update["content"]["text"].as_str().unwrap_or_default();
        let mut inner = self.inner.lock().unwrap();
        let items = &mut inner.items;
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => match items.last_mut() {
                Some(Item::Agent(text)) => text.push_str(chunk()),
                _ => items.push(Item::Agent(chunk().into())),
            },
            Some("agent_thought_chunk") => match items.last_mut() {
                Some(Item::Thought(text)) => text.push_str(chunk()),
                _ => items.push(Item::Thought(chunk().into())),
            },
            Some("tool_call" | "tool_call_update") => {
                let call = update["toolCallId"].as_str().unwrap_or_default();
                let new_title = update["title"].as_str();
                let new_status = update["status"].as_str();
                for item in items.iter_mut() {
                    if let Item::Tool { id, title, status } = item
                        && id == call
                    {
                        if let Some(t) = new_title {
                            *title = t.into();
                        }
                        if let Some(s) = new_status {
                            *status = s.into();
                        }
                        return;
                    }
                }
                items.push(Item::Tool {
                    id: call.into(),
                    title: new_title.unwrap_or("tool").into(),
                    status: new_status.unwrap_or("pending").into(),
                });
            }
            _ => {}
        }
    }
}

//! Language servers: the user's own programs that know a language.
//!
//! A server runs once for each folder that has an open file of its language. It
//! can take hundreds of megabytes, so it ends soon after the last one closes.
//! We never install one.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Read as _, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{DocumentEdit, Help, file_uri, uri_file};
use serde_json::{Value, json};

use crate::{environment::Environment, lock, platform};

/// A server can index the project before it says that it is ready.
const START_LIMIT: Duration = Duration::from_secs(60);
const ANSWER_LIMIT: Duration = Duration::from_secs(20);
/// For how long a server without open files waits for the next one.
const KEEP: Duration = Duration::from_secs(120);
const MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// The file endings, the name that servers have for the language, and the
/// programs that know it, best first.
type Known = (&'static [&'static str], &'static str, &'static [&'static [&'static str]]);

const TYPESCRIPT: &[&[&str]] = &[&["typescript-language-server", "--stdio"], &["vtsls", "--stdio"]];
const KNOWN: &[Known] = &[
    (&["go"], "go", &[&["gopls"]]),
    (
        &["py", "pyi"],
        "python",
        &[&["basedpyright-langserver", "--stdio"], &["pyright-langserver", "--stdio"], &["pylsp"]],
    ),
    (&["ts", "mts", "cts"], "typescript", TYPESCRIPT),
    (&["tsx"], "typescriptreact", TYPESCRIPT),
    (&["js", "mjs", "cjs"], "javascript", TYPESCRIPT),
    (&["jsx"], "javascriptreact", TYPESCRIPT),
    (&["rs"], "rust", &[&["rust-analyzer"]]),
    (&["c", "h"], "c", &[&["clangd"]]),
    (&["cc", "cpp", "cxx", "hpp"], "cpp", &[&["clangd"]]),
    (&["sh", "bash"], "shellscript", &[&["bash-language-server", "start"]]),
    (&["json"], "json", &[&["vscode-json-language-server", "--stdio"]]),
    (&["css"], "css", &[&["vscode-css-language-server", "--stdio"]]),
    (&["scss"], "scss", &[&["vscode-css-language-server", "--stdio"]]),
    (&["html"], "html", &[&["vscode-html-language-server", "--stdio"]]),
    (&["yaml", "yml"], "yaml", &[&["yaml-language-server", "--stdio"]]),
    (&["tf", "tfvars"], "terraform", &[&["terraform-ls", "serve"]]),
];

/// What a client may ask. None of these changes a file or runs a command.
const QUESTIONS: &[&str] = &[
    "codeAction/resolve",
    "completionItem/resolve",
    "textDocument/codeAction",
    "textDocument/completion",
    "textDocument/definition",
    "textDocument/documentSymbol",
    "textDocument/formatting",
    "textDocument/hover",
    "textDocument/implementation",
    "textDocument/prepareRename",
    "textDocument/references",
    "textDocument/rename",
    "textDocument/signatureHelp",
    "textDocument/typeDefinition",
    "workspace/symbol",
];

fn known(file: &Path) -> Option<&'static Known> {
    let ending = file.extension()?.to_str()?.to_lowercase();
    KNOWN.iter().find(|known| known.0.contains(&ending.as_str()))
}

/// Tells a client the newest list of problems in its file.
pub type Tell = Arc<dyn Fn(Value) + Send + Sync>;

/// The user's own servers, by file ending, before those that we know.
pub type Chosen = BTreeMap<String, Vec<String>>;

/// What the user or an extension says about the language of a file.
#[derive(Clone, Copy, Default)]
pub struct Of<'a> {
    /// What servers call it.
    pub id: Option<&'a str>,
    pub server: Option<&'a [String]>,
}

#[derive(Default)]
pub struct Languages {
    servers: Mutex<HashMap<Key, Arc<Server>>>,
}

type Key = (PathBuf, Vec<String>);

struct Server {
    outgoing: Sender<Value>,
    pid: u32,
    inner: Mutex<Inner>,
    /// Changes when it is ready, and when it has ended.
    changed: Condvar,
    last_id: AtomicU64,
    /// The folder's files when they were last looked at.
    files: Mutex<Option<Files>>,
}

/// Something that differs once a file does.
type Files = HashMap<String, u64>;

#[derive(Default)]
struct Inner {
    capabilities: Option<Value>,
    ended: bool,
    waiting: HashMap<u64, Sender<Result<Value, String>>>,
    documents: HashMap<PathBuf, Document>,
    /// Counts openings, so that a server only ends if nothing opened since.
    opened: u64,
}

struct Document {
    client: u64,
    version: i32,
    tell: Tell,
}

impl Languages {
    /// Starts the server for a file if needed, and waits until it is ready.
    pub fn help(
        self: &Arc<Self>,
        folder: &Path,
        file: &Path,
        trusted: bool,
        chosen: &Chosen,
        environment: &Environment,
    ) -> Result<Help> {
        let ending = file.extension().and_then(|ending| ending.to_str()).unwrap_or_default();
        let own = chosen.get(&ending.to_lowercase()).filter(|command| !command.is_empty());
        let commands: Vec<Vec<String>> = match (own, known(file)) {
            (Some(own), _) => vec![own.clone()],
            (None, Some(known)) => known
                .2
                .iter()
                .map(|words| words.iter().map(|word| (*word).into()).collect())
                .collect(),
            (None, None) => return Ok(Help::Unknown),
        };
        let path = environment.iter().find(|(name, _)| name.eq_ignore_ascii_case("PATH"));
        let path = path.map(|(_, value)| value);
        let installed = commands.iter().find_map(|command| {
            // Not from the folder itself: that would run what a project brings.
            Some((which::which_in_global(&command[0], path).ok()?.next()?, command))
        });
        let Some((program, command)) = installed else {
            return Ok(Help::Missing(
                commands.into_iter().map(|mut words| words.remove(0)).collect(),
            ));
        };
        let name = command[0].clone();
        let runs = |server: &Arc<Server>| !lock(&server.inner).ended;
        let running =
            lock(&self.servers).get(&(folder.to_owned(), command.clone())).is_some_and(runs);
        // The user has already let it run here.
        if !trusted && !running {
            return Ok(Help::NeedsTrust(name));
        }
        let server = {
            let mut servers = lock(&self.servers);
            let key = (folder.to_owned(), command.clone());
            match servers.get(&key).filter(|server| !lock(&server.inner).ended) {
                Some(server) => server.clone(),
                None => {
                    let server = Server::start(&program, &command[1..], folder, environment)
                        .with_context(|| format!("could not start {name}"))?;
                    servers.insert(key.clone(), server.clone());
                    self.forget_when_ended(key, server.clone());
                    server
                }
            }
        };
        let capabilities = server.ready().with_context(|| format!("{name} did not start"))?;
        self.end_unless_used(&server);
        Ok(Help::Ready { server: name, capabilities })
    }

    fn forget_when_ended(self: &Arc<Self>, key: Key, server: Arc<Server>) {
        let this = self.clone();
        std::thread::spawn(move || {
            drop(server.changed.wait_while(lock(&server.inner), |inner| !inner.ended));
            let mut servers = lock(&this.servers);
            if servers.get(&key).is_some_and(|other| Arc::ptr_eq(other, &server)) {
                servers.remove(&key);
            }
        });
    }

    /// Ends the server later, if by then no file has been open for a while.
    fn end_unless_used(&self, server: &Arc<Server>) {
        let (opened, unused) = {
            let inner = lock(&server.inner);
            (inner.opened, inner.documents.is_empty())
        };
        if !unused {
            return;
        }
        let server = server.clone();
        std::thread::spawn(move || {
            let busy = |inner: &mut Inner| !inner.ended && inner.opened == opened;
            let waited = server.changed.wait_timeout_while(lock(&server.inner), KEEP, busy);
            if waited.is_ok_and(|(_, waited)| waited.timed_out()) {
                server.end();
            }
        });
    }

    pub fn open(
        &self,
        folder: &Path,
        file: &Path,
        of: Of,
        client: u64,
        text: &str,
        tell: Tell,
    ) -> Result<()> {
        let server = self.server_for(folder, file, of.server)?;
        let language = of.id.or(known(file).map(|known| known.1)).unwrap_or("plaintext");
        {
            let mut inner = lock(&server.inner);
            if inner.documents.get(file).is_some_and(|document| document.client != client) {
                bail!("the file is open in another window");
            }
            if inner.documents.contains_key(file) {
                server.notify("textDocument/didClose", json!({ "textDocument": id(file) }));
            }
            inner.opened += 1;
            inner.documents.insert(file.to_owned(), Document { client, version: 1, tell });
            server.changed.notify_all();
        }
        server.notify(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": file_uri(file), "languageId": language, "version": 1, "text": text,
            } }),
        );
        Ok(())
    }

    pub fn change(
        &self,
        folder: &Path,
        file: &Path,
        client: u64,
        edits: &[DocumentEdit],
    ) -> Result<()> {
        let server = self.server_for(folder, file, None)?;
        let version = server.document(file, client, |document| {
            document.version += 1;
            document.version
        })?;
        let position =
            |(line, character): (u32, u32)| json!({ "line": line, "character": character });
        let edit = |edit: &DocumentEdit| match edit.range {
            Some((start, end)) => json!({
                "range": { "start": position(start), "end": position(end) }, "text": edit.text,
            }),
            None => json!({ "text": edit.text }),
        };
        let changes: Vec<Value> = edits.iter().map(edit).collect();
        server.notify(
            "textDocument/didChange",
            json!({ "textDocument": { "uri": file_uri(file), "version": version },
                "contentChanges": changes }),
        );
        Ok(())
    }

    pub fn saved(&self, folder: &Path, file: &Path, client: u64) -> Result<()> {
        let server = self.server_for(folder, file, None)?;
        server.document(file, client, |_| ())?;
        server.notify("textDocument/didSave", json!({ "textDocument": id(file) }));
        Ok(())
    }

    pub fn close(&self, folder: &Path, file: &Path, client: u64) -> Result<()> {
        let server = self.server_for(folder, file, None)?;
        server.document(file, client, |_| ())?;
        self.close_in(&server, |path, _| path == file);
        Ok(())
    }

    /// Closes everything that a client had open.
    pub fn leave(&self, client: u64) {
        let servers: Vec<_> = lock(&self.servers).values().cloned().collect();
        for server in servers {
            self.close_in(&server, |_, document| document.client == client);
        }
    }

    fn close_in(&self, server: &Arc<Server>, which: impl Fn(&Path, &Document) -> bool) {
        let closed: Vec<PathBuf> = {
            let mut inner = lock(&server.inner);
            let gone = inner.documents.extract_if(|path, document| which(path, document));
            gone.map(|(path, _)| path).collect()
        };
        for file in &closed {
            server.notify("textDocument/didClose", json!({ "textDocument": id(file) }));
        }
        if !closed.is_empty() {
            self.end_unless_used(server);
        }
    }

    /// Asks about an open file, and waits for the answer.
    pub fn ask(
        &self,
        folder: &Path,
        file: &Path,
        method: &str,
        mut params: Value,
    ) -> Result<Value> {
        if !QUESTIONS.contains(&method) {
            bail!("{method} is not a question for a language server");
        }
        let server = self.server_for(folder, file, None)?;
        if method.starts_with("textDocument/") {
            params["textDocument"] = id(file);
        }
        server.request(method, params, ANSWER_LIMIT)
    }

    fn servers_in(&self, folder: &Path) -> Vec<Arc<Server>> {
        let servers = lock(&self.servers);
        let there = servers.iter().filter(|(key, _)| key.0 == folder);
        there.map(|(_, server)| server.clone()).collect()
    }

    pub fn run_in(&self, folder: &Path) -> bool {
        lock(&self.servers).keys().any(|key| key.0 == folder)
    }

    /// Tells the folder's servers which of its files are new, changed or gone.
    pub fn look_again(&self, folder: &Path, files: &[String]) {
        let stamp = |file: &String| {
            let data = std::fs::metadata(folder.join(file)).ok()?;
            let time = data.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            Some((file.clone(), time.as_nanos() as u64 ^ data.len()))
        };
        let now: Files = files.iter().filter_map(stamp).collect();
        for server in self.servers_in(folder) {
            let mut files = lock(&server.files);
            let changes = files.as_ref().map(|old| changes(folder, old, &now)).unwrap_or_default();
            *files = Some(now.clone());
            if !changes.is_empty() {
                let params = json!({ "changes": changes });
                server.notify("workspace/didChangeWatchedFiles", params);
            }
        }
    }

    /// Ends the servers of a folder, before it is removed.
    pub fn end_in(&self, folder: &Path) {
        let ended = self.servers_in(folder);
        ended.iter().for_each(|server| server.end());
        for server in ended {
            let going = |inner: &mut Inner| !inner.ended;
            let _ = server.changed.wait_timeout_while(
                lock(&server.inner),
                Duration::from_secs(3),
                going,
            );
        }
    }

    pub fn end_all(&self) {
        let servers: Vec<_> = lock(&self.servers).values().cloned().collect();
        servers.iter().for_each(|server| server.kill());
    }

    /// The one that has the file open, or else could open it.
    fn server_for(
        &self,
        folder: &Path,
        file: &Path,
        chosen: Option<&[String]>,
    ) -> Result<Arc<Server>> {
        let servers = lock(&self.servers);
        let mut there: Vec<_> = servers.iter().filter(|(key, _)| key.0 == folder).collect();
        let has = |server: &Server| lock(&server.inner).documents.contains_key(file);
        if let Some((_, server)) = there.iter().find(|(_, server)| has(server)) {
            return Ok((*server).clone());
        }
        let programs = known(file).map_or(&[][..], |known| known.2);
        let fits = |key: &Key| match chosen {
            Some(chosen) => key.1 == chosen,
            None => programs.iter().any(|words| words[0] == key.1[0]),
        };
        there.sort_by_key(|(key, _)| !fits(key));
        let (_, server) = there.first().context("no language server runs for this file")?;
        Ok((*server).clone())
    }
}

fn changes(folder: &Path, old: &Files, new: &Files) -> Vec<Value> {
    let change =
        |file: &String, kind: u8| json!({ "uri": file_uri(&folder.join(file)), "type": kind });
    let gone = old.keys().filter(|file| !new.contains_key(*file)).map(|file| change(file, 3));
    let other = new.iter().filter_map(|(file, stamp)| match old.get(file) {
        None => Some(change(file, 1)),
        Some(old) if old != stamp => Some(change(file, 2)),
        Some(_) => None,
    });
    gone.chain(other).collect()
}

fn id(file: &Path) -> Value {
    json!({ "uri": file_uri(file) })
}

impl Server {
    fn start(
        program: &Path,
        arguments: &[String],
        folder: &Path,
        environment: &Environment,
    ) -> Result<Arc<Self>> {
        let mut command = Command::new(program);
        command.args(arguments).current_dir(folder).env_clear().envs(environment);
        // What it says there can quote the user's code.
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        platform::own_group(&mut command);
        let mut child = command.spawn()?;
        let stdin = child.stdin.take().context("no input")?;
        let stdout = child.stdout.take().context("no output")?;
        let (outgoing, messages) = mpsc::channel();
        let this = Arc::new(Self {
            outgoing,
            pid: child.id(),
            inner: Mutex::default(),
            changed: Condvar::new(),
            last_id: AtomicU64::new(0),
            files: Mutex::default(),
        });
        std::thread::spawn(move || write(stdin, &messages));
        std::thread::spawn({
            let this = this.clone();
            move || {
                let mut stdout = BufReader::new(stdout);
                while let Ok(Some(message)) = receive(&mut stdout) {
                    this.handle(message);
                }
                platform::kill(this.pid);
                let _ = child.wait();
                let mut inner = lock(&this.inner);
                inner.ended = true;
                // Whoever waits for an answer sees that there will be none.
                inner.waiting.clear();
                for (_, document) in std::mem::take(&mut inner.documents) {
                    (document.tell)(json!([]));
                }
                this.changed.notify_all();
            }
        });
        std::thread::spawn({
            let (this, params) = (this.clone(), greeting(folder));
            move || match this.request("initialize", params, START_LIMIT) {
                Ok(mut answer) => {
                    this.notify("initialized", json!({}));
                    lock(&this.inner).capabilities = Some(answer["capabilities"].take());
                    this.changed.notify_all();
                }
                Err(_) => this.kill(),
            }
        });
        Ok(this)
    }

    fn ready(&self) -> Result<Value> {
        let starting = |inner: &mut Inner| !inner.ended && inner.capabilities.is_none();
        let limit = START_LIMIT + Duration::from_secs(1);
        let waited = self.changed.wait_timeout_while(lock(&self.inner), limit, starting);
        let (inner, _) = waited.ok().context("the language server failed")?;
        match &inner.capabilities {
            Some(capabilities) if !inner.ended => Ok(capabilities.clone()),
            _ => bail!("the language server ended"),
        }
    }

    fn document<T>(
        &self,
        file: &Path,
        client: u64,
        then: impl FnOnce(&mut Document) -> T,
    ) -> Result<T> {
        let mut inner = lock(&self.inner);
        let document = inner.documents.get_mut(file).filter(|document| document.client == client);
        Ok(then(document.context("the file is not open")?))
    }

    fn notify(&self, method: &str, params: Value) {
        let _ = self.outgoing.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn request(&self, method: &str, params: Value, limit: Duration) -> Result<Value> {
        let id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, answer) = mpsc::channel();
        {
            let mut inner = lock(&self.inner);
            if inner.ended {
                bail!("the language server has ended");
            }
            inner.waiting.insert(id, sender);
        }
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let _ = self.outgoing.send(message);
        match answer.recv_timeout(limit) {
            Ok(answer) => answer.map_err(anyhow::Error::msg),
            Err(RecvTimeoutError::Disconnected) => bail!("the language server has ended"),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.inner).waiting.remove(&id);
                self.notify("$/cancelRequest", json!({ "id": id }));
                bail!("the language server gave no answer in time")
            }
        }
    }

    fn handle(&self, mut message: Value) {
        let params = message["params"].take();
        match (message["method"].as_str(), message.get("id")) {
            (Some(method), Some(id)) => {
                let answer = match method {
                    "workspace/configuration" => {
                        // It gets its defaults: one empty answer for each question.
                        let items = params["items"].as_array().map_or(0, Vec::len);
                        json!({ "result": vec![Value::Null; items] })
                    }
                    "client/registerCapability"
                    | "client/unregisterCapability"
                    | "window/workDoneProgress/create"
                    | "window/showMessageRequest" => json!({ "result": null }),
                    // Only the user changes files with it.
                    "workspace/applyEdit" => json!({ "result": { "applied": false } }),
                    _ => json!({ "error": { "code": -32601, "message": "not supported" } }),
                };
                let mut answer = answer;
                answer["jsonrpc"] = "2.0".into();
                answer["id"] = id.clone();
                let _ = self.outgoing.send(answer);
            }
            (Some("textDocument/publishDiagnostics"), None) => self.problems(params),
            (Some(_), None) | (None, None) => {}
            (None, Some(id)) => {
                let waiting = id.as_u64().and_then(|id| lock(&self.inner).waiting.remove(&id));
                let Some(waiting) = waiting else { return };
                let answer = match message.get("error").filter(|error| !error.is_null()) {
                    Some(error) => Err(error["message"].as_str().unwrap_or("it failed").to_owned()),
                    None => Ok(message["result"].take()),
                };
                let _ = waiting.send(answer);
            }
        }
    }

    fn problems(&self, mut params: Value) {
        let Some(file) = params["uri"].as_str().and_then(uri_file) else { return };
        let tell = {
            let inner = lock(&self.inner);
            let Some(document) = inner.documents.get(&file) else { return };
            // About an older text, so the places are wrong. Newer ones follow.
            if params["version"].as_i64().is_some_and(|at| at < document.version.into()) {
                return;
            }
            document.tell.clone()
        };
        tell(params["diagnostics"].take());
    }

    /// Asks it to end, and makes sure that it does.
    fn end(self: &Arc<Self>) {
        let this = self.clone();
        std::thread::spawn(move || {
            let _ = this.request("shutdown", Value::Null, Duration::from_secs(2));
            this.notify("exit", Value::Null);
            let going = |inner: &mut Inner| !inner.ended;
            let limit = Duration::from_secs(1);
            let waited = this.changed.wait_timeout_while(lock(&this.inner), limit, going);
            if waited.is_ok_and(|(_, waited)| waited.timed_out()) {
                this.kill();
            }
        });
    }

    fn kill(&self) {
        if !lock(&self.inner).ended {
            platform::kill(self.pid);
        }
    }
}

fn greeting(folder: &Path) -> Value {
    let uri = file_uri(folder);
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    let text = ["markdown", "plaintext"];
    json!({
        "processId": std::process::id(),
        "clientInfo": { "name": "mustercode", "version": env!("CARGO_PKG_VERSION") },
        "rootUri": uri,
        "workspaceFolders": [{ "uri": uri, "name": name }],
        "capabilities": {
            "general": { "positionEncodings": ["utf-16"] },
            "workspace": {
                "configuration": true,
                "workspaceFolders": true,
                // Then it does not watch the folder itself.
                "didChangeWatchedFiles": { "dynamicRegistration": true },
                "symbol": {},
                "workspaceEdit": { "documentChanges": true },
            },
            "textDocument": {
                "synchronization": { "didSave": true },
                "publishDiagnostics": { "versionSupport": true },
                "completion": {
                    "contextSupport": true,
                    "completionItem": {
                        "documentationFormat": text,
                        "resolveSupport": {
                            "properties": ["documentation", "detail", "additionalTextEdits"],
                        },
                    },
                },
                "hover": { "contentFormat": text },
                "signatureHelp": { "signatureInformation": { "documentationFormat": text } },
                "definition": { "linkSupport": true },
                "typeDefinition": { "linkSupport": true },
                "implementation": { "linkSupport": true },
                "references": {},
                "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                "formatting": {},
                "rename": { "prepareSupport": true },
                "codeAction": {
                    "codeActionLiteralSupport": { "codeActionKind": { "valueSet":
                        ["", "quickfix", "refactor", "source", "source.organizeImports"] } },
                    "resolveSupport": { "properties": ["edit"] },
                    "dataSupport": true,
                },
            },
        },
    })
}

/// Its own thread, so that a server that does not read holds up nobody.
pub fn write(mut to: impl Write, messages: &Receiver<Value>) {
    for message in messages {
        let text = message.to_string();
        let sent = write!(to, "Content-Length: {}\r\n\r\n{text}", text.len());
        if sent.and_then(|()| to.flush()).is_err() {
            break;
        }
        // The user may have pasted a long text. Its memory goes with it here.
    }
}

/// `None` at the end.
pub fn receive(from: &mut impl BufRead) -> Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if from.by_ref().take(4096).read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = Some(value.trim().parse::<usize>()?);
        }
    }
    let length = length.context("a message without a length")?;
    if length > MAX_MESSAGE {
        bail!("a message is too long");
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_have_a_length() {
        let (sender, messages) = mpsc::channel();
        sender.send(json!({ "a": "ä" })).unwrap();
        sender.send(json!([1])).unwrap();
        drop(sender);
        let mut sent = Vec::new();
        write(&mut sent, &messages);
        assert!(sent.starts_with(b"Content-Length: 10\r\n\r\n{"));
        let mut read = &sent[..];
        assert_eq!(receive(&mut read).unwrap(), Some(json!({ "a": "ä" })));
        assert_eq!(receive(&mut read).unwrap(), Some(json!([1])));
        assert_eq!(receive(&mut read).unwrap(), None);
        let huge = b"content-length: 99999999999\r\n\r\n";
        assert!(receive(&mut &huge[..]).is_err());
        assert!(receive(&mut &b"X: 1\r\n\r\n"[..]).is_err());
    }

    #[test]
    fn finds_what_changed() {
        let files = |list: &[(&str, u64)]| -> Files {
            list.iter().map(|(name, stamp)| ((*name).into(), *stamp)).collect()
        };
        let folder = Path::new(if cfg!(windows) { "C:\\x" } else { "/x" });
        let old = files(&[("gone", 1), ("same", 1), ("other", 1)]);
        let found = changes(folder, &old, &files(&[("same", 1), ("other", 2), ("new", 1)]));
        let mut kinds: Vec<_> = found
            .iter()
            .map(|change| {
                let name = change["uri"].as_str().unwrap().rsplit('/').next().unwrap();
                (name.to_owned(), change["type"].as_u64().unwrap())
            })
            .collect();
        kinds.sort();
        assert_eq!(kinds, [("gone".into(), 3), ("new".into(), 1), ("other".into(), 2)]);
    }

    /// Needs gopls. Run it with `--ignored`.
    #[test]
    #[ignore = "needs gopls"]
    fn a_real_server_answers() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        std::fs::write(folder.join("go.mod"), "module example.com/x\n\ngo 1.21\n").unwrap();
        let file = folder.join("main.go");
        let text = "package main\n\nfunc greet() {}\n\nfunc main() { greet(); x := 1 }\n";
        std::fs::write(&file, text).unwrap();
        let environment: Environment = std::env::vars().collect();
        let languages = Arc::new(Languages::default());
        let started = std::time::Instant::now();
        let help = languages.help(&folder, &file, true, &Chosen::new(), &environment).unwrap();
        println!("ready after {:?}", started.elapsed());
        assert!(matches!(help, Help::Ready { .. }), "{help:?}");
        let (sender, told) = mpsc::channel();
        let tell: Tell = Arc::new(move |list| drop(sender.send(list)));
        languages.open(&folder, &file, Of::default(), 1, text, tell).unwrap();
        let first = told.recv_timeout(Duration::from_secs(30)).unwrap();
        println!("problems after {:?}: {first}", started.elapsed());
        assert!(first.to_string().contains("declared and not used"));
        let at = json!({ "position": { "line": 4, "character": 15 } });
        let found = languages.ask(&folder, &file, "textDocument/definition", at).unwrap();
        assert!(found.to_string().contains("\"line\":2"), "{found}");
        // What is typed counts, not what is on the disk.
        let edit = DocumentEdit { range: Some(((4, 23), (4, 30))), text: String::new() };
        languages.change(&folder, &file, 1, &[edit]).unwrap();
        let next = told.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(next, json!([]));
        languages.end_in(&folder);
        assert!(languages.ask(&folder, &file, "textDocument/hover", json!({})).is_err());
    }
}

//! A minimal language server client: enough to prove the editor connects.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context as _, Result, anyhow};
use gpui_kit::component::input::{
    CompletionProvider, DefinitionProvider, HoverProvider, Rope, RopeExt as _,
};
use gpui_kit::*;
use lsp_types::{CompletionContext, CompletionResponse, Diagnostic, Hover, LocationLink};
use serde_json::{Value, json};

type Pending = Arc<Mutex<HashMap<u64, smol::channel::Sender<Result<Value>>>>>;

pub struct Server {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Mutex<Child>,
    pending: Pending,
    next: AtomicU64,
    version: AtomicU64,
    uri: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.lock().unwrap().kill();
    }
}

fn write(stdin: &Mutex<ChildStdin>, message: &Value) -> Result<()> {
    let body = message.to_string();
    let mut stdin = stdin.lock().unwrap();
    write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    Ok(stdin.flush()?)
}

fn read(reader: &mut impl BufRead) -> Result<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(anyhow!("the language server closed"));
        }
        match line.trim_end() {
            "" => break,
            header => {
                if let Some(n) = header.strip_prefix("Content-Length: ") {
                    length = n.parse()?;
                }
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

impl Server {
    /// Starts the server and opens one file. Diagnostics for it arrive on the channel.
    pub fn start(
        command: &str,
        root: &Path,
        file: &Path,
        language: &str,
        text: String,
    ) -> Result<(Rc<Self>, smol::channel::Receiver<Vec<Diagnostic>>)> {
        let mut child = Command::new(command)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("could not start {command}"))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().context("no stdin")?));
        let mut reader = BufReader::new(child.stdout.take().context("no stdout")?);
        let uri = format!("file://{}", file.display());
        let root_uri = format!("file://{}", root.display());

        write(
            &stdin,
            &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                "processId": std::process::id(),
                "rootUri": root_uri,
                "workspaceFolders": [{ "uri": root_uri, "name": "root" }],
                "capabilities": { "textDocument": {
                    "hover": { "contentFormat": ["markdown"] },
                    "completion": { "completionItem": { "snippetSupport": false } },
                    "definition": { "linkSupport": true },
                }},
            }}),
        )?;

        let pending = Pending::default();
        let (diagnostics, receiver) = smol::channel::unbounded();
        std::thread::spawn({
            let (stdin, pending, uri) = (stdin.clone(), pending.clone(), uri.clone());
            let language = language.to_owned();
            move || -> Result<()> {
                loop {
                    let message = read(&mut reader)?;
                    match (message["method"].as_str(), message["id"].as_u64()) {
                        (None, Some(0)) => {
                            write(
                                &stdin,
                                &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
                            )?;
                            write(
                                &stdin,
                                &json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {
                                    "textDocument": { "uri": uri, "languageId": language, "version": 0, "text": text },
                                }}),
                            )?;
                        }
                        (None, Some(id)) => {
                            if let Some(sender) = pending.lock().unwrap().remove(&id) {
                                let reply = match message["error"]["message"].as_str() {
                                    Some(error) => Err(anyhow!("{error}")),
                                    None => Ok(message["result"].clone()),
                                };
                                let _ = sender.send_blocking(reply);
                            }
                        }
                        (Some("textDocument/publishDiagnostics"), _) => {
                            let params = &message["params"];
                            if params["uri"] == uri.as_str() {
                                let list = serde_json::from_value(params["diagnostics"].clone());
                                diagnostics.send_blocking(list.unwrap_or_default())?;
                            }
                        }
                        // The server asks for settings and progress tokens. "null" accepts both.
                        (Some(method), _) if !message["id"].is_null() => {
                            let result = if method == "workspace/configuration" {
                                let count =
                                    message["params"]["items"].as_array().map_or(0, Vec::len);
                                json!(vec![Value::Null; count])
                            } else {
                                Value::Null
                            };
                            write(
                                &stdin,
                                &json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }),
                            )?;
                        }
                        _ => {}
                    }
                }
            }
        });
        let server = Self {
            stdin,
            child: Mutex::new(child),
            pending,
            next: AtomicU64::new(1),
            version: AtomicU64::new(1),
            uri,
        };
        Ok((Rc::new(server), receiver))
    }

    pub fn changed(&self, text: &str) {
        let version = self.version.fetch_add(1, Ordering::Relaxed);
        let _ = write(
            &self.stdin,
            &json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
                "textDocument": { "uri": self.uri, "version": version },
                "contentChanges": [{ "text": text }],
            }}),
        );
    }

    fn at<T: 'static + Send>(
        &self,
        method: &str,
        text: &Rope,
        offset: usize,
        cx: &mut App,
        parse: impl FnOnce(Value) -> Result<T> + 'static + Send,
    ) -> Task<Result<T>> {
        let position = text.offset_to_position(offset);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = smol::channel::bounded(1);
        self.pending.lock().unwrap().insert(id, sender);
        let sent = write(
            &self.stdin,
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": {
                "textDocument": { "uri": self.uri }, "position": position,
            }}),
        );
        cx.background_spawn(async move {
            sent?;
            parse(receiver.recv().await??)
        })
    }
}

/// The editor owns its providers, so this wrapper shares one server.
#[derive(Clone)]
pub struct Provider(pub Rc<Server>);

impl HoverProvider for Provider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        self.0.at("textDocument/hover", text, offset, cx, |v| {
            Ok(serde_json::from_value(v)?)
        })
    }
}

impl DefinitionProvider for Provider {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        self.0.at("textDocument/definition", text, offset, cx, |v| {
            Ok(serde_json::from_value::<Option<_>>(v)?.unwrap_or_default())
        })
    }
}

impl CompletionProvider for Provider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        // The request must follow the edit that caused it.
        self.0.changed(&text.to_string());
        self.0.at("textDocument/completion", text, offset, cx, |v| {
            Ok(
                serde_json::from_value::<Option<_>>(v)?
                    .unwrap_or(CompletionResponse::Array(vec![])),
            )
        })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text
            .chars()
            .all(|c| c == '.' || c == '_' || c.is_alphanumeric())
    }
}

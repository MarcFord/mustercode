//! Stands in for an agent in tests, without a network or an account.
//!
//! Named `claude` it behaves like Claude Code in a terminal, hooks included.
//! With the argument `acp` it speaks the Agent Client Protocol.
//! With the argument `lsp` it is a language server, with `dap` a debugger.
//! Named `gh` or `glab` it answers with the files that a test put next to it.

use std::{
    fs::OpenOptions,
    io::{BufRead, Read as _, Write as _, stdin},
    process::{Command, Stdio},
};

use serde_json::{Value, json};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("acp") => acp(),
        Some("lsp") => language_server(),
        Some("dap") => debugger(),
        Some("api") => forge(&arguments),
        _ => claude(&arguments),
    }
}

/// Reads one message with a length before it.
fn next(input: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).unwrap() == 0 {
            return None;
        }
        match line.trim_end().split_once(": ") {
            Some((_, value)) => length = value.parse().unwrap(),
            None => break,
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body).unwrap();
    Some(serde_json::from_slice(&body).unwrap())
}

fn send(message: &Value) {
    let text = message.to_string();
    print!("Content-Length: {}\r\n\r\n{text}", text.len());
    std::io::stdout().flush().unwrap();
}

/// Stops at each breakpoint in turn, and then ends.
fn debugger() {
    let mut input = stdin().lock();
    let mut lines = vec![];
    let mut program = Value::Null;
    let event = |event: &str, body: Value| {
        send(&json!({ "seq": 0, "type": "event", "event": event, "body": body }));
    };
    while let Some(message) = next(&mut input) {
        let command = message["command"].as_str().unwrap();
        let arguments = &message["arguments"];
        let line = lines.first().cloned().unwrap_or_default();
        let answer = match command {
            "initialize" => json!({ "supportsConfigurationDoneRequest": true }),
            "stackTrace" => json!({ "stackFrames": [{ "id": 1, "name": "main", "line": line,
                "column": 1, "source": { "path": program } }] }),
            "evaluate" => json!({ "result": "3", "variablesReference": 0 }),
            _ => json!({}),
        };
        send(&json!({ "seq": 0, "type": "response", "request_seq": message["seq"],
            "success": true, "command": command, "body": answer }));
        match command {
            "launch" => {
                program = arguments["program"].clone();
                event("output", json!({ "output": arguments["args"].to_string() }));
                event("initialized", json!({}));
            }
            "setBreakpoints" => {
                let points = arguments["breakpoints"].as_array().unwrap().iter();
                lines = points.map(|point| point["line"].clone()).collect();
            }
            "configurationDone" | "continue" => {
                if command == "continue" {
                    lines.remove(0);
                }
                if lines.is_empty() {
                    event("exited", json!({ "exitCode": 7 }));
                    event("terminated", json!({}));
                } else {
                    event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
            }
            "disconnect" => return,
            _ => {}
        }
    }
}

/// Finds a problem in each line that says "wrong". A document is only replaced
/// as a whole.
fn language_server() {
    let mut input = stdin().lock();
    let send = |message: Value| send(&message);
    while let Some(message) = next(&mut input) {
        let params = &message["params"];
        let reply = |result: Value| {
            send(json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }));
        };
        let check = |text: &Value| {
            let lines = text.as_str().unwrap().lines().enumerate();
            let wrong = lines.filter(|(_, line)| line.contains("wrong"));
            let at = |line, character| json!({ "line": line, "character": character });
            let problems: Vec<_> = wrong
                .map(|(line, _)| {
                    json!({ "message": "This is wrong",
                        "range": { "start": at(line, 0), "end": at(line, 5) } })
                })
                .collect();
            send(json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                "params": { "uri": params["textDocument"]["uri"], "diagnostics": problems } }));
        };
        match message["method"].as_str().unwrap() {
            "initialize" => reply(json!({ "capabilities": { "hoverProvider": true } })),
            "textDocument/didOpen" => check(&params["textDocument"]["text"]),
            // Says which file it was as a problem in that file's neighbour.
            "workspace/didChangeWatchedFiles" => {
                let uri = params["changes"][0]["uri"].as_str().unwrap();
                let (folder, name) = uri.rsplit_once('/').unwrap();
                let problem = json!({ "message": name, "severity": params["changes"][0]["type"] });
                send(json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                    "params": { "uri": format!("{folder}/a.txt"), "diagnostics": [problem] } }));
            }
            "textDocument/didChange" => check(&params["contentChanges"][0]["text"]),
            "textDocument/hover" => reply(json!({ "contents": "what it means" })),
            "shutdown" => reply(Value::Null),
            "exit" => return,
            _ => {}
        }
    }
}

/// Finds the answer in `forge.json`: a list of what a request must contain, and
/// its answer. Every request that changes something goes to `forge.log`.
fn forge(arguments: &[String]) {
    let mut input = String::new();
    if arguments.iter().any(|argument| argument == "--input") {
        stdin().read_to_string(&mut input).unwrap();
    }
    let folder = std::env::current_exe().unwrap().parent().unwrap().to_owned();
    let answers = std::fs::read_to_string(folder.join("forge.json")).unwrap();
    let answers: Vec<(String, Value)> = serde_json::from_str(&answers).unwrap();
    let request = format!("{} {input}", arguments[1..].join(" "));
    if !request.contains("--method GET") && !request.contains("query($") {
        let mut log = OpenOptions::new();
        let mut log = log.create(true).append(true).open(folder.join("forge.log")).unwrap();
        writeln!(log, "{request}").unwrap();
    }
    match answers.iter().find(|(part, _)| request.contains(part)) {
        Some((_, Value::String(text))) => print!("{text}"),
        Some((_, answer)) => print!("{answer}"),
        None => {
            eprintln!("gh: Not Found (HTTP 404)");
            std::process::exit(1);
        }
    }
}

fn claude(arguments: &[String]) {
    let after = |name: &str| {
        let index = arguments.iter().position(|argument| argument == name)?;
        arguments.get(index + 1).cloned()
    };
    let settings: Value = serde_json::from_str(&after("--settings").unwrap()).unwrap();
    let hook = |event: &str| {
        let command = settings["hooks"][event][0]["hooks"][0]["command"].as_str().unwrap();
        let (program, argument) = command.rsplit_once(' ').unwrap();
        let mut child = Command::new(program.trim_matches('\''))
            .arg(argument)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        // Like the real one, it does not tell its mode when it starts.
        let mode = (event != "SessionStart")
            .then(|| after("--permission-mode").unwrap_or_else(|| "default".into()));
        let input = json!({
            "hook_event_name": event,
            "session_id": "conversation-1",
            "permission_mode": mode,
            "source": "startup",
            "tool_name": "Bash",
            "tool_input": { "command": "make" },
        });
        write!(child.stdin.take().unwrap(), "{input}").unwrap();
        child.wait().unwrap();
    };
    print!("\x1b]0;\u{2733} Claude Code\x07");
    println!("resumed: {}", after("--resume").as_deref().unwrap_or("nothing"));
    hook("SessionStart");
    println!("ready");
    let mut lines = stdin().lines().map_while(Result::ok);
    while let Some(line) = lines.next() {
        hook("UserPromptSubmit");
        if line.contains("ask") {
            println!("may I?");
            hook("PermissionRequest");
            let answer = lines.next().unwrap();
            println!("you said {answer}");
            hook("PostToolUse");
        }
        println!("finished: {line}");
        hook("Stop");
    }
}

fn acp() {
    // Lets a test count how often it was started.
    let mut starts = OpenOptions::new().create(true).append(true).open("starts").unwrap();
    writeln!(starts, "started").unwrap();
    let send = |message: Value| {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{message}").unwrap();
        out.flush().unwrap();
    };
    let update = |update: Value| {
        send(json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "s1", "update": update },
        }));
    };
    let say = |text: &str| {
        let content = json!({ "type": "text", "text": text });
        update(json!({ "sessionUpdate": "agent_message_chunk", "content": content }));
    };
    let mut prompt_id = Value::Null;
    for line in stdin().lines().map_while(Result::ok) {
        let message: Value = serde_json::from_str(&line).unwrap();
        let id = message["id"].clone();
        let reply = |result: Value| send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        match message["method"].as_str() {
            Some("initialize") => {
                let capabilities = json!({ "loadSession": true });
                reply(json!({ "protocolVersion": 1, "agentCapabilities": capabilities }));
            }
            Some("session/new") => {
                reply(json!({ "sessionId": "s1", "modes": { "currentModeId": "default" } }));
            }
            Some("session/load") => {
                let content = json!({ "type": "text", "text": "old prompt" });
                update(json!({ "sessionUpdate": "user_message_chunk", "content": content }));
                say("old answer");
                reply(json!({}));
            }
            Some("session/prompt") => {
                prompt_id = id;
                say("let me ");
                say("write that");
                update(json!({
                    "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Write a.txt",
                    "status": "pending",
                }));
                send(json!({
                    "jsonrpc": "2.0", "id": 99, "method": "session/request_permission",
                    "params": {
                        "sessionId": "s1",
                        "toolCall": { "toolCallId": "t1" },
                        "options": [
                            { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                            { "optionId": "no", "name": "Reject", "kind": "reject_once" },
                        ],
                    },
                }));
            }
            None if id == 99 => {
                let option = message["result"]["outcome"]["optionId"].as_str().unwrap_or("-");
                update(json!({
                    "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                }));
                say(&format!("you chose {option}"));
                let result = json!({ "stopReason": "end_turn" });
                send(json!({ "jsonrpc": "2.0", "id": prompt_id, "result": result }));
            }
            _ => {}
        }
    }
}

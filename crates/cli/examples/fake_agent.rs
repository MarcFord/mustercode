//! Stands in for an agent in tests, without a network or an account.
//!
//! Named `claude` it behaves like Claude Code in a terminal, hooks included.
//! With the argument `acp` it speaks the Agent Client Protocol.

use std::{
    fs::OpenOptions,
    io::{Write as _, stdin},
    process::{Command, Stdio},
};

use serde_json::{Value, json};

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("acp") => acp(),
        _ => claude(&arguments),
    }
}

fn claude(arguments: &[String]) {
    let after = |name: &str| {
        let index = arguments.iter().position(|argument| argument == name)?;
        arguments.get(index + 1).cloned()
    };
    let settings: Value = serde_json::from_str(&after("--settings").unwrap()).unwrap();
    let hook = |event: &str| {
        let command = settings["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let (program, argument) = command.rsplit_once(' ').unwrap();
        let mut child = Command::new(program.trim_matches('\''))
            .arg(argument)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let input = json!({
            "hook_event_name": event,
            "session_id": "conversation-1",
            "permission_mode": "default",
            "source": "startup",
        });
        write!(child.stdin.take().unwrap(), "{input}").unwrap();
        child.wait().unwrap();
    };
    print!("\x1b]0;\u{2733} Claude Code\x07");
    println!(
        "resumed: {}",
        after("--resume").as_deref().unwrap_or("nothing")
    );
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
    let mut starts = OpenOptions::new()
        .create(true)
        .append(true)
        .open("starts")
        .unwrap();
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
                let option = message["result"]["outcome"]["optionId"]
                    .as_str()
                    .unwrap_or("-");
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

//! What we know about particular agents.

use std::path::Path;

use mustercode_protocol::{Agent, Kind, Report, State};
use serde_json::{Value, json};

use crate::environment::Environment;

/// The hidden command that Claude Code's hooks run.
pub const HOOK_COMMAND: &str = "hook";

/// Each agent, and the arguments that continue one of its conversations.
const AGENTS: &[(&str, &[&str])] = &[
    ("claude", &["--resume"]),
    ("codex", &["resume"]),
    ("grok", &["--resume"]),
    ("opencode", &["--session"]),
];

/// What to offer when the user starts something new.
const CHOICES: &[(&str, Kind, &[&str])] = &[
    ("Claude Code", Kind::Terminal, &["claude"]),
    ("Codex", Kind::Terminal, &["codex"]),
    ("Grok", Kind::Terminal, &["grok"]),
    ("OpenCode", Kind::Terminal, &["opencode"]),
    ("Claude Code (ACP)", Kind::Acp, &["claude-agent-acp"]),
    ("OpenCode (ACP)", Kind::Acp, &["opencode", "acp"]),
];

/// The agents that are installed. This does not start any of them.
pub fn installed(environment: &Environment) -> Vec<Agent> {
    // Windows does not distinguish "PATH" from "Path".
    let path = environment.iter().find(|(name, _)| name.eq_ignore_ascii_case("PATH"));
    let directories: Vec<_> =
        path.map_or(vec![], |(_, path)| std::env::split_paths(path).collect());
    let endings: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat"] } else { &[""] };
    let exists = |program: &str| {
        directories.iter().any(|directory| {
            endings.iter().any(|ending| directory.join(format!("{program}{ending}")).is_file())
        })
    };
    let choices = CHOICES.iter().filter(|(_, _, command)| exists(command[0]));
    let agent = |(name, kind, command): &(&str, Kind, &[&str])| Agent {
        name: name.to_string(),
        kind: *kind,
        command: command.iter().map(|word| word.to_string()).collect(),
    };
    choices.map(agent).collect()
}

const SHELLS: &[&str] =
    &["bash", "cmd", "dash", "fish", "ksh", "nu", "powershell", "pwsh", "sh", "zsh"];

/// Programs that run an agent given as their first argument.
const INTERPRETERS: &[&str] = &["bun", "deno", "env", "node", "python", "python3", "bash", "sh"];

pub fn program(word: &str) -> &str {
    Path::new(word).file_stem().and_then(|stem| stem.to_str()).unwrap_or_default()
}

/// The agent a command runs, if it is one we know.
pub fn identify(command: &[String]) -> Option<&'static str> {
    let known =
        |word: &String| AGENTS.iter().map(|(name, _)| *name).find(|name| *name == program(word));
    let first = command.first()?;
    known(first).or_else(|| {
        let interpreted = INTERPRETERS.contains(&program(first));
        let script = command[1..].iter().find(|word| !word.starts_with('-'));
        script.filter(|_| interpreted).and_then(known)
    })
}

/// How to start a restored session.
#[derive(Debug, PartialEq, Eq)]
pub enum Restore {
    Run(Vec<String>),
    /// Running it again could repeat its effects.
    Leave,
}

/// Only shells and agents start again by themselves. An agent's original
/// arguments can hold a prompt, so a resumed one gets none of them.
pub fn restore(command: &[String], conversation: Option<&str>) -> Restore {
    let Some(first) = command.first() else {
        return Restore::Leave;
    };
    let agent = AGENTS.iter().find(|(name, _)| *name == program(first));
    if let (Some((_, resume)), Some(conversation)) = (agent, conversation) {
        let resume = resume.iter().map(|word| word.to_string());
        let words = [first.clone()].into_iter().chain(resume).chain([conversation.to_owned()]);
        return Restore::Run(words.collect());
    }
    let shell = SHELLS.contains(&program(first).trim_start_matches('-'));
    if command.len() == 1 && (shell || agent.is_some()) {
        return Restore::Run(command.to_vec());
    }
    Restore::Leave
}

/// Extra arguments that make an agent report its state to us.
pub fn reporting_arguments(command: &[String], exe: &str) -> Vec<String> {
    let is_claude = command.first().is_some_and(|first| program(first) == "claude");
    let has_settings = command.iter().any(|word| word.starts_with("--settings"));
    // Commands such as "claude mcp" take no settings.
    let plain = command.get(1).is_none_or(|word| word.starts_with('-'));
    if !is_claude || has_settings || !plain {
        return vec![];
    }
    // Hooks run in a POSIX shell on every platform, which reads "\" as an escape.
    let exe = if cfg!(windows) { exe.replace('\\', "/") } else { exe.to_owned() };
    let command = format!("'{}' {HOOK_COMMAND}", exe.replace('\'', r"'\''"));
    let hook = json!([{ "hooks": [{ "type": "command", "command": command, "timeout": 5 }] }]);
    let events = ["SessionStart", "UserPromptSubmit", "PermissionRequest", "PostToolUse", "Stop"];
    let hooks: serde_json::Map<_, _> =
        events.iter().map(|event| (event.to_string(), hook.clone())).collect();
    vec!["--settings".into(), json!({ "hooks": hooks }).to_string()]
}

/// Reads what Claude Code tells its hooks.
pub fn report_from_hook(input: &Value) -> Report {
    let event = input["hook_event_name"].as_str().unwrap_or_default();
    let state = match event {
        // This also comes in the middle of a turn, when Claude compacts.
        "SessionStart" if input["source"] != "compact" => Some(State::Idle),
        "UserPromptSubmit" | "PostToolUse" => Some(State::Working),
        "PermissionRequest" => Some(State::NeedsYou),
        "Stop" => Some(State::Done),
        _ => None,
    };
    // Before the first prompt there is no conversation that could be resumed.
    let conversation = (event != "SessionStart").then(|| input["session_id"].as_str()).flatten();
    let asks = (event == "PermissionRequest").then(|| {
        let tool = input["tool_name"].as_str().unwrap_or("a tool");
        // Only what makes the request recognisable. The terminal has the rest.
        let details = ["command", "file_path", "url", "description"];
        let detail = details.iter().find_map(|name| input["tool_input"][name].as_str());
        detail.map_or(tool.to_owned(), |detail| format!("{tool}: {detail}"))
    });
    Report {
        asks,
        state,
        conversation: conversation.map(Into::into),
        unattended: input["permission_mode"]
            .as_str()
            .map(|mode| is_unattended(mode).unwrap_or(true)),
    }
}

/// Whether an agent in this permission mode acts without asking.
pub fn is_unattended(mode: &str) -> Option<bool> {
    match mode {
        "default" | "manual" | "plan" | "acceptEdits" | "read-only" => Some(false),
        "auto" | "bypassPermissions" | "dontAsk" | "full-access" => Some(true),
        _ => None,
    }
}

/// Whether an agent started like this acts without asking, as far as its
/// arguments say. Its own settings can say so too, and we do not read those.
pub fn starts_unattended(command: &[String]) -> bool {
    // It allows everything unless the user's settings say otherwise.
    if identify(command) == Some("opencode") {
        return true;
    }
    command.iter().enumerate().any(|(at, word)| {
        let (name, value) = match word.split_once('=') {
            Some((name, value)) => (name, value),
            None => (word.as_str(), command.get(at + 1).map_or("", String::as_str)),
        };
        match name {
            "--dangerously-skip-permissions"
            | "--dangerously-bypass-approvals-and-sandbox"
            | "--yolo"
            | "--full-auto"
            | "--approve-for-me"
            | "--always-approve" => true,
            "--permission-mode" => is_unattended(value).unwrap_or(true),
            "-a" | "--ask-for-approval" => value == "never",
            "-s" | "--sandbox" => value == "danger-full-access",
            "-c" | "--config" => value.split_once('=').is_some_and(|(key, value)| {
                let value = value.trim().trim_matches(['"', '\'']);
                matches!(
                    (key.trim(), value),
                    ("approval_policy", "never") | ("sandbox_mode", "danger-full-access")
                )
            }),
            _ => false,
        }
    })
}

/// Whether the last lines of Claude Code's screen say that it acts without
/// asking. Its hooks do not tell before the first prompt, nor when the user
/// changes the mode.
pub fn shows_unattended(screen: &str) -> bool {
    let last = screen.lines().rev().filter(|line| !line.trim().is_empty()).take(6);
    let modes = ["bypass permissions on", "auto mode on", "don't ask on"];
    last.into_iter().any(|line| modes.iter().any(|mode| line.contains(mode)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(String::from).collect()
    }

    #[test]
    fn finds_installed_agents() {
        let directory = tempfile::tempdir().unwrap();
        let ending = if cfg!(windows) { ".cmd" } else { "" };
        std::fs::write(directory.path().join(format!("opencode{ending}")), "").unwrap();
        let path = directory.path().to_str().unwrap().to_owned();
        let found = installed(&Environment::from([("PATH".into(), path)]));
        let names: Vec<_> = found.iter().map(|agent| agent.name.as_str()).collect();
        assert_eq!(names, ["OpenCode", "OpenCode (ACP)"]);
    }

    #[test]
    fn identifies_agents() {
        for (line, agent) in [
            ("claude", Some("claude")),
            ("/usr/bin/claude --model x", Some("claude")),
            ("node /lib/codex/bin/codex.js", Some("codex")),
            ("env -i opencode", Some("opencode")),
            ("vim claude.md", None),
            ("grep claude", None),
        ] {
            assert_eq!(identify(&words(line)), agent, "{line}");
        }
    }

    #[test]
    fn restores_only_what_is_safe_to_repeat() {
        let run = |line: &str| Restore::Run(words(line));
        assert_eq!(restore(&words("zsh"), None), run("zsh"));
        assert_eq!(restore(&words("claude"), None), run("claude"));
        assert_eq!(restore(&words("claude --model x"), Some("abc")), run("claude --resume abc"));
        assert_eq!(restore(&words("codex"), Some("abc")), run("codex resume abc"));
        for line in ["make deploy", "bash deploy.sh", "claude delete-everything"] {
            assert_eq!(restore(&words(line), None), Restore::Leave, "{line}");
        }
    }

    #[test]
    fn claude_gets_hooks_unless_it_has_its_own_settings() {
        let arguments = reporting_arguments(&words("claude --model x"), "/a b/it's");
        assert_eq!(arguments[0], "--settings");
        let settings: Value = serde_json::from_str(&arguments[1]).unwrap();
        let command = &settings["hooks"]["Stop"][0]["hooks"][0]["command"];
        assert_eq!(command, r"'/a b/it'\''s' hook");
        for line in ["claude --settings x", "claude mcp list", "codex", "zsh"] {
            assert!(reporting_arguments(&words(line), "x").is_empty(), "{line}");
        }
    }

    #[test]
    fn knows_who_acts_without_asking() {
        for (line, unattended) in [
            ("claude", false),
            ("claude --permission-mode plan", false),
            ("claude --permission-mode manual", false),
            ("claude --permission-mode=auto", true),
            ("claude --permission-mode something-new", true),
            ("claude --dangerously-skip-permissions", true),
            ("claude --allow-dangerously-skip-permissions", false),
            ("codex -a on-request -s workspace-write", false),
            ("codex -a never", true),
            ("codex -c approval_policy=\"never\"", true),
            ("codex --sandbox danger-full-access", true),
            ("node /lib/codex.js --yolo", true),
            ("grok --always-approve", true),
            ("opencode acp", true),
        ] {
            assert_eq!(starts_unattended(&words(line)), unattended, "{line}");
        }
        let screen = |mode: &str| format!("auto mode on\n1\n2\n3\n4\n5\n> \n  {mode}\n\n");
        for mode in ["bypass permissions on (shift+tab)", "auto mode on", "don't ask on"] {
            assert!(shows_unattended(&screen(mode)), "{mode}");
        }
        for mode in ["manual mode on", "accept edits on", "plan mode on"] {
            assert!(!shows_unattended(&screen(mode)), "{mode}");
        }
    }

    #[test]
    fn reads_hooks() {
        let hook = |event: &str| {
            report_from_hook(&json!({
                "hook_event_name": event, "session_id": "s", "permission_mode": "bypassPermissions",
            }))
        };
        assert_eq!(hook("Stop").state, Some(State::Done));
        assert_eq!(hook("Stop").unattended, Some(true));
        assert_eq!(hook("Stop").conversation.as_deref(), Some("s"));
        assert_eq!(hook("SessionStart").conversation, None);
        let ask = json!({
            "hook_event_name": "PermissionRequest", "tool_name": "Bash",
            "tool_input": { "command": "make test" },
        });
        assert_eq!(report_from_hook(&ask).asks.as_deref(), Some("Bash: make test"));
    }
}

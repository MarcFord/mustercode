//! The environment programs are started with.
//!
//! A program started from the desktop does not have what the user's shell
//! sets up, such as `PATH`. So we ask a login shell for its environment.

use std::{
    collections::BTreeMap,
    io::{Read as _, Write as _},
    process::Stdio,
    sync::OnceLock,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{DIR_VARIABLE, SESSION_VARIABLE};

use crate::platform;

/// The hidden command that prints the environment as JSON after [`MARKER`].
pub const PRINT_COMMAND: &str = "print-environment";
/// Separates our output from anything the shell's startup files print.
const MARKER: &str = "\u{1}mustercode-environment\u{1}";
const TIMEOUT: Duration = Duration::from_secs(10);

/// Describe the program that started the daemon, not the ones it starts.
const REMOVED: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SSE_PORT",
    "COLUMNS",
    "LINES",
    "OLDPWD",
    "PWD",
    "SHLVL",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TMUX",
    "TMUX_PANE",
    "_",
    DIR_VARIABLE,
    SESSION_VARIABLE,
];

pub type Environment = BTreeMap<String, String>;

/// Loaded once. Never log this: it can hold secrets.
#[derive(Default)]
pub struct UserEnvironment(OnceLock<Environment>);

impl UserEnvironment {
    /// The first call can take as long as the user's shell takes to start.
    pub fn get(&self) -> &Environment {
        self.0.get_or_init(|| {
            let mut environment = from_login_shell().unwrap_or_else(|error| {
                crate::log(format_args!(
                    "using the daemon's own environment: {error:#}"
                ));
                current()
            });
            environment.retain(|name, _| !REMOVED.contains(&name.as_str()));
            environment
        })
    }
}

fn current() -> Environment {
    let lossy = |value: std::ffi::OsString| value.to_string_lossy().into_owned();
    std::env::vars_os()
        .map(|(name, value)| (lossy(name), lossy(value)))
        .collect()
}

/// Run by the login shell.
pub fn print() -> Result<()> {
    let json = serde_json::to_string(&current())?;
    write!(std::io::stdout(), "{MARKER}{json}{MARKER}")?;
    Ok(())
}

fn from_login_shell() -> Result<Environment> {
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .context("the program's path is not valid text")?;
    let Some(mut command) = platform::login_shell(exe, PRINT_COMMAND) else {
        return Ok(current());
    };
    for name in REMOVED {
        command.env_remove(name);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child.stdout.take().context("no output")?;
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0; 8192];
        // Something the startup files left running can hold the output open,
        // so stop at the second marker instead of the end.
        while let Ok(count @ 1..) = stdout.read(&mut buffer) {
            output.extend_from_slice(&buffer[..count]);
            if let Some(json) = between_markers(&String::from_utf8_lossy(&output)) {
                let _ = sender.send(json.to_owned());
                return;
            }
        }
    });
    let started = Instant::now();
    let json = receiver.recv_timeout(TIMEOUT);
    if json.is_err() {
        platform::kill(child.id());
    }
    std::thread::spawn(move || child.wait());
    let Ok(json) = json else {
        bail!(
            "the login shell gave no answer in {:.1?}",
            started.elapsed()
        );
    };
    Ok(serde_json::from_str(&json)?)
}

fn between_markers(output: &str) -> Option<&str> {
    let (_, rest) = output.split_once(MARKER)?;
    Some(rest.split_once(MARKER)?.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_what_startup_files_print() {
        let output = format!("welcome!\n{MARKER}{{\"A\":\"1\"}}{MARKER}bye");
        assert_eq!(between_markers(&output), Some("{\"A\":\"1\"}"));
        assert_eq!(between_markers(&format!("{MARKER}{{\"A\"")), None);
    }
}

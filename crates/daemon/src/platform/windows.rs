use std::{
    os::windows::process::CommandExt as _,
    process::{Command, Stdio},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn own_group(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

fn taskkill(arguments: &[&str], pid: u32) {
    let _ = Command::new("taskkill")
        .args(arguments)
        .args(["/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Asks a process and those it started to end.
pub fn hang_up(pid: u32) {
    taskkill(&[], pid);
}

pub fn kill(pid: u32) {
    taskkill(&["/F"], pid);
}

/// Not available yet, so an agent started by hand inside a shell is not
/// recognised on Windows. See docs/platforms.md.
pub fn command_line(_pid: u32) -> Option<Vec<String>> {
    None
}

/// Windows programs share one environment, so there is nothing to load.
pub fn login_shell(_program: &str, _argument: &str) -> Option<Command> {
    None
}

/// Not known to help here.
pub fn release_memory() {}

pub fn default_shell() -> String {
    std::env::var("COMSPEC").unwrap_or("cmd.exe".into())
}

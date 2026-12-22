use std::{os::unix::process::CommandExt as _, process::Command};

/// Lets [`hang_up`] and [`kill`] reach the processes the command starts.
pub fn own_group(command: &mut Command) {
    command.process_group(0);
}

fn signal(group: u32, signal: libc::c_int) {
    if let Ok(group) = libc::pid_t::try_from(group)
        && group > 1
    {
        // SAFETY: sends a signal and touches no memory.
        unsafe { libc::kill(-group, signal) };
    }
}

/// Asks a process group to end.
pub fn hang_up(group: u32) {
    signal(group, libc::SIGHUP);
    // A stopped process handles the signal only once it continues.
    signal(group, libc::SIGCONT);
}

pub fn kill(group: u32) {
    signal(group, libc::SIGKILL);
}

/// The program and arguments of a running process.
#[cfg(target_os = "linux")]
pub fn command_line(pid: u32) -> Option<Vec<String>> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let words = bytes.split(|byte| *byte == 0).filter(|word| !word.is_empty());
    Some(words.map(|word| String::from_utf8_lossy(word).into_owned()).collect())
}

/// The program and arguments of a running process.
#[cfg(not(target_os = "linux"))]
pub fn command_line(pid: u32) -> Option<Vec<String>> {
    let output =
        Command::new("ps").args(["-o", "command=", "-p", &pid.to_string()]).output().ok()?;
    let line = String::from_utf8_lossy(&output.stdout);
    Some(line.split_whitespace().map(String::from).collect())
}

/// Runs a command the way the user's own terminal would, or `None` when this
/// platform's programs already share one environment.
pub fn login_shell(program: &str, argument: &str) -> Option<Command> {
    let shell = default_shell();
    let quoted = format!("'{}'", program.replace('\'', r"'\''"));
    let mut command = Command::new(shell);
    command.args(["-i", "-l", "-c", &format!("{quoted} {argument}")]);
    mustercode_protocol::detach(&mut command);
    Some(command)
}

/// Gives memory that we have freed back to the system.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn release_memory() {
    // SAFETY: has no requirements.
    unsafe { libc::malloc_trim(0) };
}

/// Not needed elsewhere, or not known to help.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn release_memory() {}

pub fn default_shell() -> String {
    std::env::var("SHELL").ok().filter(|shell| !shell.is_empty()).unwrap_or("/bin/sh".into())
}

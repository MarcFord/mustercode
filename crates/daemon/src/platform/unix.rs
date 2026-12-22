use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
        process::CommandExt as _,
    },
    path::{Path, PathBuf},
    process::Command,
};

use super::Paths;

pub fn default_paths() -> Option<Paths> {
    let home = std::env::home_dir()?;
    let from = |variable: &str| {
        std::env::var_os(variable).map(PathBuf::from).filter(|path| path.is_absolute())
    };
    let config = from("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("mustercode");
    if cfg!(target_os = "macos") {
        let state = home.join("Library/Application Support/Mustercode");
        return Some(Paths { state, config });
    }
    let state = from("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state"));
    let state = state.join("mustercode");
    Some(Paths { state, config })
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

pub fn private_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Runs the command in its own session: closing the terminal or window that
/// started it does not end it, and it cannot read from that terminal.
pub fn detach(command: &mut Command) {
    // SAFETY: `setsid` may be called between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    };
}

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
    let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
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
    detach(&mut command);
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

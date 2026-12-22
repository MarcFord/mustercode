use std::{
    fs::{self, File},
    io,
    os::windows::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use super::Paths;

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn default_paths() -> Option<Paths> {
    // Windows gives only the user, administrators and the system access to it.
    let state = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Mustercode");
    let config = PathBuf::from(std::env::var_os("APPDATA")?).join("Mustercode");
    Some(Paths { state, config })
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

pub fn private_file(path: &Path) -> io::Result<File> {
    File::create(path)
}

/// Starts the command without a console, and apart from the caller's streams.
pub fn detach(command: &mut Command) {
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
        System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
    };
    // A child gets every handle that can be inherited, even when its own
    // streams are set. The daemon would then hold our output open, and whoever
    // reads it would wait for as long as the daemon runs.
    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: both accept any handle, and fail for one that is not valid.
        unsafe { SetHandleInformation(GetStdHandle(stream), HANDLE_FLAG_INHERIT, 0) };
    }
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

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

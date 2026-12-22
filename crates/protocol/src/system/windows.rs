use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::process::CommandExt as _,
    path::{Path, PathBuf},
    process::Command,
};

use crate::Paths;

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Not known to help here.
pub fn release_memory() {}

/// Not known to help here.
pub fn share_memory() {}

pub fn default_paths() -> Option<Paths> {
    // Windows gives only the user, administrators and the system access to it.
    let state = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Mustercode");
    let config = PathBuf::from(std::env::var_os("APPDATA")?).join("Mustercode");
    Some(Paths { worktrees: state.join("worktrees"), state, config })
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

/// Opens a private file to add to its end.
pub fn private_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).create(true).open(path)
}

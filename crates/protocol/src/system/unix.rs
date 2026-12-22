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

use crate::Paths;

pub fn default_paths() -> Option<Paths> {
    let home = std::env::home_dir()?;
    let from = |variable: &str| {
        std::env::var_os(variable).map(PathBuf::from).filter(|path| path.is_absolute())
    };
    let config = from("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("mustercode");
    if cfg!(target_os = "macos") {
        let state = home.join("Library/Application Support/Mustercode");
        let worktrees = home.join(".local/state/mustercode/worktrees");
        return Some(Paths { state, config, worktrees });
    }
    let state = from("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state"));
    let state = state.join("mustercode");
    Some(Paths { worktrees: state.join("worktrees"), state, config })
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

/// Opens a private file to add to its end.
pub fn private_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().append(true).create(true).mode(0o600).open(path)
}

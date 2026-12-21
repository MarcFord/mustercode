//! Everything that differs between operating systems.
//!
//! `unix.rs` and `windows.rs` provide the same functions.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::{fs, io, path::PathBuf};

use anyhow::{Context as _, Result};
use mustercode_protocol::DIR_VARIABLE;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

/// Where the daemon keeps its files. All are private to the current user.
#[derive(Clone, Debug)]
pub struct Paths {
    /// Survives a reboot. Also holds the socket: a runtime directory can be
    /// removed at logout, which would cut off a daemon that is still running.
    pub state: PathBuf,
    /// Written by the user.
    pub config: PathBuf,
}

impl Paths {
    pub fn find() -> Result<Self> {
        if let Some(dir) = std::env::var_os(DIR_VARIABLE) {
            let dir = PathBuf::from(dir);
            return Ok(Self {
                state: dir.clone(),
                config: dir,
            });
        }
        default_paths().context("could not find the home directory")
    }

    pub fn create(&self) -> io::Result<()> {
        private_dir(&self.state)
    }

    pub fn socket(&self) -> PathBuf {
        self.state.join("daemon.sock")
    }

    pub fn lock(&self) -> PathBuf {
        self.state.join("daemon.lock")
    }

    pub fn log(&self) -> PathBuf {
        self.state.join("daemon.log")
    }

    pub fn sessions(&self) -> PathBuf {
        self.state.join("sessions.json")
    }
}

/// Replaces a file completely or not at all, even if the machine stops.
pub fn write_private(path: &std::path::Path, contents: &[u8]) -> io::Result<()> {
    use io::Write as _;
    let temporary = path.with_extension("new");
    let mut file = private_file(&temporary)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
}

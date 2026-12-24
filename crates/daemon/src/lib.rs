//! Owns every agent and terminal, so that windows can come and go.
//!
//! This crate must not depend on any user interface code.

mod acp;
pub mod agents;
mod core;
mod debug;
mod detect;
pub mod environment;
mod extensions;
mod forge;
mod git;
mod history;
mod language;
mod merges;
mod messages;
mod notify;
pub mod platform;
mod prompts;
mod review;
mod runs;
mod server;
mod settings;
mod store;
mod terminal;
mod tool;
mod track;

use std::{
    fmt::Arguments,
    fs::{File, OpenOptions},
    io::Write as _,
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::SystemTime,
};

use anyhow::Result;
use mustercode_protocol::{Paths, private_file};
pub use server::run;

const MAX_LOG: u64 = 1024 * 1024;
static LOG: OnceLock<Mutex<File>> = OnceLock::new();

/// Writes to the daemon's log. Never pass anything an agent or a user wrote.
pub(crate) fn log(message: Arguments) {
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    match LOG.get() {
        Some(file) => drop(writeln!(lock(file), "{} {message}", time.as_secs())),
        None => eprintln!("{message}"),
    }
}

fn open_log(paths: &Paths) -> Result<()> {
    let path = paths.log();
    let keep = std::fs::metadata(&path).is_ok_and(|data| data.len() < MAX_LOG);
    let file = match keep {
        true => OpenOptions::new().append(true).open(&path)?,
        false => private_file(&path)?,
    };
    let _ = LOG.set(Mutex::new(file));
    Ok(())
}

/// A panic in one thread must not take every session down with it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

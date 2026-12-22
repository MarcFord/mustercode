//! Everything about programs that differs between operating systems.
//!
//! `unix.rs` and `windows.rs` provide the same functions. Files, and how the
//! daemon is started, are in the protocol crate because clients need them too.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

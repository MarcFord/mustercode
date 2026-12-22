//! The user's settings for the daemon, from `config.toml`.

use std::path::Path;

use serde::Deserialize;

/// The window keeps its settings in the same file, so unknown ones are fine.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Tell the user when an agent needs them or has finished.
    pub notifications: bool,
    /// Run this instead of the system's notifications. It gets a title and a
    /// text as two more arguments.
    pub notify_command: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { notifications: true, notify_command: vec![] }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else { return Self::default() };
        toml::from_str(&text).unwrap_or_else(|_| {
            // The error can quote the file.
            crate::log(format_args!("ignoring the settings, which are not valid"));
            Self::default()
        })
    }
}

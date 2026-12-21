//! Remembers sessions, so that they come back after a reboot.
//!
//! Only what is needed to start them again is written. What was on their
//! screens is not, because it can hold secrets.

use std::path::Path;

use anyhow::{Context as _, Result};
use mustercode_protocol::{SessionId, SessionSpec, TerminalSize};
use serde::{Deserialize, Serialize};

use crate::platform;

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// Ids are never used twice.
    pub last_id: SessionId,
    pub sessions: Vec<SavedSession>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedSession {
    pub id: SessionId,
    pub spec: SessionSpec,
    pub size: TerminalSize,
    pub conversation: Option<String>,
    /// The program ended by itself, so it must not start again by itself.
    pub ended: bool,
}

pub fn load(path: &Path) -> Result<Saved> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("the saved sessions are damaged"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(error) => Err(error.into()),
    }
}

pub fn save(path: &Path, saved: &Saved) -> Result<()> {
    Ok(platform::write_private(
        path,
        &serde_json::to_vec_pretty(saved)?,
    )?)
}

#[cfg(test)]
mod tests {
    use mustercode_protocol::Kind;

    use super::*;

    #[test]
    fn saves_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        assert_eq!(load(&path).unwrap(), Saved::default());
        let spec = SessionSpec {
            kind: Kind::Terminal,
            command: vec!["claude".into()],
            cwd: "/tmp".into(),
            name: Some("api".into()),
        };
        let session = SavedSession {
            id: 3,
            spec,
            size: TerminalSize::default(),
            conversation: Some("abc".into()),
            ended: false,
        };
        let saved = Saved {
            last_id: 3,
            sessions: vec![session],
        };
        save(&path, &saved).unwrap();
        save(&path, &saved).unwrap();
        assert_eq!(load(&path).unwrap(), saved);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::write(&path, "{").unwrap();
        assert!(load(&path).is_err());
    }
}

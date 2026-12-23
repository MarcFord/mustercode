//! The user's settings for the daemon, from `config.toml`.

use std::{collections::BTreeMap, path::Path};

use mustercode_protocol::ForgeKind;
use serde::Deserialize;

use crate::language::Chosen;

/// The window keeps its settings in the same file, so unknown ones are fine.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Tell the user when an agent needs them or has finished.
    pub notifications: bool,
    /// Run this instead of the system's notifications. It gets a title and a
    /// text as two more arguments.
    pub notify_command: Vec<String>,
    /// Which servers with a name of their own are GitHub or GitLab.
    #[serde(deserialize_with = "forges")]
    pub forges: BTreeMap<String, ForgeKind>,
    /// Which language server to run, by the ending of the file.
    pub languages: Chosen,
    /// The same for debuggers.
    pub debuggers: Chosen,
    /// Seconds between two looks at a pipeline that is running.
    pub pipeline_interval: u64,
}

fn forges<'de, D: serde::Deserializer<'de>>(
    from: D,
) -> Result<BTreeMap<String, ForgeKind>, D::Error> {
    let written = BTreeMap::<String, String>::deserialize(from)?;
    let kind = |name: &str| match name.to_lowercase().as_str() {
        "github" => Some(ForgeKind::GitHub),
        "gitlab" => Some(ForgeKind::GitLab),
        _ => None,
    };
    Ok(written.iter().filter_map(|(host, name)| Some((host.to_lowercase(), kind(name)?))).collect())
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            notifications: true,
            notify_command: vec![],
            forges: BTreeMap::new(),
            languages: Chosen::new(),
            debuggers: Chosen::new(),
            pipeline_interval: 30,
        }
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

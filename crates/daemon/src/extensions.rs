//! Adds extensions from a folder or a git repository.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use mustercode_protocol::{Extension, private_dir};

use crate::{core::Daemon, git::Git, language::Chosen, lock};

/// Goes away with what was in it.
struct Copy(PathBuf);

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Only ways that check who is at the other end. Git has others, and some of
/// those run a program.
fn is_address(source: &str) -> bool {
    let plain = !source.contains(|c: char| c.is_whitespace() || c.is_control());
    let known = ["https://", "ssh://", "git@"].iter().any(|start| source.starts_with(start));
    plain && known
}

impl Daemon {
    fn with_source<T>(&self, source: &str, then: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        let folder = Path::new(source);
        if folder.is_absolute() && folder.is_dir() {
            return then(folder);
        }
        if !is_address(source) {
            bail!("give a folder, or the https or ssh address of a git repository");
        }
        // One at a time, so that they do not use the same folder.
        let _one = lock(&self.adding);
        let copy = Copy(self.paths.state.join("extension"));
        let _ = std::fs::remove_dir_all(&copy.0);
        private_dir(&copy.0)?;
        let git = Git { dir: &copy.0, environment: self.environment() };
        git.copy_newest(source)?;
        then(&copy.0)
    }

    pub fn inspect_extension(&self, source: &str) -> Result<Extension> {
        self.with_source(source, Extension::read)
    }

    pub fn add_extension(&self, source: &str, agreed: &Extension) -> Result<()> {
        self.with_source(source, |folder| {
            if Extension::read(folder)? != *agreed {
                bail!("the extension has just changed; look at it again");
            }
            self.paths.add_extension(folder)
        })
    }

    /// The language servers to use before those that we know. The user's own
    /// choice counts more than an extension's.
    pub fn chosen_servers(&self) -> Chosen {
        let mut chosen = Chosen::new();
        for language in self.paths.extensions().into_iter().flat_map(|found| found.languages) {
            if !language.server.is_empty() {
                let each = language.endings.into_iter().map(|end| (end, language.server.clone()));
                chosen.extend(each);
            }
        }
        chosen.extend(self.settings.languages.clone());
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_addresses_that_run_nothing() {
        for good in ["https://example.com/a.git", "git@example.com:a/b", "ssh://git@example.com/a"]
        {
            assert!(is_address(good), "{good}");
        }
        for bad in ["ext::sh -c x", "--upload-pack=x", "http://example.com/a", "a", "https://a b"] {
            assert!(!is_address(bad), "{bad}");
        }
    }
}

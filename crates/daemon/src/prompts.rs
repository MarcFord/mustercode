//! Earlier prompts, so that they can be used again.
//!
//! They stay on disk and are read only when asked for. Anything that looks
//! like a secret is removed before a prompt is written.

use std::{
    collections::HashSet,
    io::Write as _,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::SystemTime,
};

use anyhow::Result;
use mustercode_protocol::{PastPrompt, private_append, write_private};
use regex_lite::Regex;
use serde::Serialize;

use crate::environment::Environment;

/// Beyond this, the older half is dropped.
const MAX_SIZE: u64 = 4 * 1024 * 1024;
const REMOVED: &str = "[removed]";

pub fn add(file: &Path, project: PathBuf, text: &str, environment: &Environment) -> Result<()> {
    let time = seconds();
    append(file, &PastPrompt { time, project, text: without_secrets(text, environment) })
}

/// Adds a line to a file that is not allowed to grow for ever.
pub fn append(file: &Path, entry: &impl Serialize) -> Result<()> {
    if std::fs::metadata(file).is_ok_and(|data| data.len() > MAX_SIZE) {
        let old = std::fs::read_to_string(file)?;
        let middle = old.len() - old.len() / 2;
        let start = old.as_bytes()[middle..].iter().position(|byte| *byte == b'\n');
        let start = start.map_or(old.len(), |line| middle + line + 1);
        write_private(file, &old.as_bytes()[start..])?;
    }
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    private_append(file)?.write_all(&line)?;
    Ok(())
}

/// Newest first and without repeats.
pub fn find(file: &Path, project: Option<&Path>, contains: &str, limit: usize) -> Vec<PastPrompt> {
    let Ok(all) = std::fs::read_to_string(file) else { return vec![] };
    let contains = contains.to_lowercase();
    let mut seen = HashSet::new();
    all.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<PastPrompt>(line).ok())
        .filter(|prompt| project.is_none_or(|project| prompt.project == project))
        .filter(|prompt| prompt.text.to_lowercase().contains(&contains))
        .filter(|prompt| seen.insert(prompt.text.clone()))
        .take(limit)
        .collect()
}

pub fn seconds() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.map_or(0, |time| time.as_secs())
}

/// Removes the values of variables that hold secrets, and what looks like a
/// key. This cannot know every secret.
pub fn without_secrets(text: &str, environment: &Environment) -> String {
    static KEYS: OnceLock<Regex> = OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        let keys = [
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)",
            r"\b(?:sk|pk|rk)[-_][A-Za-z0-9_-]{16,}",
            r"\b(?:ghp|gho|ghs|ghu|ghr|github_pat)_[A-Za-z0-9_]{16,}",
            r"\bglpat-[A-Za-z0-9_-]{16,}",
            r"\bxox[a-z]-[A-Za-z0-9-]{10,}",
            r"\bxai-[A-Za-z0-9]{16,}",
            r"\bAKIA[A-Z0-9]{16}\b",
            r"\bAIza[A-Za-z0-9_-]{30,}",
            r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]+",
        ];
        Regex::new(&keys.join("|")).expect("the patterns are valid")
    });
    let mut text = keys.replace_all(text, REMOVED).into_owned();
    const NAMES: [&str; 6] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"];
    let mut values: Vec<&String> = environment
        .iter()
        .filter(|(name, value)| {
            let name = name.to_ascii_uppercase();
            value.len() >= 8 && NAMES.iter().any(|part| name.contains(part))
        })
        .map(|(_, value)| value)
        .collect();
    // One secret can be part of another.
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    for value in values {
        text = text.replace(value, REMOVED);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_earlier_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prompts");
        let none = Environment::new();
        for (project, text) in
            [("/a", "Fix it"), ("/b", "other"), ("/a", "test\nit"), ("/a", "Fix it")]
        {
            add(&file, project.into(), text, &none).unwrap();
        }
        let texts = |project: Option<&str>, contains: &str, limit| {
            let found = find(&file, project.map(Path::new), contains, limit);
            found.into_iter().map(|prompt| prompt.text).collect::<Vec<_>>()
        };
        assert_eq!(texts(Some("/a"), "", 9), ["Fix it", "test\nit"]);
        assert_eq!(texts(None, "fix", 9), ["Fix it"]);
        assert_eq!(texts(None, "", 1), ["Fix it"]);
    }

    #[test]
    fn an_old_history_is_shortened() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prompts");
        let none = Environment::new();
        for number in 0..6 {
            add(&file, "/a".into(), &format!("{number} {}", "x".repeat(1024 * 1024)), &none)
                .unwrap();
        }
        let found = find(&file, None, "", 9);
        assert!(found.len() < 5 && found[0].text.starts_with("5 "));
    }

    #[test]
    fn secrets_are_not_kept() {
        // Put together here, so that no scanner takes them for real ones.
        let key = format!("sk-{}", "a1B2".repeat(6));
        let environment = Environment::from([
            ("DB_PASSWORD".into(), "hunter2hunter2".into()),
            ("HOME".into(), "/home/me".into()),
        ]);
        let text = format!("use {key} and hunter2hunter2 in /home/me");
        assert_eq!(without_secrets(&text, &environment), "use [removed] and [removed] in /home/me");
        assert_eq!(without_secrets("a sk-short task-list", &environment), "a sk-short task-list");
    }
}

//! GitHub and GitLab, through the user's own `gh` and `glab`.
//!
//! Those know the servers and hold the tokens, so we never see one. What they
//! return was written by anyone on the internet: it is only ever shown, or put
//! into a prompt that the user sends.

mod github;
mod gitlab;
mod text;

use std::{collections::BTreeMap, process::Command, time::Duration};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{
    CheckState, Checks, Discussion, ForgeKind, Proposal, Search, Standing, Topic, TopicChange,
    TopicId, TopicKind,
};
use serde_json::Value;
pub use text::clean_log;

use crate::{
    environment::Environment,
    tool::{self, Keep},
};

const LIMIT: Duration = Duration::from_secs(60);
/// For what a page can do without. The programs repeat a request that failed,
/// which can take a quarter of a minute.
const EXTRA_LIMIT: Duration = Duration::from_secs(6);
const MAX_ANSWER: usize = 16 * 1024 * 1024;
/// More of a log than anyone reads here, or an agent needs.
const MAX_LOG: usize = 64 * 1024;
/// How many topics a list has.
const LISTED: usize = 100;

/// They would send a request elsewhere, or print more than the answer.
const REMOVED: &[&str] = &[
    "CLICOLOR_FORCE",
    "DEBUG",
    "GH_DEBUG",
    "GH_FORCE_TTY",
    "GH_HOST",
    "GH_REPO",
    "GITLAB_HOST",
    "GITLAB_REPO",
    "GITLAB_URI",
    "GL_HOST",
    "GLAB_DEBUG_HTTP",
];
/// Nobody can answer a question here, and we collect no telemetry for anyone.
const ADDED: &[(&str, &str)] = &[
    ("DO_NOT_TRACK", "1"),
    ("GH_NO_UPDATE_NOTIFIER", "1"),
    ("GH_PROMPT_DISABLED", "1"),
    ("GH_TELEMETRY", "false"),
    ("GLAB_CHECK_UPDATE", "false"),
    ("GLAB_NO_PROMPT", "1"),
    ("GLAB_SEND_TELEMETRY", "false"),
    ("NO_COLOR", "1"),
];

/// Where a project is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forge {
    pub kind: ForgeKind,
    pub host: String,
    /// Such as "owner/name". GitLab can have more parts.
    pub path: String,
}

/// How a merge request is doing, for whoever waits for that.
#[derive(Debug, PartialEq, Eq)]
pub struct Progress {
    pub standing: Standing,
    /// The commit that the checks are for.
    pub commit: String,
    pub checks: Option<CheckState>,
}

/// A comment of a review, where the forges want it.
#[derive(Debug, PartialEq, Eq)]
pub struct LineComment {
    pub old_path: String,
    pub path: String,
    /// Its line before and after the change. A line that was added has no old
    /// one, and one that was removed no new one.
    pub old_line: Option<u32>,
    pub line: Option<u32>,
    pub text: String,
}

/// Sends one request. The tests take its place.
trait Ask: Sync {
    fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value>;
    /// Nothing when there is no good answer soon.
    fn extra(&self, path: &str) -> Option<Value>;
    fn log(&self, path: &str) -> Result<String>;
}

struct Program<'a> {
    kind: ForgeKind,
    host: &'a str,
    environment: &'a Environment,
}

impl Program<'_> {
    fn run(
        &self,
        arguments: &[&str],
        input: &str,
        keep: Keep,
        limit: Duration,
    ) -> Result<tool::Answer> {
        let (name, product) = match self.kind {
            ForgeKind::GitHub => ("gh", "GitHub"),
            ForgeKind::GitLab => ("glab", "GitLab"),
        };
        // Not in the project, whose files must not change where this goes.
        let home = std::env::home_dir().unwrap_or_else(std::env::temp_dir);
        let program =
            crate::core::find_program(name, self.environment, &home).ok().with_context(|| {
                format!("{product} needs the program {name}, which is not installed")
            })?;
        let mut command = Command::new(program);
        command.envs(self.environment).envs(ADDED.iter().copied()).current_dir(home);
        for name in REMOVED {
            command.env_remove(name);
        }
        command.args(["api", "--hostname", self.host]).args(arguments);
        tool::run(command, input, keep, Some(limit))
    }

    fn problem(&self, answer: &tool::Answer) -> anyhow::Error {
        let program = if self.kind == ForgeKind::GitHub { "gh" } else { "glab" };
        let error = &answer.error;
        let signed_out = ["HTTP 401", "auth login", "not been authenticated", "no token"];
        if signed_out.iter().any(|sign| error.contains(sign)) {
            let host = self.host;
            return anyhow::anyhow!("sign in first: run `{program} auth login --hostname {host}`");
        }
        // The error itself has at most the name of the problem.
        let answer: Value = serde_json::from_slice(&answer.output).unwrap_or_default();
        let reason = reason(&answer);
        let lines = error
            .lines()
            .map(|line| line.trim_start_matches("gh: ").trim_start_matches("glab: ").to_owned());
        let reason = reason.or(lines.into_iter().find(|line| !line.trim().is_empty()));
        anyhow::anyhow!("{}", reason.unwrap_or_else(|| format!("{program} failed")))
    }
}

/// Why a server refused something, from its answer. GitHub has the reasons next
/// to the message, and GitLab in it.
fn reason(answer: &Value) -> Option<String> {
    fn words(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            Value::Array(all) => all.iter().map(words).collect::<Vec<_>>().join(", "),
            Value::Object(all) => {
                let field = |name| all.get(name).and_then(Value::as_str);
                match (field("message"), field("field"), field("code")) {
                    (Some(message), ..) => message.to_owned(),
                    (None, Some(field), Some(code)) => format!("{field}: {code}"),
                    _ => {
                        let pair = |(name, value): (&String, &Value)| match name.as_str() {
                            "base" => words(value),
                            _ => format!("{name}: {}", words(value)),
                        };
                        all.iter().map(pair).collect::<Vec<_>>().join(", ")
                    }
                }
            }
            other => other.to_string(),
        }
    }
    let message = words(answer.get("message").or(answer.get("error"))?);
    let more = answer.get("errors").map(words).filter(|more| !more.is_empty());
    Some(match more {
        Some(more) => format!("{message}: {more}"),
        None => message,
    })
}

impl Ask for Program<'_> {
    fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut arguments = vec!["--method", method, path];
        let input = body.map(Value::to_string).unwrap_or_default();
        if body.is_some() {
            arguments.extend(["--header", "Content-Type: application/json", "--input", "-"]);
        }
        let answer = self.run(&arguments, &input, Keep::Start(MAX_ANSWER), LIMIT)?;
        if !answer.ok {
            return Err(self.problem(&answer));
        }
        if answer.cut {
            bail!("the answer is too long");
        }
        if answer.output.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&answer.output).context("the answer is not valid")
    }

    fn extra(&self, path: &str) -> Option<Value> {
        let answer =
            self.run(&["--method", "GET", path], "", Keep::Start(MAX_ANSWER), EXTRA_LIMIT).ok()?;
        serde_json::from_slice(&answer.output).ok().filter(|_| answer.ok && !answer.cut)
    }

    fn log(&self, path: &str) -> Result<String> {
        let mut answer = None;
        if self.kind == ForgeKind::GitHub {
            // We remove those ourselves. An older version does not know this.
            let raw =
                self.run(&["--allow-escape-sequences", path], "", Keep::End(MAX_LOG), LIMIT)?;
            answer = Some(raw).filter(|answer| !answer.error.contains("unknown flag"));
        }
        let answer = match answer {
            Some(answer) => answer,
            None => self.run(&[path], "", Keep::End(MAX_LOG), LIMIT)?,
        };
        if !answer.ok {
            return Err(self.problem(&answer));
        }
        Ok(clean_log(&String::from_utf8_lossy(&answer.output), answer.cut))
    }
}

impl Forge {
    /// Reads where a project is from the address of its server. `known` has
    /// what the user says about servers with other names.
    pub fn find(addresses: &[String], known: &BTreeMap<String, ForgeKind>) -> Result<Self> {
        let place = addresses.iter().find_map(|address| split_address(address));
        let (host, path) = place.context("this project's server is not GitHub or GitLab")?;
        let kind = known.get(&host).copied().or(match () {
            () if host == "github.com" || host.ends_with(".ghe.com") => Some(ForgeKind::GitHub),
            () if host.contains("gitlab") => Some(ForgeKind::GitLab),
            () if host.contains("github") => Some(ForgeKind::GitHub),
            () => None,
        });
        let Some(kind) = kind else {
            bail!(
                "is {host} GitHub or GitLab? Say so in config.toml: \
                 [forges] and then \"{host}\" = \"gitlab\""
            );
        };
        Ok(Self { kind, host, path })
    }

    pub fn on<'a>(&'a self, environment: &'a Environment) -> Api<'a> {
        let program = Program { kind: self.kind, host: &self.host, environment };
        Api { forge: self, ask: Box::new(program) }
    }

    /// Where the server keeps the commits of a merge request.
    pub fn merge_reference(&self, number: u64) -> String {
        match self.kind {
            ForgeKind::GitHub => format!("refs/pull/{number}/head"),
            ForgeKind::GitLab => format!("refs/merge-requests/{number}/head"),
        }
    }

    /// What people call it there.
    pub fn name(&self, topic: TopicId) -> String {
        let TopicId { kind, number } = topic;
        match (kind, self.kind) {
            (TopicKind::Issue, _) => format!("issue #{number}"),
            (TopicKind::Merge, ForgeKind::GitHub) => format!("pull request #{number}"),
            (TopicKind::Merge, ForgeKind::GitLab) => format!("merge request !{number}"),
        }
    }
}

/// The server and the path in "https://host/path.git" and "user@host:path".
fn split_address(address: &str) -> Option<(String, String)> {
    let (place, path) = match address.split_once("://") {
        Some(("https" | "http" | "ssh" | "git", rest)) => rest.split_once('/')?,
        Some(_) => return None,
        // A letter and a colon begin a path on Windows.
        None => address.split_once(':').filter(|(place, _)| place.len() > 1)?,
    };
    let host = place.rsplit('@').next()?;
    let host = host.split(':').next()?.to_lowercase();
    // Both offer SSH on the port for HTTPS under another name.
    let host = match host.as_str() {
        "ssh.github.com" => "github.com".into(),
        "altssh.gitlab.com" => "gitlab.com".into(),
        _ => host,
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let usual = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
    let fine = !host.is_empty()
        && !host.starts_with('-')
        && host.chars().all(|c| usual(c) && c != '/')
        && path.contains('/')
        && path.chars().all(usual)
        && path.split('/').all(|part| !part.is_empty() && !part.starts_with('.'));
    fine.then(|| (host, path.to_owned()))
}

/// What can be asked of a forge.
pub struct Api<'a> {
    pub forge: &'a Forge,
    ask: Box<dyn Ask + 'a>,
}

/// A merge request that is not made yet.
pub struct NewMerge<'a> {
    pub from: &'a str,
    pub into: &'a str,
    pub proposal: &'a Proposal,
    pub draft: bool,
}

macro_rules! either {
    ($self:ident.$name:ident($($argument:expr),*)) => {
        match $self.forge.kind {
            ForgeKind::GitHub => github::$name($self $(, $argument)*),
            ForgeKind::GitLab => gitlab::$name($self $(, $argument)*),
        }
    };
}

impl Api<'_> {
    pub fn topics(&self, kind: TopicKind, search: &Search) -> Result<Vec<Topic>> {
        either!(self.topics(kind, search))
    }

    pub fn topic(&self, id: TopicId) -> Result<Discussion> {
        match id.kind {
            TopicKind::Issue => either!(self.issue(id.number)),
            TopicKind::Merge => either!(self.merge(id.number)),
        }
    }

    pub fn new_issue(&self, title: &str, text: &str) -> Result<TopicId> {
        either!(self.new_issue(title, text))
    }

    pub fn new_merge(&self, new: &NewMerge) -> Result<TopicId> {
        either!(self.new_merge(new))
    }

    /// The open merge request of a branch.
    pub fn merge_of(&self, branch: &str) -> Result<Option<TopicId>> {
        either!(self.merge_of(branch))
    }

    pub fn change(&self, id: TopicId, change: &TopicChange) -> Result<()> {
        either!(self.change(id, change))
    }

    pub fn progress(&self, number: u64) -> Result<Progress> {
        either!(self.progress(number))
    }

    /// Returns how many of the comments were sent, and why not more.
    pub fn send_review(&self, number: u64, comments: &[LineComment]) -> (usize, Result<()>) {
        either!(self.send_review(number, comments))
    }

    pub fn default_branch(&self) -> Result<String> {
        either!(self.default_branch())
    }

    pub fn checks(&self, branch: Option<&str>) -> Result<Checks> {
        either!(self.checks(branch))
    }

    pub fn check_log(&self, check: &str) -> Result<String> {
        either!(self.check_log(check))
    }

    pub fn run_check(&self, check: &str) -> Result<()> {
        either!(self.run_check(check))
    }

    fn get(&self, path: &str) -> Result<Value> {
        self.ask.ask("GET", path, None)
    }

    fn send(&self, method: &str, path: &str, body: &Value) -> Result<Value> {
        self.ask.ask(method, path, Some(body))
    }
}

/// Text at a place in an answer, or nothing.
fn text(value: &Value, place: &str) -> String {
    value.pointer(place).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn some_text(value: &Value, place: &str) -> Option<String> {
    Some(text(value, place)).filter(|text| !text.is_empty())
}

fn number(value: &Value, place: &str) -> Option<u64> {
    value.pointer(place).and_then(Value::as_u64)
}

fn is(value: &Value, place: &str) -> bool {
    value.pointer(place).and_then(Value::as_bool).unwrap_or_default()
}

fn list<'a>(value: &'a Value, place: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    value.pointer(place).and_then(Value::as_array).into_iter().flatten()
}

/// The state of all from the state of each, for a forge that does not say.
fn all_together(checks: &[mustercode_protocol::Check]) -> Option<CheckState> {
    let has = |state| checks.iter().any(|check| check.state == state && !check.optional);
    let order = [CheckState::Failed, CheckState::Running, CheckState::Stopped, CheckState::Manual];
    let found = order.into_iter().find(|state| has(*state));
    found.or((!checks.is_empty()).then_some(CheckState::Passed))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Answers with what a test has written down, and keeps what was sent.
    #[derive(Default)]
    pub struct Canned {
        pub answers: Vec<(&'static str, Value)>,
        pub sent: Mutex<Vec<(String, Value)>>,
    }

    impl Ask for &Canned {
        fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
            let call = format!("{method} {path}");
            if method != "GET" {
                self.sent.lock().unwrap().push((call.clone(), body.cloned().unwrap_or_default()));
            }
            let answer = self.answers.iter().find(|(start, _)| call.starts_with(start));
            answer.map(|(_, answer)| answer.clone()).with_context(|| format!("no answer: {call}"))
        }

        fn extra(&self, path: &str) -> Option<Value> {
            self.ask("GET", path, None).ok()
        }

        fn log(&self, _: &str) -> Result<String> {
            bail!("no log")
        }
    }

    pub fn api<'a>(forge: &'a Forge, canned: &'a Canned) -> Api<'a> {
        Api { forge, ask: Box::new(canned) }
    }

    pub fn forge(kind: ForgeKind) -> Forge {
        Forge { kind, host: "h".into(), path: "a/b".into() }
    }

    #[test]
    fn a_refusal_has_its_reason() {
        let says = |answer: &str| reason(&serde_json::from_str(answer).unwrap());
        let own = r#"{"message":"Unprocessable Entity","errors":["Not your own"],"status":"422"}"#;
        assert_eq!(says(own).unwrap(), "Unprocessable Entity: Not your own");
        let fields = r#"{"message":"Validation Failed","errors":[
            {"resource":"Issue","code":"missing_field","field":"title"},
            {"code":"custom","message":"No commits between a and b"}]}"#;
        let reasons = "Validation Failed: title: missing_field, No commits between a and b";
        assert_eq!(says(fields).unwrap(), reasons);
        assert_eq!(says(r#"{"message":{"base":["It is closed"]}}"#).unwrap(), "It is closed");
        assert_eq!(says(r#"{"message":["One","Two"]}"#).unwrap(), "One, Two");
        assert_eq!(says(r#"{"error":"title is missing"}"#).unwrap(), "title is missing");
        assert_eq!(says("[]"), None);
    }

    #[test]
    fn finds_the_forge_in_an_address() {
        let find = |address: &str| Forge::find(&[address.to_owned()], &BTreeMap::new());
        let is = |address: &str, kind, host: &str, path: &str| {
            let expected = Forge { kind, host: host.into(), path: path.into() };
            assert_eq!(find(address).unwrap(), expected);
        };
        is("git@github.com:a/b.git", ForgeKind::GitHub, "github.com", "a/b");
        is("ssh://git@ssh.github.com:443/a/b.git", ForgeKind::GitHub, "github.com", "a/b");
        is("https://user:pw@gitlab.com/a/b/c.git/", ForgeKind::GitLab, "gitlab.com", "a/b/c");
        is("https://GitLab.example.com/a/b", ForgeKind::GitLab, "gitlab.example.com", "a/b");
        assert!(find("git@git.example.com:a/b.git").unwrap_err().to_string().contains("[forges]"));
        for bad in ["/srv/a/b.git", "C:/a/b", "file:///a/b", "x@-h:a/b", "h.x:a/../b", "h.x:a/b?c"]
        {
            assert!(find(bad).is_err(), "{bad}");
        }
        let known = [("git.example.com".to_owned(), ForgeKind::GitLab)].into();
        let found = Forge::find(&["/x".into(), "git@git.example.com:a/b.git".into()], &known);
        assert_eq!(found.unwrap().kind, ForgeKind::GitLab);
    }

    #[test]
    fn optional_checks_do_not_fail_the_whole() {
        let check = |state, optional| mustercode_protocol::Check {
            id: None,
            name: String::new(),
            group: None,
            state,
            optional,
            url: None,
        };
        use CheckState::{Failed, Passed, Running};
        assert_eq!(all_together(&[]), None);
        assert_eq!(all_together(&[check(Passed, false), check(Failed, true)]), Some(Passed));
        assert_eq!(all_together(&[check(Running, false), check(Failed, false)]), Some(Failed));
    }
}

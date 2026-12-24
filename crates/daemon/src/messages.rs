//! What agents tell each other.
//!
//! A message is written down before it is sent, and one that cannot be written
//! down is not sent. The daemon counts how many agents prompted each other
//! since the user's last prompt. At the limit, the user decides. So it is with
//! each message to an agent that acts without asking: a more careful one could
//! have it do what it may not do itself.

use std::{collections::HashSet, path::Path};

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{CHAIN_LIMIT, Fate, Kind, Message, SessionId, State};

use crate::{
    core::{Daemon, Session, project_of, real},
    lock,
    notify::{self, Notification},
    prompts,
};

/// In bytes. A longer text belongs in a file.
const MAX_TEXT: usize = 32 * 1024;

fn is_agent(session: &Session) -> bool {
    session.spec.kind == Kind::Acp || session.agent.is_some()
}

/// Not the title: the program chooses that, and it could read like an order.
fn name(id: SessionId, session: &Session) -> String {
    let agent = session.agent.unwrap_or("agent");
    match &session.spec.name {
        Some(name) => format!("{agent} {id} ({name})"),
        None => format!("{agent} {id}"),
    }
}

/// Tells the agent who is speaking, so that it does not take it for the user.
fn introduced(message: &Message, text: &str) -> String {
    let Message { from, sender, .. } = message;
    let space = if text.trim().contains('\n') { "\n\n" } else { " " };
    format!(
        "[From {sender}, another agent in this project, not from the user. To reply, run: \
         mustercode prompt {from} \"...\"]{space}{}",
        text.trim()
    )
}

/// How deep the receiver is once it has the message. What it is doing already
/// can be deeper in another chain.
fn depth_with(session: &Session, depth: u32) -> u32 {
    match session.tracker.state {
        State::Idle | State::Done => depth,
        _ => depth.max(session.depth),
    }
}

impl Daemon {
    /// Gives an agent a prompt from another one.
    pub fn message(&self, from: SessionId, to: SessionId, text: &str) -> Result<()> {
        if text.trim().is_empty() {
            bail!("the message is empty");
        }
        if text.len() > MAX_TEXT {
            bail!("the message is too long; write it to a file and send the file's path");
        }
        if from == to {
            bail!("an agent cannot prompt itself");
        }
        let kept = prompts::without_secrets(text.trim(), self.environment());
        // Before the lock, because this looks at the terminal.
        let unattended = self.is_unattended(to);
        let (mut message, limit) = {
            let mut sessions = lock(&self.sessions);
            let find = |id| sessions.all.get(&id).with_context(|| format!("no session {id}"));
            let project = |session: &Session| {
                sessions.tasks.get(&session.task).map(|task| task.project.clone())
            };
            let (sender, receiver) = (find(from)?, find(to)?);
            let own = project(sender).context("this session has no project")?;
            if project(receiver).as_ref() != Some(&own) {
                bail!("session {to} is in another project; only the user can prompt it");
            }
            if !is_agent(receiver) {
                bail!("session {to} is not an agent");
            }
            let unattended = unattended?;
            let known = sessions.projects.iter().find(|project| project.path == own);
            let limit = known.and_then(|project| project.chain_limit).unwrap_or(CHAIN_LIMIT);
            let depth = sender.depth + 1;
            let fate = if depth > limit || unattended { Fate::Held } else { Fate::Sending };
            let waits = |held: &Message| (held.from, held.to) == (from, to);
            if limit > 0 && fate == Fate::Held && sessions.held.iter().any(waits) {
                bail!("an earlier message to session {to} still waits for the user; stop here");
            }
            let message = Message {
                id: sessions.last_message + 1,
                time: prompts::seconds(),
                project: own,
                from,
                to,
                sender: name(from, sender),
                receiver: name(to, receiver),
                depth,
                unattended,
                text: kept,
                fate,
            };
            sessions.last_message += 1;
            (message, limit)
        };
        if limit == 0 {
            message.fate = Fate::Refused;
            self.note(&message)?;
            bail!("the user does not let the agents of this project prompt each other");
        }
        self.note(&message)?;
        if message.fate == Fate::Held {
            let unattended = message.unattended;
            self.hold(message);
            if unattended {
                bail!(
                    "session {to} acts without asking, so the user decides about each message to \
                     it; the user was asked whether to send this, so stop here"
                );
            }
            bail!(
                "agents reached the limit of prompts to each other after one of the user, here \
                 {limit}; the user was asked whether to send this, so stop here"
            );
        }
        self.pass_on(&mut message, text)
    }

    /// Sends a message that is written down already.
    fn pass_on(&self, message: &mut Message, text: &str) -> Result<()> {
        // Before it is sent, because the receiver can be quick.
        let (before, during) = self.with(message.to, |session| {
            let before = session.depth;
            session.depth = depth_with(session, message.depth);
            (before, session.depth)
        })?;
        let sent = self.deliver(message.to, introduced(message, text), true);
        if sent.is_err() {
            self.with(message.to, |session| {
                if session.depth == during {
                    session.depth = before;
                }
            })?;
        }
        message.fate = if sent.is_ok() { Fate::Sent } else { Fate::Refused };
        if self.note(message).is_err() {
            crate::log(format_args!("could not note what became of a message"));
        }
        self.save();
        sent
    }

    fn note(&self, message: &Message) -> Result<()> {
        let _one_at_a_time = lock(&self.prompts);
        prompts::append(&self.paths.messages(), message)
            .context("the message could not be written down, so it was not sent")
    }

    fn hold(&self, message: Message) {
        let title = match message.unattended {
            true => "A message waits for you",
            false => "Agents reached their limit",
        };
        let notification = Notification {
            title: title.into(),
            text: format!("{} wants to prompt {}", message.sender, message.receiver),
        };
        lock(&self.sessions).held.push(message);
        self.save();
        self.publish();
        notify::show(&notification, &self.settings, self.environment());
    }

    /// The user's decision about a message that was held back.
    pub fn release(&self, id: u64, send: bool) -> Result<()> {
        let mut message = {
            let held = &mut lock(&self.sessions).held;
            let at = held.iter().position(|message| message.id == id);
            held.remove(at.with_context(|| format!("no message {id} is waiting"))?)
        };
        let done = if send {
            // The user has seen it, so the chain starts anew from here.
            let mut sent = Message { depth: 1, ..message.clone() };
            let text = message.text.clone();
            self.pass_on(&mut sent, &text)
        } else {
            message.fate = Fate::Dropped;
            self.note(&message)
        };
        if done.is_err() {
            message.fate = Fate::Held;
            let _ = self.note(&message);
            let held = &mut lock(&self.sessions).held;
            held.push(message);
            held.sort_by_key(|message| message.id);
        }
        self.save();
        self.publish();
        done
    }

    /// Newest first, each with what became of it.
    pub fn messages(&self, project: &Path, limit: usize) -> Vec<Message> {
        let project = project_of(&real(project));
        find(&self.paths.messages(), &project, limit)
    }

    pub fn set_chain_limit(&self, project: &Path, limit: Option<u32>) -> Result<()> {
        let path = project_of(&real(project));
        self.open_project(&path)?;
        {
            let known = &mut lock(&self.sessions).projects;
            if let Some(project) = known.iter_mut().find(|project| project.path == path) {
                project.chain_limit = limit;
            }
        }
        self.save();
        self.publish();
        Ok(())
    }
}

fn find(file: &Path, project: &Path, limit: usize) -> Vec<Message> {
    let Ok(all) = std::fs::read_to_string(file) else { return vec![] };
    let mut seen = HashSet::new();
    all.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Message>(line).ok())
        .filter(|message| message.project == project && seen.insert(message.id))
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_listed_once_with_its_fate() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("messages");
        let message = |id, project: &str, fate| Message {
            id,
            time: 1,
            project: project.into(),
            from: 1,
            to: 2,
            sender: "a".into(),
            receiver: "b".into(),
            depth: 1,
            unattended: false,
            text: "hi".into(),
            fate,
        };
        for entry in [
            message(1, "/a", Fate::Sending),
            message(1, "/a", Fate::Sent),
            message(2, "/b", Fate::Held),
            message(3, "/a", Fate::Held),
        ] {
            prompts::append(&file, &entry).unwrap();
        }
        let found = find(&file, Path::new("/a"), 9);
        let found: Vec<_> = found.iter().map(|message| (message.id, message.fate)).collect();
        assert_eq!(found, [(3, Fate::Held), (1, Fate::Sent)]);
    }
}

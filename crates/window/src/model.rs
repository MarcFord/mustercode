//! Questions about the daemon's overview that several parts of the window ask.

use std::path::Path;

use mustercode_protocol::{
    Kind, Overview, Project, SessionId, SessionInfo, State, TaskId, TaskInfo,
};

pub fn state_text(state: State) -> &'static str {
    match state {
        State::Working => "Working",
        State::NeedsYou => "Needs you",
        State::Done => "Done",
        State::Idle => "Idle",
        State::Unknown => "Unknown",
        State::Exited => "Ended",
    }
}

/// Titles come from programs, so they are shown on one line without controls.
pub fn clean(text: &str) -> String {
    // These change the direction of text, so it could read as something else.
    let turns = |c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars()
        .map(|c| if c.is_control() || turns(c) { ' ' } else { c })
        .collect::<String>()
        .trim()
        .into()
}

pub fn is_agent(session: &SessionInfo) -> bool {
    session.agent.is_some() || session.kind == Kind::Acp
}

pub fn session_title(session: &SessionInfo) -> String {
    let title = session.name.as_deref().or(session.title.as_deref()).map(clean);
    title.filter(|title| !title.is_empty()).unwrap_or_else(|| session_program(session))
}

pub fn session_program(session: &SessionInfo) -> String {
    let command = || {
        let program = session.command.first().map(Path::new).and_then(Path::file_stem);
        program.map_or("terminal".into(), |program| program.to_string_lossy().into_owned())
    };
    session.agent.clone().unwrap_or_else(command)
}

pub trait OverviewExt {
    fn session(&self, id: SessionId) -> Option<&SessionInfo>;
    fn task(&self, id: TaskId) -> Option<&TaskInfo>;
    fn sessions_of(&self, task: TaskId) -> impl Iterator<Item = &SessionInfo>;
    fn tasks_of(&self, project: &Path) -> impl Iterator<Item = &TaskInfo>;
    /// In the order that the sidebar shows them.
    fn ordered_tasks(&self) -> Vec<&TaskInfo>;
    fn task_title(&self, task: &TaskInfo) -> String;
    fn task_state(&self, task: TaskId) -> State;
    /// Needs the user, longest first, then finished ones, newest first.
    fn inbox(&self) -> Vec<&SessionInfo>;
    fn needing_you(&self) -> usize;
}

impl OverviewExt for Overview {
    fn session(&self, id: SessionId) -> Option<&SessionInfo> {
        self.sessions.iter().find(|session| session.id == id)
    }

    fn task(&self, id: TaskId) -> Option<&TaskInfo> {
        self.tasks.iter().find(|task| task.id == id)
    }

    fn sessions_of(&self, task: TaskId) -> impl Iterator<Item = &SessionInfo> {
        self.sessions.iter().filter(move |session| session.task == task)
    }

    fn tasks_of(&self, project: &Path) -> impl Iterator<Item = &TaskInfo> {
        self.tasks.iter().filter(move |task| task.project == project)
    }

    fn ordered_tasks(&self) -> Vec<&TaskInfo> {
        self.projects.iter().flat_map(|Project { path, .. }| self.tasks_of(path)).collect()
    }

    fn task_title(&self, task: &TaskInfo) -> String {
        let first = || {
            let agent = self.sessions_of(task.id).find(|session| is_agent(session));
            agent.or_else(|| self.sessions_of(task.id).next()).map(session_title)
        };
        let branch = || task.worktree.as_ref().map(|tree| clean(&tree.branch));
        task.name.as_deref().map(clean).or_else(first).or_else(branch).unwrap_or_default()
    }

    fn task_state(&self, task: TaskId) -> State {
        const ORDER: [State; 6] = [
            State::NeedsYou,
            State::Working,
            State::Done,
            State::Unknown,
            State::Idle,
            State::Exited,
        ];
        let has = |state: &State| {
            self.sessions_of(task).filter(|session| is_agent(session)).any(|s| s.state == *state)
        };
        // A task with only terminals has nothing to report.
        ORDER.into_iter().find(has).unwrap_or(State::Idle)
    }

    fn inbox(&self) -> Vec<&SessionInfo> {
        let all = |state| {
            let mut found: Vec<_> = self
                .sessions
                .iter()
                .filter(|session| session.state == state && is_agent(session))
                .collect();
            found.sort_by_key(|session| session.since);
            found
        };
        let mut inbox = all(State::NeedsYou);
        inbox.extend(all(State::Done).into_iter().rev());
        inbox
    }

    fn needing_you(&self) -> usize {
        let waiting = self.sessions.iter().filter(|session| session.state == State::NeedsYou);
        waiting.count() + self.held.len()
    }
}

/// Splits what the user typed into a program and its arguments. Quotes keep
/// words together. Nothing else is special, because no shell is involved.
pub fn split_command(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn session(id: SessionId, task: TaskId, state: State) -> SessionInfo {
        SessionInfo {
            id,
            task,
            kind: Kind::Terminal,
            command: vec!["/usr/bin/claude".into()],
            cwd: "/p".into(),
            name: None,
            title: None,
            agent: Some("claude".into()),
            state,
            since: id,
            asks: vec![],
            turns: 0,
            unattended: None,
            pid: None,
            exit_code: None,
            note: None,
        }
    }

    pub fn overview(sessions: Vec<SessionInfo>) -> Overview {
        let mut tasks: Vec<TaskId> = sessions.iter().map(|session| session.task).collect();
        tasks.sort_unstable();
        tasks.dedup();
        let project = |id: TaskId| if id < 10 { "/a" } else { "/b" };
        let task = |id: TaskId| TaskInfo {
            id,
            project: project(id).into(),
            name: None,
            worktree: None,
            review: Default::default(),
            issue: None,
            merge: None,
            breakpoints: Default::default(),
        };
        Overview {
            debugging: vec![],
            held: vec![],
            projects: vec![Project::at("/b"), Project::at("/a")],
            tasks: tasks.into_iter().map(task).collect(),
            sessions,
        }
    }

    #[test]
    fn the_inbox_starts_with_what_waited_longest() {
        let overview = overview(vec![
            session(1, 1, State::Done),
            session(2, 1, State::Done),
            session(3, 2, State::NeedsYou),
            session(4, 11, State::NeedsYou),
            session(5, 11, State::Idle),
        ]);
        let ids: Vec<_> = overview.inbox().iter().map(|session| session.id).collect();
        assert_eq!(ids, [3, 4, 2, 1]);
        let tasks: Vec<_> = overview.ordered_tasks().iter().map(|task| task.id).collect();
        assert_eq!(tasks, [11, 1, 2]);
        assert_eq!(overview.task_state(11), State::NeedsYou);
        assert_eq!(overview.needing_you(), 2);
    }

    #[test]
    fn titles_are_one_clean_line() {
        let mut session = session(1, 1, State::Idle);
        assert_eq!(session_title(&session), "claude");
        session.title = Some(" Fix\nit\x1b ".into());
        assert_eq!(session_title(&session), "Fix it");
    }

    #[test]
    fn splits_commands() {
        assert_eq!(split_command(" a  'b c' d\"e f\"g '' "), ["a", "b c", "de fg", ""]);
    }
}

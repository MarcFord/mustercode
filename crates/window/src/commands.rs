//! Everything the user can do. The keys and the command palette both come from
//! this one list, so nothing can be missing from either.

use gpui_kit::{Action, App, KeyBinding, Keystroke, component::kbd::Kbd};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Palette,
    Inbox,
    NextNeedsYou,
    GoToTask,
    NextTask,
    PreviousTask,
    NewTask,
    AddAgent,
    NewTerminal,
    OpenProject,
    CloseProject,
    Copies,
    Messages,
    ChainLimit,
    Extensions,
    RenameTask,
    CloseTask,
    NextSession,
    PreviousSession,
    RenameSession,
    RestartSession,
    CloseSession,
    Split,
    CloseSplit,
    NextSplit,
    WritePrompt,
    PromptHistory,
    StopTurn,
    Review,
    OpenFile,
    SaveFile,
    CloseSide,
    Definition,
    References,
    GoBack,
    Symbols,
    Complete,
    Explain,
    RenameSymbol,
    Format,
    Problems,
    NextProblem,
    Trust,
    Breakpoint,
    Debug,
    DebugWith,
    DebugPause,
    DebugStop,
    StepOver,
    StepInto,
    StepOut,
    Calls,
    Evaluate,
    NextChange,
    PreviousChange,
    Accept,
    Reject,
    UndoReject,
    Comment,
    SendComments,
    RemoveComment,
    OpenChange,
    ShowAll,
    ShowNotStaged,
    ShowStaged,
    StageChange,
    Commit,
    History,
    SwitchBranch,
    UpdateTask,
    AbortMerge,
    KeepOurs,
    KeepTheirs,
    KeepBoth,
    LandTask,
    Issues,
    MergeRequests,
    TaskMerge,
    TaskIssue,
    NewIssue,
    Push,
    Pull,
    Pipeline,
    SendReview,
    Wiki,
    PublishWiki,
    StartTopic,
    WriteComment,
    AnswerThread,
    ResolveThread,
    BriefThreads,
    ShowLog,
    BriefCheck,
    RunCheck,
    Approve,
    Ready,
    MergeTopic,
    CloseTopic,
    EditWiki,
    Browse,
    Refresh,
    Copy,
    Paste,
    Reconnect,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = mustercode, no_json)]
pub struct Run(pub Command);

/// Keys that the terminal needs, but that would otherwise move the focus.
#[derive(Clone, Debug, PartialEq, Action)]
#[action(namespace = mustercode, no_json)]
pub struct Tab {
    pub back: bool,
}

/// A command, what it is called, and its keys on macOS and elsewhere.
///
/// Elsewhere they hold Shift, because programs in a terminal use Ctrl alone.
type Entry = (Command, &'static str, &'static str, &'static str);

pub const COMMANDS: &[Entry] = &[
    (Command::Palette, "Show all commands", "cmd-shift-p", "ctrl-shift-p"),
    (Command::Inbox, "Show the inbox", "cmd-i", "ctrl-shift-m"),
    (Command::NextNeedsYou, "Go to the next agent that needs you", "cmd-j", "ctrl-shift-j"),
    (Command::GoToTask, "Go to a task", "cmd-p", "ctrl-shift-g"),
    (Command::NextTask, "Go to the next task", "cmd-alt-down", "ctrl-shift-down"),
    (Command::PreviousTask, "Go to the previous task", "cmd-alt-up", "ctrl-shift-up"),
    (Command::NewTask, "New task", "cmd-n", "ctrl-shift-n"),
    (Command::AddAgent, "Add an agent to this task", "cmd-shift-a", "ctrl-shift-a"),
    (Command::NewTerminal, "New terminal in this task", "cmd-t", "ctrl-shift-t"),
    (Command::OpenProject, "Open a project", "cmd-o", "ctrl-shift-o"),
    (Command::CloseProject, "Close a project", "", ""),
    (Command::Copies, "Choose ignored files, such as .env, that new tasks get", "", ""),
    (Command::Messages, "Show what the agents told each other", "", ""),
    (Command::ChainLimit, "Choose how often agents may prompt each other", "", ""),
    (Command::Extensions, "Add or remove languages and themes", "", ""),
    (Command::RenameTask, "Rename this task", "cmd-shift-r", "ctrl-shift-r"),
    (Command::CloseTask, "Close this task", "", ""),
    (Command::NextSession, "Next tab", "ctrl-tab", "ctrl-tab"),
    (Command::PreviousSession, "Previous tab", "ctrl-shift-tab", "ctrl-shift-tab"),
    (Command::RenameSession, "Rename this tab", "", ""),
    (Command::RestartSession, "Start this tab's program again", "", ""),
    (Command::CloseSession, "Close this tab", "cmd-w", "ctrl-shift-w"),
    (Command::Split, "Show another tab next to this one", "cmd-d", "ctrl-shift-d"),
    (Command::CloseSplit, "Show only this tab", "cmd-shift-x", "ctrl-shift-x"),
    (Command::NextSplit, "Go to the tab next to this one", "cmd-alt-right", "ctrl-shift-right"),
    (Command::WritePrompt, "Write a prompt", "cmd-e", "ctrl-shift-e"),
    (Command::PromptHistory, "Use an earlier prompt", "cmd-shift-h", "ctrl-shift-h"),
    (Command::StopTurn, "Stop what the agent is doing", "cmd-.", "ctrl-shift-k"),
    (Command::Review, "Review this task's changes", "cmd-shift-l", "ctrl-shift-l"),
    (Command::OpenFile, "Open a file of this task", "cmd-shift-o", "ctrl-shift-f"),
    (Command::SaveFile, "Save the file now", "cmd-s", "ctrl-shift-s"),
    (Command::CloseSide, "Close the review or file", "cmd-shift-w", "ctrl-shift-y"),
    (Command::Definition, "Code: go to the definition", "f12", "f12"),
    (Command::References, "Code: find where this is used", "shift-f12", "shift-f12"),
    (Command::GoBack, "Code: go back to where you were", "ctrl--", "ctrl-alt-left"),
    (Command::Symbols, "Code: go to a name in this file", "cmd-shift-.", "ctrl-shift-."),
    (Command::Complete, "Code: suggest what comes next", "ctrl-space", "ctrl-space"),
    (Command::Explain, "Code: explain what is at the cursor", "f1", "f1"),
    (Command::RenameSymbol, "Code: rename this everywhere", "f2", "f2"),
    (Command::Format, "Code: format this file", "alt-shift-f", "alt-shift-f"),
    (Command::Problems, "Code: show the problems in this file", "shift-f8", "shift-f8"),
    (Command::NextProblem, "Code: go to the next problem", "f8", "f8"),
    (Command::Trust, "Code: let a language server run in this task", "", ""),
    (Command::Breakpoint, "Debug: stop at this line, or no longer", "f9", "f9"),
    (Command::Debug, "Debug: run this file, or continue", "f5", "f5"),
    (Command::DebugWith, "Debug: run this file with arguments", "ctrl-f5", "ctrl-f5"),
    (Command::DebugPause, "Debug: pause", "f6", "f6"),
    (Command::DebugStop, "Debug: end the program, or close the debugger", "shift-f5", "shift-f5"),
    (Command::StepOver, "Debug: go to the next line", "f10", "f10"),
    (Command::StepInto, "Debug: go into the call", "f11", "f11"),
    (Command::StepOut, "Debug: go out of the call", "shift-f11", "shift-f11"),
    (Command::Calls, "Debug: go to a caller", "", ""),
    (Command::Evaluate, "Debug: look at a value", "shift-f9", "shift-f9"),
    (Command::NextChange, "Review: next change", "", ""),
    (Command::PreviousChange, "Review: previous change", "", ""),
    (Command::Accept, "Review: accept this change, or not", "", ""),
    (Command::Reject, "Review: reject this change", "", ""),
    (Command::UndoReject, "Review: bring the last rejected change back", "", ""),
    (Command::Comment, "Review: comment on this change", "", ""),
    (Command::RemoveComment, "Review: remove the last comment", "", ""),
    (Command::SendComments, "Review: send the comments to an agent", "", ""),
    (Command::OpenChange, "Review: edit this file here", "", ""),
    (Command::ShowAll, "Review: show all changes", "", ""),
    (Command::ShowNotStaged, "Review: show what is not staged", "", ""),
    (Command::ShowStaged, "Review: show what is staged", "", ""),
    (Command::StageChange, "Review: stage this change, or take it back", "", ""),
    (Command::Commit, "Commit", "cmd-shift-enter", "ctrl-shift-enter"),
    (Command::History, "Show an earlier commit", "", ""),
    (Command::SwitchBranch, "Change this task's branch", "", ""),
    (Command::UpdateTask, "Update this task from its base branch", "", ""),
    (Command::AbortMerge, "Undo a merge that is not finished", "", ""),
    (Command::KeepOurs, "Conflict: keep this branch's side", "", ""),
    (Command::KeepTheirs, "Conflict: keep the other branch's side", "", ""),
    (Command::KeepBoth, "Conflict: keep both sides", "", ""),
    (Command::LandTask, "Merge this task into its base branch", "", ""),
    (Command::Issues, "Show the issues", "cmd-shift-i", "ctrl-shift-i"),
    (Command::MergeRequests, "Show the merge requests", "cmd-shift-u", "ctrl-shift-u"),
    (
        Command::TaskMerge,
        "Go to this task's merge request, or make one",
        "cmd-shift-b",
        "ctrl-shift-b",
    ),
    (Command::TaskIssue, "Go to this task's issue", "", ""),
    (Command::NewIssue, "New issue", "", ""),
    (Command::Push, "Push this task's commits", "", ""),
    (Command::Pull, "Get what is new on the server into the project", "", ""),
    (Command::Pipeline, "Show the project's pipeline", "", ""),
    (Command::SendReview, "Review: put the comments on the merge request", "", ""),
    (Command::Wiki, "Show the wiki", "", ""),
    (Command::PublishWiki, "Publish the edited pages of the wiki", "", ""),
    (Command::StartTopic, "Page: start a task about this", "", ""),
    (Command::WriteComment, "Page: write a comment", "", ""),
    (Command::AnswerThread, "Page: answer in a thread", "", ""),
    (Command::ResolveThread, "Page: resolve a thread", "", ""),
    (Command::BriefThreads, "Page: give the open threads to an agent", "", ""),
    (Command::ShowLog, "Page: show a job's log", "", ""),
    (Command::BriefCheck, "Page: give a failed job to an agent", "", ""),
    (Command::RunCheck, "Page: run a job again", "", ""),
    (Command::Approve, "Page: approve", "", ""),
    (Command::Ready, "Page: end that this is a draft", "", ""),
    (Command::MergeTopic, "Page: merge", "", ""),
    (Command::CloseTopic, "Page: close, or open again", "", ""),
    (Command::EditWiki, "Page: edit this page of the wiki", "", ""),
    (Command::Browse, "Page: open in the browser", "", ""),
    (Command::Refresh, "Page: load again", "", ""),
    (Command::Copy, "Copy", "cmd-c", "ctrl-shift-c"),
    (Command::Paste, "Paste", "cmd-v", "ctrl-shift-v"),
    (Command::Reconnect, "Connect to the daemon again", "", ""),
    (Command::Quit, "Close the window. Agents keep running", "cmd-q", "ctrl-shift-q"),
];

/// Single keys that work while the changes have the focus, not a text.
const REVIEW_KEYS: &[(Command, &str)] = &[
    (Command::NextChange, "j"),
    (Command::PreviousChange, "k"),
    (Command::Accept, "a"),
    (Command::Reject, "r"),
    (Command::UndoReject, "u"),
    (Command::Comment, "c"),
    (Command::SendComments, "g"),
    (Command::RemoveComment, "x"),
    (Command::OpenChange, "e"),
    (Command::ShowAll, "1"),
    (Command::ShowNotStaged, "2"),
    (Command::ShowStaged, "3"),
    (Command::StageChange, "s"),
    (Command::History, "h"),
    (Command::KeepOurs, "o"),
    (Command::KeepTheirs, "t"),
    (Command::KeepBoth, "b"),
];

/// The same for a page about something on GitHub or GitLab.
const PAGE_KEYS: &[(Command, &str)] = &[
    (Command::StartTopic, "s"),
    (Command::WriteComment, "c"),
    (Command::AnswerThread, "t"),
    (Command::ResolveThread, "v"),
    (Command::BriefThreads, "g"),
    (Command::ShowLog, "l"),
    (Command::BriefCheck, "f"),
    (Command::RunCheck, "j"),
    (Command::Approve, "a"),
    (Command::Ready, "d"),
    (Command::MergeTopic, "m"),
    (Command::CloseTopic, "x"),
    (Command::EditWiki, "e"),
    (Command::Browse, "o"),
    (Command::Refresh, "r"),
];

fn keys((command, _, mac, other): &Entry) -> Option<&'static str> {
    let keys = if cfg!(target_os = "macos") { *mac } else { *other };
    let single = REVIEW_KEYS.iter().chain(PAGE_KEYS).find(|entry| entry.0 == *command);
    Some(keys).filter(|keys| !keys.is_empty()).or(single.map(|entry| entry.1))
}

/// Where a command's keys work. Where a text has the focus, a letter is only a
/// letter.
fn place(entry: &Entry) -> &'static str {
    let is_in = |keys: &[(Command, &str)]| keys.iter().any(|(command, _)| *command == entry.0);
    match () {
        () if is_in(REVIEW_KEYS) => "Reading > Diff",
        () if is_in(PAGE_KEYS) => "PageBody",
        // Programs in a terminal use these keys too.
        () if entry.1.starts_with("Code: ") => "FileEditor",
        () if entry.1.starts_with("Debug: ") => "FileEditor || Debugger",
        () => "Workspace",
    }
}

pub fn bind_keys(cx: &mut App) {
    let bind = |entry: &Entry| {
        keys(entry).map(|keys| KeyBinding::new(keys, Run(entry.0), Some(place(entry))))
    };
    cx.bind_keys(COMMANDS.iter().filter_map(bind));
    cx.bind_keys([
        KeyBinding::new("tab", Tab { back: false }, Some("Terminal")),
        KeyBinding::new("shift-tab", Tab { back: true }, Some("Terminal")),
    ]);
}

/// What the palette calls a command.
pub fn label(command: Command) -> &'static str {
    COMMANDS.iter().find(|entry| entry.0 == command).map_or("", |entry| entry.1)
}

/// How to show a command's keys, such as "Ctrl+Shift+P".
pub fn key_text(command: Command) -> Option<String> {
    let entry = COMMANDS.iter().find(|entry| entry.0 == command)?;
    Some(Kbd::format(&Keystroke::parse(keys(entry)?).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_commands_share_keys() {
        for mac in [true, false] {
            let keys = COMMANDS.iter().map(|entry| if mac { entry.2 } else { entry.3 });
            let mut keys: Vec<_> = keys.filter(|keys| !keys.is_empty()).collect();
            assert!(keys.iter().all(|keys| Keystroke::parse(keys).is_ok()));
            let all = keys.len();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), all);
        }
        for single in [REVIEW_KEYS, PAGE_KEYS] {
            let mut keys: Vec<_> = single.iter().map(|entry| entry.1).collect();
            keys.sort_unstable();
            keys.dedup();
            assert_eq!(keys.len(), single.len());
        }
    }
}

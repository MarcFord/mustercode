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

fn keys((command, _, mac, other): &Entry) -> Option<&'static str> {
    let keys = if cfg!(target_os = "macos") { *mac } else { *other };
    let review = || REVIEW_KEYS.iter().find(|entry| entry.0 == *command).map(|entry| entry.1);
    Some(keys).filter(|keys| !keys.is_empty()).or_else(review)
}

fn is_review_key(entry: &Entry) -> bool {
    REVIEW_KEYS.iter().any(|(command, _)| *command == entry.0)
}

pub fn bind_keys(cx: &mut App) {
    let bind = |entry: &Entry| {
        // Where a text has the focus, a letter is only a letter.
        let place = if is_review_key(entry) { "Reading > Diff" } else { "Workspace" };
        keys(entry).map(|keys| KeyBinding::new(keys, Run(entry.0), Some(place)))
    };
    cx.bind_keys(COMMANDS.iter().filter_map(bind));
    cx.bind_keys([
        KeyBinding::new("tab", Tab { back: false }, Some("Terminal")),
        KeyBinding::new("shift-tab", Tab { back: true }, Some("Terminal")),
    ]);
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
        let mut keys: Vec<_> = REVIEW_KEYS.iter().map(|entry| entry.1).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), REVIEW_KEYS.len());
    }
}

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
    (Command::Copy, "Copy", "cmd-c", "ctrl-shift-c"),
    (Command::Paste, "Paste", "cmd-v", "ctrl-shift-v"),
    (Command::Reconnect, "Connect to the daemon again", "", ""),
    (Command::Quit, "Close the window. Agents keep running", "cmd-q", "ctrl-shift-q"),
];

fn keys((_, _, mac, other): &Entry) -> Option<&'static str> {
    Some(if cfg!(target_os = "macos") { *mac } else { *other }).filter(|keys| !keys.is_empty())
}

pub fn bind_keys(cx: &mut App) {
    let bind = |entry: &Entry| {
        keys(entry).map(|keys| KeyBinding::new(keys, Run(entry.0), Some("Workspace")))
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
    }
}

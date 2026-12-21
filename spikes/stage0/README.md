# Stage 0 prototype

Throwaway code. It answers one question: can a GPUI Kit window be a view of
agents owned by a separate daemon, with a usable editor and diff?

**Answer: yes.** Tested 2026-12-21 on Hyprland 0.56.2 (native Wayland).

## Run it

From this directory (`rustup` picks the Rust version from `rust-toolchain.toml`):

    cargo build
    target/debug/stage0-ui <project> <file.go>

The window starts the daemon. Closing the window leaves agents running.
`target/debug/stage0-daemon` lists the commands, and `... stop` ends everything.

| Key | Action |
|---|---|
| Ctrl+Alt+N | Next agent that needs you |
| Ctrl+Alt+E | Editor on or off |
| Ctrl+Alt+D | Diff on or off |
| Ctrl+Enter | Send the prompt (ACP agents) |
| Ctrl+S | Save the file |

## Results

| Check | Result |
|---|---|
| Kill the window (SIGKILL) while two agents wait for approval, then reopen | Same processes, screen, history and open approvals |
| Close the window normally, with a daemon the window started | Command kept running |
| Claude Code in a terminal | Works, with colours, approvals and state from its hooks |
| Claude over ACP | Works, with approval buttons in the window |
| Diff | Side by side, highlighted, includes new files |
| gopls in the editor | Completion, documentation, hover and errors work |
| 48 MB of coloured output through a terminal | 1.35 s, unoptimised build |
| 30 idle shells | 35 MB in the daemon, no measurable CPU |

## Learned for stage 1 and later

- **Environment.** Programs started from the desktop do not get the shell's
  `PATH`, so `gopls` in `~/go/bin` was not found. Read the login shell's
  environment at start.
- **Agent settings.** A user's Claude settings can skip all approvals. The inbox
  then stays empty, and we should show that an agent runs without approvals.
- **State.** Claude Code's hooks report state reliably here. An interrupted turn
  was not tested and may leave the state at "working".
- **Focus.** If the focused view goes away, every shortcut stops working. The
  main window must always hold focus as a fallback.
- **Untracked files.** `git diff` leaves them out. Review must add them.
- **Rust 1.100 or newer.** GPUI 0.3.0 does not compile on 1.98.1.
- **UI tests.** GPUI Kit's driver can click and type, but its screenshots do not
  work on Linux. `grim -T` does. Hyprland pauses hidden windows, so capture twice.

## Not covered

macOS, Windows, KDE, GNOME, X11, input methods, selecting terminal text with the
mouse, mouse use inside terminal programs, restoring after a reboot, large files,
debuggers, and agents other than Claude.

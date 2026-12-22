# Mustercode

An open source, agent-first IDE in native Rust, for Linux, macOS and Windows.
Bring any AI agent that runs in a terminal or speaks the
[Agent Client Protocol](https://agentclientprotocol.com). Your agents and their
tasks are the main screen, and they keep running when you close the window.

**This is early work.** The background daemon, its command line tool and a
window with review, git and a simple editor exist. See [docs/design.md](docs/design.md) for the plan.

## Try it

You need [rustup](https://rustup.rs); it installs the right Rust version. On
Debian and Ubuntu, building the window also needs `libfontconfig1-dev`, `libxcb1-dev`,
`libxkbcommon-dev` and `libxkbcommon-x11-dev`.

```sh
cargo build --release
alias mustercode="$PWD/target/release/mustercode"

mustercode open .                   # the window, showing this project
mustercode new claude               # start an agent and use it; Ctrl+] leaves it running
mustercode                          # list sessions and their states
mustercode prompt --wait 1 "Fix the failing test"
mustercode attach 1
mustercode close 1
```

In the window, Ctrl+Shift+P (Cmd+Shift+P on macOS) lists every command and its
keys. Closing the window leaves everything running.

## Tasks and review

An agent gets a branch and folder of its own (a git worktree), so that several
can work on one project. Use `--here` with `mustercode new`, or the choice in the
window's list, to work in the project's own folder. The new folder has only what
is committed: not your uncommitted changes, and not ignored files such as `.env`.

Ctrl+Shift+L (Cmd+Shift+L) opens the review next to the agent. In it:

| Key | |
| --- | --- |
| `j` `k` | Next and previous change |
| `a` `r` `u` | Accept, reject, and undo the last rejection |
| `c` `x` `g` | Comment, remove the last comment, send all comments to the agent |
| `e` | Edit the file here |
| `1` `2` `3` `h` | All changes, not staged, staged, earlier commits |
| `s` | Stage this change, or take it back |
| `o` `t` `b` | In a conflict: keep this branch's side, the other side, or both |
| Ctrl+Shift+Enter | Commit |

The editor saves by itself, but never over a change by someone else. Closing a
task with unfinished work asks first. The same steps in a terminal:

```sh
mustercode tasks                    # tasks, their branches and folders
mustercode diff 1
mustercode commit 1 -m "Fix the test"
mustercode update 1                 # merge what is new in the base branch
mustercode land 1                   # move the base branch to the task's branch
mustercode finish 1                 # close it, unless work would be lost
```

States are `working`, `needs-you`, `done`, `idle`, `exited`, and `unknown` when
we cannot tell. `mustercode --help` shows every command.

After a reboot, the first command starts the daemon again. Shells start afresh,
and Claude Code, Codex, Grok and OpenCode continue their conversations when we
know which one it was. Any other command is listed but not run again, because
that could repeat its effects.

## Settings

`config.toml` is in `~/.config/mustercode` on Linux and macOS, and in
`%APPDATA%\Mustercode` on Windows. Everything in it is optional. Restart the window, or the daemon for
notifications, after a change.

```toml
theme = "system"          # or "tokyo-night", "tokyo-night-day"
font = "JetBrains Mono"   # for terminals
font_size = 13
notifications = true
notify_command = ["my-notifier"]   # gets a title and a text as arguments
```

With `system`, the window follows the active Omarchy theme where there is one,
and otherwise whether the system is light or dark.

Prompts are kept in a private file on your computer, so that you can use them
again. Values of environment variables that look like secrets, and common kinds
of keys, are removed first. That cannot catch every secret.

## Develop

`cargo test --workspace` runs everything, including tests that start real
daemons in temporary directories. `scripts/measure.sh` and
`scripts/measure-window.sh` measure memory and speed. Rules for contributors, human or not, are in
[AGENTS.md](AGENTS.md). [docs/platforms.md](docs/platforms.md) lists what each
operating system still lacks.

## Licence

Apache-2.0. The rules that read agents' screens are adapted from
[Herdr](https://github.com/herdrdev/herdr); see [NOTICE](NOTICE).

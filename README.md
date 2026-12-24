# Mustercode

An open source, agent-first IDE in native Rust, for Linux, macOS and Windows.
Bring any AI agent that runs in a terminal or speaks the
[Agent Client Protocol](https://agentclientprotocol.com). Your agents and their
tasks are the main screen, and they keep running when you close the window.

**This is early work.** The background daemon, its command line tool and a
window with review, git, an editor with language servers and debugging, and GitHub
and GitLab exist. See [docs/design.md](docs/design.md) for the plan.

## Install

[docs/install.md](docs/install.md) says which file of a
[release](https://github.com/MarcFord/mustercode/releases) to take, and how to make the
packages yourself. Version 0.1 is an early one: it was used by hand only on Linux with
Hyprland, and macOS and Windows warn about it because it is not signed.

## Build it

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

If your project needs such files, choose them with "Choose ignored files" in the
command list, or with `mustercode copies .env`. New tasks of that project then get
a copy, **and their agents can read it**. This is off until you choose a file. A
task for a merge request never gets one, because its code may be from others.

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

## Agents working together

Agents in the same project can prompt each other. Tell one to do so, for example:
"Ask the other agent to review this. Use `mustercode peers` and `mustercode prompt`."

| Command, for you and for agents | |
| --- | --- |
| `mustercode peers` | The other agents in this project and what they do |
| `mustercode prompt 2 "..." --wait` | Prompt one, and wait until it has finished |
| `mustercode read 2` | What is on its screen |

Every message is written down: **Show what the agents told each other** in the
commands, or `mustercode messages`. After one prompt of yours, agents can prompt
each other 5 times. Then the next message waits in the inbox, where you send or
discard it. **Choose how often agents may prompt each other** changes this for a
project, and "Never" turns it off.

A message to an agent that acts without asking always waits in the inbox, so
that a careful agent cannot have it do what it may not do itself. Mustercode
knows this from what the agent reports, from how it was started, and from Claude
Code's screen. OpenCode always counts, because it asks for nearly nothing unless
you set it up to. For Codex and Grok only the arguments count: when their own
settings turn the questions off, Mustercode does not know.

## Code

The editor uses the language servers that you have installed: `gopls`,
`basedpyright` or `pyright`, `typescript-language-server`, `rust-analyzer`,
and others. It installs none, and the head of a file says which one is missing.
A server starts when you open a file that needs it, and ends two minutes after
you close the last one. Code from someone else's fork gets one only when you allow it.

| Key | |
| --- | --- |
| F12, Shift+F12 | Go to the definition, find where something is used |
| Ctrl+Alt+Left (Ctrl+- on macOS) | Go back |
| Ctrl+Space, F1 | Suggest what comes next, explain what is at the cursor |
| Ctrl+. (Cmd+.) | Fixes that the server offers |
| F2, Alt+Shift+F | Rename everywhere, format the file |
| F8, Shift+F8 | Next problem, all problems |
| Ctrl+Shift+. (Cmd+Shift+.) | Names in this file |

### Debugging

Go, Python, JavaScript and TypeScript run under the debugger that you have
installed: [Delve](https://github.com/go-delve/delve), `debugpy`, or
[`js-debug`](https://github.com/microsoft/vscode-js-debug). A Python environment
in `.venv` or `venv` is used. A Go file runs its package, and a `_test.go` file
its tests. The program goes on when you close the window.

| Key | |
| --- | --- |
| F9, or a click on the line's number | Stop at this line, or no longer |
| F5, Ctrl+F5 | Run this file or continue, run it with arguments |
| F10, F11, Shift+F11 | Next line, into the call, out of it |
| Shift+F9 | Look at a value or an expression |
| F6, Shift+F5 | Pause, end the program |

### More languages and themes

`mustercode extension add <folder or git address>` adds them. It shows what an
extension does, and asks first. [docs/extensions.md](docs/extensions.md) says how
to write one: it is a small text file.

## GitHub and GitLab

Mustercode uses the [`gh`](https://cli.github.com) and
[`glab`](https://gitlab.com/gitlab-org/cli) programs that you are signed in to.
It never sees a token, and a server of your own works too. It finds the project
by the remote `origin`.

| Key | |
| --- | --- |
| Ctrl+Shift+I (Cmd+Shift+I) | Issues |
| Ctrl+Shift+U (Cmd+Shift+U) | Merge or pull requests |
| Ctrl+Shift+B (Cmd+Shift+B) | This task's merge request, or a new one for it |

A task can start from an issue, or from a merge request to review it here. On
such a page:

| Key | |
| --- | --- |
| `s` | Start a task about it |
| `c` `t` `v` | Comment, answer in a thread, resolve a thread |
| `l` `j` | Show a job's log, run a job again |
| `f` `g` | Give a failed job, or the open threads, to the task's agent |
| `a` `d` `m` `x` | Approve, end the draft, merge, close or open again |
| `o` `r` | Open in the browser, load again |

What people wrote there becomes a draft of a prompt. You read it before you send
it to an agent. The sidebar follows the pipeline of a task's merge request, and
you get a notification when it ends. The list of all commands also has new
issues, pushing and pulling, the project's pipeline, review comments for a merge
request, and the wiki, whose pages you edit as files and then publish.

```sh
mustercode issues
mustercode new --issue 12 claude    # a task about an issue
mustercode new --mr 34 claude       # a merge request's commits, in a task
mustercode propose 1                # push, and open a merge request
mustercode push 1
mustercode mr 34                    # with its pipeline and comments
mustercode pipeline
mustercode wiki
```

## States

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
theme = "system"          # or "tokyo-night", "tokyo-night-day", or an extension's
font = "JetBrains Mono"   # for terminals
font_size = 13
notifications = true
notify_command = ["my-notifier"]   # gets a title and a text as arguments
pipeline_interval = 30    # seconds, while a pipeline of a task is running

[languages]               # your own choice of server, by file ending
py = ["pylsp"]

[debuggers]               # the same for debuggers
ts = ["node", "/path/to/js-debug/src/dapDebugServer.js"]

[forges]                  # only for servers whose name does not say it
"code.example.com" = "gitlab"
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

# Mustercode: design

Status: base, licence and name approved 2026-12-21. Stage 0 passed the same day;
see `spikes/stage0/README.md` for results and lessons. Stages 1 to 4 are
done; their tests pass on Linux, macOS and Windows. See `docs/platforms.md` for what is left.

Items marked **Proposed** are not yet approved by the project owner. Everything
else comes from the owner's answers or was checked in source on the date above.

## What we are building

An open source, native Rust IDE where agents and their tasks are the main
screen, and a full code editor is one keystroke or click away. Developers bring
any AI they like, including any CLI that runs in a terminal.

### The problem

- Herdr keeps many agents running and says when one needs attention, but
  reviewing code means switching to VS Code.
- VS Code reviews code well, but is not agent-first, does not keep agents
  running in the background, and does not say when one needs attention.
- Issues, merge requests, pipelines and wikis live in yet another app.

### The test

The owner can work a full day across 10+ open projects, each with several
services or issues in progress, without opening Herdr, VS Code, or the GitLab
or GitHub website.

## Core loop

Issue or idea -> write a prompt -> agent works in its own worktree -> you are
told when it needs you -> review the diff -> commit -> merge request ->
pipeline is green -> merge.

A feature that does not serve this loop waits until the loop works end to end.

## Requirements

| Area | Decision |
|---|---|
| Platforms | Linux, macOS, Windows. Linux must work on KDE, GNOME and Hyprland. |
| Main screen | Agents and tasks. Editor one keystroke or click away. |
| Agents | Any CLI in a terminal, plus Agent Client Protocol (ACP). Leave room for our own agent later. |
| Lifetime | Agents keep running when the window closes. |
| Isolation | One git worktree per task. Sharing a checkout is opt-in. |
| Review | At the end of a task by default. Configurable per project. |
| Git | Stage, commit, branch, worktree, log, conflicts. |
| Forges | GitHub and GitLab, including self-hosted: issues, merge/pull requests, pipelines, wikis. |
| Agent interaction | Agents in the same project can see, prompt and wait on each other. |
| IDE | Language servers, debugging, extensions. |
| Prompts | Multi-line Markdown composer, with prompt history per project. |
| Approvals | Each agent keeps its own rules. All requests appear in one inbox. |
| Secrets | Environment variables or the OS keychain. |
| Principles | Keyboard-first, local-only, no account. |

"Local-only" means we run no service and collect no telemetry. The app still
talks to the AI providers, forges and extension registry the user chooses.

## Decision 1: build on permissively licensed parts (Approved)

The owner wants to keep a paid version possible. That rules out a Zed fork:
Zed's editor is GPL-3.0, so anything built on it could be sold but never closed.

| Option | Licence | Result |
|---|---|---|
| Fork Zed | GPL-3.0 | Most complete, but closes off a proprietary version. |
| Fork Lapce | Apache-2.0 | A real IDE today: language servers, debugger, plugins, terminal, Vim mode. Its UI would need rebuilding around agents. |
| **GPUI + GPUI Kit, with Lapce's backend code** | Apache-2.0 | Our own agent-first UI on ready-made parts. More IDE work than a fork. |
| Helix | MPL-2.0 | Strong editor, but built for the terminal. No graphical UI to reuse. |
| Fresh | GPL-3.0 | Same licence problem as Zed. |

What each part gives us, checked in source on 2026-12-21:

- **GPUI** (Zed's UI framework, 0.3.0): windows, rendering and input on Linux,
  macOS and Windows. Pre-1.0, so expect breaking changes.
- **GPUI Kit** (1.1.0): a code editor component with completion, hover,
  go-to-definition, code actions, folding and inlay hints; a diff view with
  conflict handling; dockable panels; Markdown; command menu. No terminal.
- **Lapce's `lapce-proxy`**: language server, debugger and WASI plugin hosting
  in about 9,600 lines, already separate from Lapce's UI. It uses Lapce's text
  types and an old plugin runtime (wasmtime 14), so we adapt it, not drop it in.
- **Herdr**: terminal persistence and agent state detection (decision 2).

Why not simply fork Lapce: the main screen, review and forge work are new
either way, Lapce's UI framework is pinned to its development branch, and one
person wrote about 90% of its recent commits. It remains the fallback.

What this costs: we connect the editor, language servers and debugger
ourselves, so the IDE matures more slowly than a Zed fork would.

**Licence for our code:** Apache-2.0 (Approved). Anyone, including us, can build
a paid product on it. That also means others can.

### Zed is the closest competitor

Zed already has a threads sidebar grouped by project, agents running in
parallel, terminal-based agents, worktrees and bell notifications. Our reasons
to exist are what it lacks:

1. Agents that outlive the window. Zed kills terminal processes when the
   terminal is dropped and shuts down agent connections when the app quits.
2. Agents and tasks as the main screen, not a side panel.
3. One inbox for approvals and attention across every project.
4. Issues, pipelines, merge requests and wikis. Zed's forge support covers
   links, avatars and similar, not managing these.
5. Agents that can work with each other, as in Herdr.

## Decision 2: a separate daemon owns every agent (Proposed)

```
  IDE window (GPUI)            CLI (used by people and agents)
          \                       /
           \    local socket     /
            +---- daemon -------+
            |  terminals        |
            |  ACP agents       |
            |  agent state      |
            |  approvals inbox  |
            |  prompt history   |
            +-------------------+
                     |
          claude, codex, grok, opencode, any CLI
```

- The daemon owns processes and state. The window is only a view of it and can
  close, crash or update without stopping work.
- The socket is local and restricted to the current user. No network port.
- After a reboot the processes are gone. The daemon restores the layout and
  resumes agent sessions where the agent supports it.
- Only shells and agents we know how to resume are started again. Running any
  other command twice could repeat its effects, so it is listed as exited.
  A resumed agent does not get its original options, such as `--model`, because
  they can include a prompt.
- What terminals showed is not saved to disk, because it can hold secrets.
- The daemon does not depend on GPUI, so it can be built and tested alone.

**Connecting the window.** The daemon keeps each terminal's screen and history.
A window that connects receives the current screen, then live output.

**Reusing Herdr.** Herdr is Apache-2.0 Rust and already solves terminal
persistence and agent state detection, with Windows support. It is a program,
not a library, and I found no ACP hosting in its API. We write our own daemon
and adapt Herdr's modules with attribution, rather than depending on it.

## Agents

| Requested | Terminal | ACP registry entry |
|---|---|---|
| Claude Code | yes | `claude-acp` |
| OpenAI Codex | yes | `codex-acp` |
| Grok | yes | `grok-build` |
| OpenCode | yes | `opencode` |
| OpenRouter | through an agent that supports it | none, it is a model provider |

- Every agent reports one of: working, needs you, done, idle, unknown.
- ACP agents report state directly. For terminal agents we use the agent's
  hooks first and screen detection second. We show "unknown" rather than guess.
- Terminal approvals appear in the inbox and open the terminal to answer. ACP
  approvals can be answered in the inbox.
- Our own agent, if we build one, connects through ACP like any other.

## Lean and fast

The owner's guiding principle. `AGENTS.md` has the rules that follow from it.

- **History.** The terminal library stores 24 bytes for each cell, even blank
  ones, so 10,000 lines of 100 columns take 24 MB. We move lines to our own store as
  soon as they scroll off. It keeps only text and styles, and compresses them
  with LZ4 once the terminal is quiet.
- **Screens.** The library sets aside 1,000 rows whenever a terminal scrolls or
  grows. We replace its grid with one that has only the rows needed.
- **Updates.** Clients get only the lines that changed, at most every 15 ms
  while the user types or scrolls, and every 50 ms while they only watch.
- **Freed memory** goes back to the system. On Linux we have to ask for that.
  We tried mimalloc: it used about ten times more memory and was no faster.
- **Window.** It attaches only to the sessions it shows, and draws the sidebar
  again only when that changes. When it falls behind, it stops reading and the
  daemon sends just the latest state.
- **Engine.** We use the GPUI Fast variant of the window library. On the same
  machine it took 26 MB instead of 35 and opened in 240 ms instead of 295.

- **Code colours.** Thirteen languages add 21 MB to the program on disk, and
  nothing to the memory or the start until code is shown.
- **Large changes.** Limiting a review to 1 MB of changes took the largest one
  from 304 MB to 97 MB. Using one memory pool for all threads takes the window
  back to 36 MB when it is closed, instead of 63 MB.

**The window's budget (Proposed).** Measured with `scripts/measure-window.sh` on
an i7-12700KF with an RTX 3060, at 1920x1080:

| | Budget | Now |
| --- | --- | --- |
| Memory of its own | 40 MB | 26 MB |
| Start until the first drawing | 300 ms | 240 ms |
| Processor time while nothing happens | None | None after the start |
| Processor time for 80 lines a second | 2% of a core | 2% |

The last one hardly depends on the size of the window: a frame costs about 1 ms,
most of it for layout and for sending it to the graphics card. So what counts is
how many frames are drawn.

The graphics driver's libraries come on top: 87 MB in all, with shared memory
counted in part. We cannot make those smaller.

## Main screen (Proposed)

- **Left:** projects, with their tasks and each task's state. Must stay
  readable with 10+ projects open.
- **Centre:** the selected task: its agents, terminals and prompt composer, as
  tabs and splits.
- **Right, on demand:** the task's diff, linked issue, merge request, pipeline.
- **Always visible:** a count of what needs you, and one key to jump to the next.
- **One key** swaps the centre between task and editor in the task's worktree.

A **task** is the central object: a goal, a worktree and branch, one or more
agents, its prompts, its diff, and optionally an issue and merge request.

## Review

Default: when the task finishes, review all its changes against the base
branch. Accept or reject by hunk, and send line comments back to the agent as
one prompt. Projects can choose per-turn or live review instead.

How it is built so far:

- An agent gets a worktree and a branch, `mustercode/<task>`. Terminals and other
  commands share the project's folder. Worktrees are in our state folder, not in
  the project. They have only committed files, so `.env` and the like are missing.
- The user can choose ignored files that a project's new tasks get a copy of. It
  is off by default, kept in our state and never read from the repository, and
  programs in a session cannot change it. A file is copied only if git ignores
  it in the worktree too, and never into the worktree of a merge request.
- The daemon runs the user's own git, so hooks, signing and settings apply.
  Looking at changes never touches the user's index.
- A review shows at most 1 MB of changes, cut between files, and says so.
- The daemon keeps the comments and what was accepted. A changed part is not
  accepted any more. A comment whose line changed is listed apart from the code.
- A comment prompt is never sent to an agent that waits for an answer.
- "Merge into" the base branch happens only if nothing new is there: the task is
  updated first, so that conflicts are resolved in the task.
- Closing a task never deletes unfinished work unless the user chooses that.
- The editor saves by itself, and never over a change by someone else.

Not built yet: the choice of per-turn or live review, and rejecting a part of a
binary file, a rename or a change of file mode.

## How GitHub and GitLab work

- The daemon runs the user's own `gh` and `glab`, as it runs git. Signing in,
  tokens, proxies and servers of one's own are theirs, and we need no HTTP code.
- A page loads when it is opened, after a change, and when the user comes back.
  Only the running pipeline of a task is asked about again and again, every 30
  seconds, for at most 4 hours. Otherwise nothing is asked.
- Approving and merging name the commit that the user has seen, so that newer
  commits are refused. Both ask first. Pushing never forces.
- Text from there is untrusted. It is quoted in a draft for the agent, never sent
  by itself. Hidden HTML comments are removed and images become links.
- What a page can do without, such as approvals, gets 6 seconds. GitLab's program
  repeats failed requests for much longer.
- Both keep a wiki as a git repository. We clone it when it is first opened, and
  the user edits files. Publishing is a commit, a rebase and a push.

Not built yet: a fork whose original is another remote, merging by itself when
the pipeline passes, cancelling jobs, changing labels and assignees, deleting
the server's branch after a merge, and failed pipelines in the inbox.

## Scope for the first public release (Proposed)

- **In:** everything in Requirements, with wikis last.
- **Out:** our own agent, automated multi-agent workflows, iOS, remote
  machines, VS Code extension compatibility, real-time collaboration.

### Languages and extensions

The owner's VS Code has only three theme extensions, so there is no extension
to replace. Language support matters more. By tracked files in the owner's
projects, the order is:

1. **First:** Python, Go, TypeScript/TSX, with debugging. Also Markdown, JSON,
   YAML, SQL, HTML, SCSS/CSS.
2. **Next:** shell, Terraform/HCL, Rust, Dockerfile.
3. **Later, through extensions:** Dart, Mako and others.

Themes: Tokyo Night, and following the active Omarchy theme.

The first release bundles the languages above.

Decided for now (2026-12-24): extensions are data, which means languages and themes in
text files, and no code.

- A runtime for plugins, as Zed and Lapce have, adds megabytes and a second way for
  code of others to run. Nothing we need yet asks for it.
- An extension can still name a language server, which runs as the user. So the
  user sees every command first, and agrees. The daemon fetches the extension again
  and adds it only if it still says the same.
- A server is given by its name, never by a path, so an extension cannot bring one.
- Not possible yet: colours for a language that is like none of ours, since that
  needs a grammar, which is code. Debuggers and new agents are not covered either.

## Agents working together

Decided: agents may prompt each other freely within a project. Every message is
logged and visible, and chain length is limited.

- A chain starts with a user's prompt. Each agent-to-agent prompt adds one.
- At the limit the chain stops and the message appears in the inbox. Default limit: 5
  (Proposed), configurable per project.
- Agents cannot prompt agents in another project.
- A message is written to `messages.jsonl` before it is sent. What looks like a
  secret is removed there.
- Each session knows how deep in a chain it is, also after a restart of the
  daemon. A message makes the receiver one deeper than the sender, and a prompt
  of the user makes it 0.
- Only an agent can get a message. In a shell it would run as a command, past the
  rules that its sender has to follow. It is also refused when we are not sure of
  the receiver's state, when that waits for an answer, and when the user has
  typed something there and not sent it.
- A message says that it is from an agent and not from the user.
- Decided: a message to an agent that acts without asking always waits in the
  inbox. Otherwise a careful agent could have it do what it may not do itself.
  The agent's last report counts, else its arguments. Claude Code's screen can
  add to that, because its hooks say nothing at the start or when the mode changes.
- Not solved: when only the settings of Codex or Grok turn the questions off, we
  do not know it, and messages go through. The daemon also knows the sender only by `MUSTERCODE_SESSION`, so a
  program that removes this is taken for the user, as any program of the user is.

## Language servers

- The daemon runs them, one for each task folder, so that two windows or a crash
  of the window do not start them again. They end two minutes after the last file closes.
- We watch no folders. The daemon compares the times of the project's files when
  an agent ends its turn, a file opens or the window becomes active, and only
  while a server runs. Then it tells the server what changed.
- The window sends only the part of a text that changed.
- A change to several files asks first. The review shows it like any other.
- Actions that would make the server run a command are not offered.

## Debugging

- The daemon runs the debugger and the program, over the Debug Adapter Protocol.
  Both go on when the window closes. A task has at most one.
- Breakpoints belong to the task and are kept with it.
- Delve connects to us, debugpy uses its own input and output, and js-debug gets a
  private socket. On Windows js-debug has to listen on a local port, which
  another user of the same computer could reach.
- What the program writes is kept up to 256 KB, and sent only as fast as a window
  reads it.
- When the program stops, its place opens next to the agent. The focus stays with
  the agent if the user is writing there.
- Not yet: `launch.json`, attaching to a program that runs, Rust and C, conditions
  on breakpoints, and a sign for breakpoints that the debugger cannot use.

## Stages

0. **Prove it.** On Hyprland: a GPUI Kit window with a terminal, an editor and a
   diff, connected to a throwaway daemon running Claude Code in a terminal and
   one agent over ACP. Close the window, reopen it, and find both still working
   with their history. Connect gopls to the editor to test the IDE path. If the
   editor or terminal is not good enough, revisit decision 1.
1. **Daemon.** Terminals, state detection, socket, CLI, restore after reboot.
2. **Agents first.** Task sidebar, inbox, notifications, prompt composer and
   history.
3. **Tasks and review.** Worktree per task, end-of-task review, comments back to
   the agent, git interface, basic editing. The owner should be able to stop
   using Herdr and VS Code for review here.
4. **Forges.** GitLab and GitHub: issues, merge requests, pipelines, then wikis.
5. **Full IDE.** Language servers and debugging for the first language group.
6. **Agents working together.** See, prompt and wait on each other.
7. **Extensions and public release.** Installers, documentation, and testing on
   KDE, GNOME, Hyprland, macOS and Windows.

CI builds all three operating systems from stage 1, so problems appear early.

## Risks

| Risk | Response |
|---|---|
| Zed adds the same features | Reach stage 3 quickly. Review at each stage. |
| The IDE half takes too long | Agents, review and git come first and are useful alone. Fork Lapce if stage 0 shows the parts do not fit. |
| GPUI breaks its API | Pin versions. Upgrade on purpose, not automatically. |
| GPUI Kit has no terminal view | Stage 0 built a basic one on `alacritty_terminal`. Text selection, mouse support and input methods remain. |
| State detection breaks when a CLI changes | Prefer hooks and ACP. Keep detection rules as data that can be updated. |
| Windows terminals and process handling differ | Build on Windows from stage 1. |
| Agents prompt each other in a loop | Limit to one project, log every message, cap the chain length. |

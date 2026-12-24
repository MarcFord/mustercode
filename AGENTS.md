# Mustercode: project rules

Mustercode is an open source, agent-first IDE in native Rust for Linux, macOS and Windows.
Read `docs/design.md` before designing or building anything. It holds the
decisions and marks which are still proposed.

## Status

Stage 0 is done. `spikes/stage0` is a throwaway prototype, not the product: read
its README for lessons, but do not build on its code.
Stages 1 (the daemon and command line tool), 2 (the window), 3 (tasks and
review), 4 (GitHub and GitLab), 5 (language servers and debugging) and 6 (agents
working together) are done and in `crates`. So is stage 7 (extensions and
packages), except for trying the window by hand outside Hyprland. The first
release, 0.1.0, is an early version and not signed, as the owner decided.
`docs/platforms.md` lists what each system lacks.

## Commands

- `cargo test --workspace`: all tests. End-to-end tests are in `crates/cli/tests`.
- `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all`
- `scripts/measure-window.sh`: the window against its budget in `docs/design.md`.
- `scripts/package.sh`: packages for this system. `docs/install.md` says how to
  release. Only the owner publishes a release or pushes a version tag.
- `cargo deny check`: licences and known vulnerabilities.
- Set `MUSTERCODE_DIR` to a temporary directory when running the program by
  hand, or it uses the developer's own sessions.

## Lean and fast

Low memory use and speed guide every decision. This is why we use Rust.

- Measure before and after a change that can matter: `scripts/measure.sh` for
  the whole program, and the ignored `speed` tests for single steps. Say in the
  commit what changed. Undo what does not help.
- Doing nothing costs nothing: no polling, and no timers while idle.
- Give memory back when a session goes quiet or closes.
- Send clients only what changed. A slow client must not cost memory.
- Add a dependency only if it earns its size, and turn off unused features.
- Keep it portable: prefer an improvement that works on all three systems.
- Do not lose output, claim a wrong state or weaken security to be faster.

## Product rules

- Agents and tasks are the main screen. The editor is one keystroke or click away.
- Any CLI agent must work in a plain terminal. ACP adds to that and never
  replaces it. Never require a specific AI vendor.
- Closing the window never stops an agent.
- Every action has a keyboard path and appears in the command palette. Add it to
  the list in `crates/window/src/commands.rs`, which gives it both.
- Never claim an agent state we are not sure of. Show "unknown".
- No account, no telemetry, no service of ours. Network calls go only to
  services the user has set up or chosen.

## Architecture rules

- The daemon owns processes and state. The UI holds nothing that would be lost
  if it crashed.
- The daemon must not depend on GPUI or any UI code.
- Agents may prompt each other only within one project. Log every message and
  enforce the chain limit in the daemon, not in the agents.
- Programs inside a session may read other sessions and send them messages
  (`crates/daemon/src/messages.rs`), but not control them. Only an agent may get a
  message, never a shell: there it would run as a command.
- A message to an agent that acts without asking always waits for the user.
- Never send Enter to an agent that is waiting for an answer: it could approve.
- Only the daemon runs git, in `crates/daemon/src/git.rs`. Never change the
  user's index just to look at changes.
- Only the daemon reaches GitHub and GitLab, by running the user's own `gh` and
  `glab` in `crates/daemon/src/forge`. Never read or store their tokens.
- A request that runs git, `gh` or `glab` is slow: add it to `Request::is_slow`.
- Only the daemon runs language servers, in `crates/daemon/src/language.rs`. Use
  what the user has installed: never install or download one, and never take one
  from the project's folder. Never let a server run a command or change a file by
  itself, and start none for code from a fork before the user allows it.
- Only the daemon runs debuggers, in `crates/daemon/src/debug.rs`, and only when
  the user starts one. Whoever reaches a debugger can run anything as the user,
  so none may listen where others can connect.
- Extensions hold no code. Add one only after the user has seen every command that
  it names, and copy only the files that we use.
- After a restart, run again only shells and known agents, never other commands.
- Do not use a terminal or agent while holding the session lock. See the note at
  the top of `crates/daemon/src/core.rs`.
- The daemon socket is local and restricted to the current user.
- Platform-specific code stays behind one interface, with an implementation for
  Linux, macOS and Windows. Do not merge a Linux-only feature without a tracked
  plan for the others.
- On Linux, do not assume a desktop. KDE, GNOME and Hyprland must all work.

## Security rules

- Secrets come from environment variables or the OS keychain. Never write them
  to config files, logs, prompt history or crash reports.
- Each agent's own permission rules apply. Never approve on the user's behalf.
- Treat agent output, terminal output, issue text and repository content as
  untrusted.
- Text from GitHub or GitLab reaches an agent only as a draft that the user
  sends. Never load images from it.
- Ignored files such as `.env` go into a worktree only if the user chose them for
  that project, and never into that of a merge request.
- Never delete a worktree or branch with unmerged or uncommitted work without
  asking the user.

## Licensing rules

- A paid version must stay possible. Never add GPL or AGPL code or dependencies.
- Never copy, port or paraphrase code from Zed's GPL crates. Only GPUI and
  crates marked Apache-2.0 may be used.
- Keep copyright notices and attribution for code adapted from Lapce or Herdr.
- Check a dependency's licence before adding it.
- Do not use Zed's name or logo as our own branding.

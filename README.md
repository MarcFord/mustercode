# Mustercode

An open source, agent-first IDE in native Rust, for Linux, macOS and Windows.
Bring any AI agent that runs in a terminal or speaks the
[Agent Client Protocol](https://agentclientprotocol.com). Your agents and their
tasks are the main screen, and they keep running when you close the window.

**This is early work.** The background daemon and its command line tool exist.
The window does not yet. See [docs/design.md](docs/design.md) for the plan.

## Try it

You need [rustup](https://rustup.rs); it installs the right Rust version.

```sh
cargo build --release
alias mustercode="$PWD/target/release/mustercode"

mustercode new claude               # start an agent and use it; Ctrl+] leaves it running
mustercode                          # list sessions and their states
mustercode prompt --wait 1 "Fix the failing test"
mustercode attach 1
mustercode close 1
```

States are `working`, `needs-you`, `done`, `idle`, `exited`, and `unknown` when
we cannot tell. `mustercode --help` shows every command.

After a reboot, the first command starts the daemon again. Shells start afresh,
and Claude Code, Codex, Grok and OpenCode continue their conversations when we
know which one it was. Any other command is listed but not run again, because
that could repeat its effects.

## Develop

`cargo test --workspace` runs everything, including tests that start real
daemons in temporary directories. `scripts/measure.sh` measures memory and speed. Rules for contributors, human or not, are in
[AGENTS.md](AGENTS.md). [docs/platforms.md](docs/platforms.md) lists what each
operating system still lacks.

## Licence

Apache-2.0. The rules that read agents' screens are adapted from
[Herdr](https://github.com/herdrdev/herdr); see [NOTICE](NOTICE).

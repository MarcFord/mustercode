# Platform status

What is different on each operating system, and what still has to be done.
Platform code is in `crates/daemon/src/platform`.

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Tests pass in CI | Yes | Yes | Yes |
| Used by hand with real agents | Yes | Not yet | Not yet |
| Socket | Unix socket, mode 0600 | Same | Unix socket in the user's private folder |
| Agent started by hand in a shell is recognised | Yes | Written, not tested | **No** |
| Ending a program | Hang-up signal, then kill | Same | `taskkill`, then forced |
| Memory use measured | Yes | No | No |

## To do

- **Windows: recognise agents started inside a shell.** This needs a walk of the
  process tree. Until then such a session shows "unknown". Agents started with
  `mustercode new` are not affected.
- **Windows: check that closing a session ends everything it started.** A job
  object would be more reliable than `taskkill`.
- **macOS and Windows: measure memory use.** `scripts/measure.sh` is for Linux.
  The savings are in shared code, but whether the system gets freed memory back
  is not known there.
- **All: start the daemon at login.** Sessions now come back when `mustercode`
  is first used after a reboot. Needs a systemd user unit, a launch agent and a
  Windows startup entry.

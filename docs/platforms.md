# Platform status

What is different on each operating system, and what still has to be done.
Platform code is in `crates/daemon/src/platform` and `crates/protocol/src/system`.

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Tests pass in CI | Yes | Yes | Yes |
| Used by hand with real agents | Yes | Not yet | Not yet |
| Socket | Unix socket, mode 0600 | Same | Unix socket in the user's private folder |
| Agent started by hand in a shell is recognised | Yes | Written, not tested | **No** |
| Ending a program | Hang-up signal, then kill | Same | `taskkill`, then forced |
| Window used by hand | Yes, on Hyprland | Not yet | Not yet |
| Notifications | `notify-send` | `osascript`, not tested | PowerShell, not tested |
| Memory use measured | Yes | No | No |

## To do

- **Linux: use the window by hand on full KDE and GNOME desktops.** It was tried with
  their window managers, KWin and Mutter, without a screen: it opens, takes keys, and on
  GNOME our own title bar can enlarge and close it. How it looks was not checked.
- **macOS and Windows: sign the programs.** Both systems warn about them until then.
  This needs an Apple Developer account and a certificate for Windows.
- **macOS and Windows: use worktrees and the review by hand.** Their tests pass
  only in CI, and Windows has limits on the length of paths.
- **All: publish a wiki for real.** Issues and merge requests were tried on GitHub
  and GitLab, on Linux. Wikis were only tested against a stand-in.
- **Windows: js-debug listens on a local port.** Another user of the computer
  could connect to it while a program is being debugged. A named pipe would be better.
- **macOS and Windows: use debuggers by hand.** Delve, debugpy and js-debug were
  tried on Linux. CI only uses a stand-in.
- **macOS and Windows: use language servers by hand.** On Linux, gopls, pyright
  and typescript-language-server were tried. On Windows, npm installs servers as
  `.cmd` files, which has not been tried.
- **All: try input methods**, such as for Japanese, in the terminal and composer.
- **All: a click on a notification does not open the window yet.**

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

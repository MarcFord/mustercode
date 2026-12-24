# Install

Take the file for your system from the
[releases](https://github.com/MarcFord/mustercode/releases). You also need
[git](https://git-scm.com), and the agents that you want to run. For GitHub and
GitLab, install `gh` and `glab`, and sign in with them.

| System | File | How |
| --- | --- | --- |
| Debian 13, Ubuntu 22.04 or later | `.deb` | `sudo apt install ./mustercode_*.deb` |
| Fedora | `.rpm` | `sudo dnf install ./mustercode-*.rpm` |
| Arch, Omarchy | `.pkg.tar.zst` | `sudo pacman -U ./mustercode-*.pkg.tar.zst` |
| Other Linux with glibc 2.35 or later | `.tar.gz` | Unpack it, and link both files in `bin` into a folder on your `PATH` |
| macOS 12 or later | `.dmg` | Move the app to Applications |
| Windows 10 (1809) or later | `-setup.exe` | Run it. It needs no administrator |

On Linux the window draws with Vulkan, so your graphics card needs a driver for it.

## The first start on macOS and Windows

The programs are not signed yet, so both systems warn you.

- **macOS:** open the app once, then choose **Open Anyway** in System Settings,
  under Privacy & Security.
- **Windows:** choose **More info** and then **Run anyway**.

You can check first that a file is ours. This needs `gh`:

```sh
gh attestation verify <file> --repo MarcFord/mustercode
```

For the `mustercode` command on macOS:

```sh
sudo ln -s /Applications/Mustercode.app/Contents/MacOS/mustercode /usr/local/bin/mustercode
```

## Update

Install the new version over the old one. The old daemon goes on running, with your
agents in it. When it does not fit the new version, the window or command says so.
Then this replaces it:

```sh
mustercode daemon stop
mustercode open
```

This ends all agents and terminals. Claude Code, Codex, Grok and OpenCode go on with
their conversations afterwards, and shells start afresh. **Anything else is not
started again**, so wait for it to finish first. On Windows the installer stops the
daemon itself, and asks before it does.

## Remove

Stop the daemon with `mustercode daemon stop`, then remove the program the way your
system does it. Your files stay:

| | Settings and extensions | Sessions, prompts and messages | Worktrees |
| --- | --- | --- | --- |
| Linux | `~/.config/mustercode` | `~/.local/state/mustercode` | `worktrees` in there |
| macOS | `~/.config/mustercode` | `~/Library/Application Support/Mustercode` | `~/.local/state/mustercode/worktrees` |
| Windows | `%APPDATA%\Mustercode` | `%LOCALAPPDATA%\Mustercode` | `worktrees` in there |

**Worktrees can hold work that is nowhere else.** `mustercode tasks` lists them.

## Make the packages yourself

`scripts/package.sh` builds those for your system into `target/packages`. It needs
[cargo-about](https://github.com/EmbarkStudios/cargo-about), and on Linux
[nfpm](https://nfpm.goreleaser.com).

To release, raise `version` in `Cargo.toml` and push a tag such as `v0.1.0`. CI
builds the packages, tries them on clean systems, and makes a draft of the release.
A person looks at it and publishes it.

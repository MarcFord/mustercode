# Extensions

An extension adds languages and themes. It is a folder with text files, holds no
code, and can be a git repository.

```sh
mustercode extension add ./dart                    # a folder
mustercode extension add https://example.com/dart  # or a git repository
mustercode extension list
mustercode extension remove dart
```

In the window, use **Add or remove languages and themes** in the command list.

Before one is added, you see all that it does. **Look at the programs it names:**
Mustercode runs a language server when you open a file with that ending, for
endings that it knows already too. It has to be a program that you have installed.
Only the files below are copied. To bring an extension up to date, add it again.

## `extension.toml`

```toml
name = "dart"                          # small letters, digits and "-"
description = "Dart and Flutter"

[[languages]]
endings = ["dart"]
id = "dart"                            # what language servers call it
like = "ts"                            # optional: use the colours of .ts files
server = ["dart", "language-server"]   # optional: the program and its arguments
```

An extension has at most 10 languages with 10 endings each, and 20 themes. A command
has at most 200 characters, all plain ones.

`like` takes the ending of a language that the editor has colours for: `css`, `go`,
`html`, `js`, `json`, `md`, `py`, `rs`, `sh`, `sql`, `toml`, `ts`, `tsx`, `yaml`.
Your own choice under `[languages]` in the settings counts more than an extension's.

## `themes/<name>.toml`

Has the names and colours of
[`tokyo-night.toml`](../crates/window/themes/tokyo-night.toml), all of them. These are the names in the
`colors.toml` of an Omarchy theme. Choose a theme with `theme = "<name>"` in the
settings, and open the window again. When a theme is not complete, you see Tokyo Night.

`LICENSE` is copied too, if there is one.

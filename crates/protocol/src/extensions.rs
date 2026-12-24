//! Extensions: a folder with languages and themes, described in text files. It
//! holds no code. What a language server needs, the user installs.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Paths;

const MANIFEST: &str = "extension.toml";
const LICENCES: &[&str] = &["LICENSE", "LICENSE.md", "LICENSE.txt"];
const MAX_FILE: u64 = 64 * 1024;
const MAX_THEMES: usize = 20;
/// The user has to be able to read all of it before agreeing.
const MAX_LANGUAGES: usize = 10;
const MAX_ENDINGS: usize = 10;
const MAX_COMMAND: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    /// Also the name of its folder.
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub languages: Vec<Language>,
    /// Found in its folder, not written in the manifest.
    #[serde(default)]
    pub themes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Language {
    /// Of its files, in small letters and without the dot.
    pub endings: Vec<String>,
    /// What language servers call it.
    pub id: String,
    /// The ending of a language that we know and that looks much like it. The
    /// editor uses the same colours.
    #[serde(default)]
    pub like: Option<String>,
    /// The language server's program and its arguments.
    #[serde(default)]
    pub server: Vec<String>,
}

fn is_name(name: &str) -> bool {
    let fits = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    (1..=40).contains(&name.len()) && !name.starts_with('-') && name.chars().all(fits)
}

/// A link could show us, and then others, any file of the user.
fn text(file: &Path) -> Result<String> {
    let name = file.file_name().unwrap_or_default().display();
    let about = fs::symlink_metadata(file).with_context(|| format!("it has no {name}"))?;
    if !about.is_file() || about.len() > MAX_FILE {
        bail!("{name} is not a small file");
    }
    fs::read_to_string(file).with_context(|| format!("{name} could not be read"))
}

fn themes(folder: &Path) -> Vec<String> {
    let Ok(files) = fs::read_dir(folder.join("themes")) else { return vec![] };
    let name = |file: fs::DirEntry| {
        let name = file.file_name().to_str()?.strip_suffix(".toml")?.to_owned();
        (is_name(&name) && file.file_type().ok()?.is_file()).then_some(name)
    };
    let mut names: Vec<_> = files.flatten().filter_map(name).take(MAX_THEMES).collect();
    names.sort();
    names
}

fn theme_file(folder: &Path, theme: &str) -> PathBuf {
    folder.join("themes").join(format!("{theme}.toml"))
}

impl Extension {
    /// Reads the one in this folder.
    pub fn read(folder: &Path) -> Result<Self> {
        let mut found: Self = toml::from_str(&text(&folder.join(MANIFEST))?)
            .with_context(|| format!("{MANIFEST} is not valid"))?;
        if !is_name(&found.name) {
            bail!("an extension's name has only small letters, digits and \"-\"");
        }
        if found.languages.len() > MAX_LANGUAGES {
            bail!("an extension has at most {MAX_LANGUAGES} languages");
        }
        for language in &found.languages {
            let command = language.server.join(" ");
            let plain = command.chars().all(|c| c.is_ascii_graphic() || c == ' ');
            if command.len() > MAX_COMMAND || !plain || command.contains("  ") {
                bail!("a language server's command has to be short and plain");
            }
            if language.endings.len() > MAX_ENDINGS
                || language.endings.is_empty()
                || !language.endings.iter().all(|end| is_name(end))
            {
                bail!("a language needs the endings of its files, such as \"dart\"");
            }
            // The user's own program, and not one that somebody brings along.
            if language.server.first().is_some_and(|name| {
                name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with(['-', '.'])
            }) {
                bail!("a language server is given by its name, without a folder");
            }
        }
        found.themes = themes(folder);
        Ok(found)
    }

    /// What it does, for the user to decide about it. All of it matters.
    pub fn effects(&self) -> Vec<String> {
        let language = |language: &Language| {
            let endings: Vec<_> = language.endings.iter().map(|end| format!(".{end}")).collect();
            let endings = endings.join(", ");
            match language.server.is_empty() {
                true => format!("knows {endings} files"),
                false => format!("runs `{}` for {endings} files", language.server.join(" ")),
            }
        };
        let themes = self.themes.iter().map(|theme| format!("has the theme {theme}"));
        self.languages.iter().map(language).chain(themes).collect()
    }
}

impl Paths {
    fn extensions_folder(&self) -> PathBuf {
        self.config.join("extensions")
    }

    /// Those that are installed. One that cannot be read is left out.
    pub fn extensions(&self) -> Vec<Extension> {
        let Ok(folders) = fs::read_dir(self.extensions_folder()) else { return vec![] };
        let read = |folder: fs::DirEntry| Extension::read(&folder.path()).ok();
        let mut found: Vec<_> = folders.flatten().filter_map(read).collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        found
    }

    /// The colours of an extension's theme.
    pub fn theme(&self, name: &str) -> Option<String> {
        let folders = fs::read_dir(self.extensions_folder()).ok().filter(|_| is_name(name))?;
        folders.flatten().find_map(|folder| text(&theme_file(&folder.path(), name)).ok())
    }

    /// Copies one from `folder`, only the files that we use.
    pub fn add_extension(&self, folder: &Path) -> Result<()> {
        let new = Extension::read(folder)?;
        let mut files = vec![];
        for theme in &new.themes {
            let colors = text(&theme_file(folder, theme))?;
            colors.parse::<toml::Table>().with_context(|| format!("{theme}.toml is not valid"))?;
            files.push((theme_file(Path::new(""), theme), colors));
        }
        let licence = |name: &&str| Some((PathBuf::from(name), text(&folder.join(name)).ok()?));
        files.extend(LICENCES.iter().filter_map(licence));
        // Last, because without it there is no extension.
        files.push((MANIFEST.into(), text(&folder.join(MANIFEST))?));

        let target = self.extensions_folder().join(&new.name);
        if target.join(MANIFEST).exists() {
            self.remove_extension(&new.name)?;
        }
        fs::create_dir_all(target.join("themes"))?;
        for (name, text) in files {
            fs::write(target.join(name), text)?;
        }
        Ok(())
    }

    /// Leaves files that we did not put there.
    pub fn remove_extension(&self, name: &str) -> Result<()> {
        let folder = self.extensions_folder().join(name);
        if !is_name(name) || !folder.join(MANIFEST).exists() {
            bail!("no extension is called {name}");
        }
        // The user can link the folder of one that they are writing.
        if fs::symlink_metadata(&folder)?.is_symlink() {
            return Ok(fs::remove_file(&folder).or_else(|_| fs::remove_dir(&folder))?);
        }
        fs::remove_file(folder.join(MANIFEST))?;
        for theme in themes(&folder) {
            fs::remove_file(theme_file(&folder, &theme))?;
        }
        for name in LICENCES {
            let _ = fs::remove_file(folder.join(name));
        }
        for folder in [folder.join("themes"), folder] {
            match fs::remove_dir(folder) {
                Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DART: &str = "name = 'dart'\n[[languages]]\nendings = ['dart']\nid = 'dart'\n\
                        like = 'ts'\nserver = ['dart', 'language-server']\n";

    fn paths(dir: &Path) -> Paths {
        Paths { state: dir.into(), config: dir.join("config"), worktrees: dir.into() }
    }

    #[test]
    fn copies_only_what_it_knows() {
        let dir = tempfile::tempdir().unwrap();
        let (from, paths) = (dir.path().join("from"), paths(dir.path()));
        fs::create_dir_all(from.join("themes")).unwrap();
        fs::write(from.join(MANIFEST), DART).unwrap();
        fs::write(from.join("themes/sea.toml"), "mode = 'dark'").unwrap();
        fs::write(from.join("run.sh"), "").unwrap();
        paths.add_extension(&from).unwrap();
        let found = paths.extensions();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].effects(),
            ["runs `dart language-server` for .dart files", "has the theme sea"]
        );
        assert_eq!(paths.theme("sea").as_deref(), Some("mode = 'dark'"));
        assert_eq!(paths.theme("../../from/themes/sea"), None);
        let folder = paths.config.join("extensions/dart");
        assert!(!folder.join("run.sh").exists());

        // Again, without the theme. What the user put there stays.
        fs::remove_file(from.join("themes/sea.toml")).unwrap();
        fs::write(folder.join("mine"), "").unwrap();
        paths.add_extension(&from).unwrap();
        assert_eq!(paths.theme("sea"), None);
        paths.remove_extension("dart").unwrap();
        assert!(paths.extensions().is_empty() && folder.join("mine").exists());
        assert!(paths.remove_extension("dart").is_err());
        assert!(paths.remove_extension("../extensions/dart").is_err());
    }

    #[test]
    fn refuses_what_it_should_not_trust() {
        let dir = tempfile::tempdir().unwrap();
        for (old, new) in [
            ("'dart'\n[[", "'../dart'\n[["),
            ("['dart', ", "['./dart', "),
            ("['dart', ", "['/tmp/dart', "),
            ("endings = ['dart']", "endings = []"),
            ("like", "unknown"),
            ("language-server", "a                    b"),
            ("language-server", "\u{202e}x"),
            ("language-server", &"x".repeat(MAX_COMMAND)),
        ] {
            assert!(DART.contains(old));
            fs::write(dir.path().join(MANIFEST), DART.replacen(old, new, 1)).unwrap();
            assert!(Extension::read(dir.path()).is_err(), "{new}");
        }
        fs::write(dir.path().join(MANIFEST), "#".repeat(MAX_FILE as usize + 1)).unwrap();
        assert!(Extension::read(dir.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn follows_no_links_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("secret"), DART).unwrap();
        std::os::unix::fs::symlink("secret", dir.path().join(MANIFEST)).unwrap();
        assert!(Extension::read(dir.path()).is_err());
    }
}

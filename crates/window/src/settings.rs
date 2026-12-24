//! The user's settings for the window, from the same `config.toml` that the
//! daemon reads.

use std::path::PathBuf;

use gpui_kit::{App, Global, SharedString};
use mustercode_protocol::Paths;
use serde::Deserialize;

/// Tried in this order when the user has not chosen a font.
const FONTS: &[&str] = &[
    "JetBrainsMono Nerd Font",
    "JetBrains Mono",
    "SF Mono",
    "Menlo",
    "Cascadia Mono",
    "Consolas",
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Liberation Mono",
];

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeChoice {
    /// The Omarchy theme where there is one, otherwise light or dark as the
    /// system is.
    #[default]
    System,
    TokyoNight,
    TokyoNightDay,
    /// From an extension.
    #[serde(untagged)]
    Named(String),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// For terminals.
    pub font: Option<String>,
    pub font_size: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self { theme: ThemeChoice::default(), font: None, font_size: 13. }
    }
}

/// The font of terminals.
pub struct TerminalFont {
    pub family: SharedString,
    pub size: f32,
}

impl Global for TerminalFont {}

impl Settings {
    pub fn load() -> Self {
        let file: Option<PathBuf> = Paths::find().ok().map(|paths| paths.settings());
        let text = file.and_then(|file| std::fs::read_to_string(file).ok()).unwrap_or_default();
        Self::parse(&text)
    }

    fn parse(text: &str) -> Self {
        let mut settings: Self = toml::from_str(text).unwrap_or_default();
        settings.font_size = settings.font_size.clamp(6., 48.);
        settings
    }

    pub fn apply(&self, cx: &mut App) {
        let family = self.font.clone().unwrap_or_else(|| {
            let installed = cx.text_system().all_font_names();
            let font = FONTS.iter().find(|font| installed.iter().any(|name| name == *font));
            font.unwrap_or(&"monospace").to_string()
        });
        cx.set_global(TerminalFont { family: family.into(), size: self.font_size });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_settings() {
        let settings =
            Settings::parse("theme = 'tokyo-night-day'\nfont_size = 400\nnotifications = false");
        assert_eq!((settings.theme, settings.font_size), (ThemeChoice::TokyoNightDay, 48.));
        assert_eq!(Settings::parse("theme = 'sea'").theme, ThemeChoice::Named("sea".into()));
        assert_eq!(Settings::parse("theme = 3").theme, ThemeChoice::System);
    }
}

//! Colours, from one of our themes or from the active Omarchy theme.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    component::{Theme, ThemeConfig, ThemeMode},
    *,
};
use mustercode_protocol::{CheckState, Paths, State};
use serde::Deserialize;

use crate::settings::{Settings, ThemeChoice};

/// The names are those of Omarchy's `colors.toml`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Colors {
    mode: String,
    accent: String,
    selection: String,
    muted: String,
    background: String,
    dark_background: String,
    lighter_background: String,
    foreground: String,
    bright_foreground: String,
    red: String,
    yellow: String,
    green: String,
    cyan: String,
    blue: String,
    magenta: String,
    bright_red: String,
    bright_yellow: String,
    bright_green: String,
    bright_cyan: String,
    bright_blue: String,
    bright_magenta: String,
}

const TOKYO_NIGHT: &str = include_str!("../themes/tokyo-night.toml");
const TOKYO_NIGHT_DAY: &str = include_str!("../themes/tokyo-night-day.toml");

/// The colours that the window library has no place for.
pub struct Palette {
    /// The 16 basic terminal colours.
    pub terminal: [Hsla; 16],
    pub working: Hsla,
    pub needs_you: Hsla,
    pub done: Hsla,
}

impl Global for Palette {}

pub fn state_color(state: State, cx: &App) -> Hsla {
    let palette = cx.global::<Palette>();
    match state {
        State::Working => palette.working,
        State::NeedsYou => palette.needs_you,
        State::Done => palette.done,
        State::Idle | State::Unknown | State::Exited => cx.global::<Theme>().muted_foreground,
    }
}

pub fn check_color(state: CheckState, cx: &App) -> Hsla {
    let (palette, theme) = (cx.global::<Palette>(), cx.global::<Theme>());
    match state {
        CheckState::Running => palette.working,
        CheckState::Passed => theme.success,
        CheckState::Failed => theme.danger,
        CheckState::Stopped | CheckState::Manual => theme.warning,
        CheckState::Skipped => theme.muted_foreground,
    }
}

/// Applies the theme, and again when what it follows changes.
pub fn follow(settings: Settings, window: &mut Window, cx: &mut App) {
    apply(&settings.theme, window.appearance(), cx);
    if settings.theme != ThemeChoice::System {
        return;
    }
    window
        .observe_window_appearance(move |window, cx| {
            apply(&ThemeChoice::System, window.appearance(), cx);
            window.refresh();
        })
        .detach();
    #[cfg(target_os = "linux")]
    if let Some(directory) = omarchy() {
        let handle = window.window_handle();
        cx.spawn(async move |cx| {
            let (sender, changes) = async_channel::bounded(1);
            // The watcher lives as long as this task, which waits without polling.
            let Some(_watcher) = watch(&directory, sender) else { return };
            while changes.recv().await.is_ok() {
                // One change of theme writes many files.
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                let _ = changes.try_recv();
                let applied = handle.update(cx, |_, window, cx| {
                    apply(&ThemeChoice::System, window.appearance(), cx);
                    window.refresh();
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

#[cfg(target_os = "linux")]
fn watch(
    directory: &std::path::Path,
    changed: async_channel::Sender<()>,
) -> Option<notify::RecommendedWatcher> {
    use notify::{RecursiveMode, Watcher as _};
    let tell = move |event: notify::Result<notify::Event>| {
        // Reading the theme is an event too, and must not cause another read.
        if event.is_ok_and(|event| !event.kind.is_access()) {
            let _ = changed.try_send(());
        }
    };
    let mut watcher = notify::recommended_watcher(tell).ok()?;
    watcher.watch(directory, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}

/// Where Omarchy keeps the active theme, in newer and older versions.
fn omarchy() -> Option<PathBuf> {
    let home = std::env::home_dir().filter(|_| cfg!(target_os = "linux"))?;
    let places = [".local/state/omarchy/current", ".config/omarchy/current"];
    places.iter().map(|place| home.join(place)).find(|path| path.join("theme").exists())
}

fn apply(choice: &ThemeChoice, appearance: WindowAppearance, cx: &mut App) {
    let light = matches!(appearance, WindowAppearance::Light | WindowAppearance::VibrantLight);
    let from_omarchy = || {
        let file = omarchy()?.join("theme/colors.toml");
        toml::from_str(&std::fs::read_to_string(file).ok()?).ok()
    };
    let own = |text| toml::from_str(text).expect("our themes are valid");
    let usual = || own(if light { TOKYO_NIGHT_DAY } else { TOKYO_NIGHT });
    let named = |name: &str| toml::from_str(&Paths::find().ok()?.theme(name)?).ok();
    let colors: Colors = match choice {
        ThemeChoice::TokyoNight => own(TOKYO_NIGHT),
        ThemeChoice::TokyoNightDay => own(TOKYO_NIGHT_DAY),
        ThemeChoice::System => from_omarchy().unwrap_or_else(usual),
        ThemeChoice::Named(name) => named(name).unwrap_or_else(usual),
    };
    colors.apply(cx);
}

/// This much of the first colour, and the rest of the second.
fn mix(one: &str, other: &str, share: f32) -> String {
    let (Ok(a), Ok(b)) = (Rgba::try_from(one), Rgba::try_from(other)) else {
        return one.to_owned();
    };
    let part = |a: f32, b: f32| ((a * share + b * (1. - share)) * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", part(a.r, b.r), part(a.g, b.g), part(a.b, b.b))
}

/// Filled when there is something to know, hollow when it is quiet.
pub fn state_dot(state: State, cx: &App) -> Div {
    let color = state_color(state, cx);
    let dot = div().flex_none().size_2().rounded_full();
    match state {
        State::Working | State::NeedsYou | State::Done => dot.bg(color),
        State::Idle | State::Unknown | State::Exited => dot.border_1().border_color(color),
    }
}

impl Colors {
    /// The colours of the editor and of code, in the form the library reads.
    fn code(&self) -> toml::Table {
        let quiet = mix(&self.foreground, &self.background, 0.5);
        let line = mix(&self.lighter_background, &self.background, 0.5);
        let mut code = toml::Table::new();
        for (name, color) in [
            ("editor.background", &self.background),
            ("editor.foreground", &self.foreground),
            ("editor.active_line.background", &line),
            ("editor.line_number", &quiet),
            ("editor.active_line_number", &self.foreground),
        ] {
            code.insert(name.into(), color.clone().into());
        }
        let mut syntax = toml::Table::new();
        for (names, color) in [
            (&["comment", "comment.doc"][..], &quiet),
            (&["keyword", "preproc", "tag.doctype"], &self.magenta),
            (&["string", "text.literal", "text.code.span"], &self.green),
            (&["function", "title", "link_text"], &self.blue),
            (&["type", "constructor", "enum", "string.escape", "string.regex"], &self.cyan),
            (&["number", "boolean", "constant", "attribute"], &self.yellow),
            (&["tag"], &self.red),
        ] {
            for name in names {
                let mut style = toml::Table::new();
                style.insert("color".into(), color.clone().into());
                syntax.insert((*name).into(), style.into());
            }
        }
        code.insert("syntax".into(), syntax.into());
        code
    }

    fn apply(&self, cx: &mut App) {
        let color = |hex: &str| Rgba::try_from(hex).map_or(hsla(0., 0., 0.5, 1.), Hsla::from);
        cx.set_global(Palette {
            terminal: [
                color(&self.dark_background),
                color(&self.red),
                color(&self.green),
                color(&self.yellow),
                color(&self.blue),
                color(&self.magenta),
                color(&self.cyan),
                color(&self.foreground),
                color(&self.muted),
                color(&self.bright_red),
                color(&self.bright_green),
                color(&self.bright_yellow),
                color(&self.bright_blue),
                color(&self.bright_magenta),
                color(&self.bright_cyan),
                color(&self.bright_foreground),
            ],
            working: color(&self.blue),
            needs_you: color(&self.yellow),
            done: color(&self.green),
        });

        let set = |hex: &String| Some(SharedString::from(hex.clone()));
        let mut config = ThemeConfig::default();
        config.name = "Mustercode".into();
        config.mode = if self.mode == "light" { ThemeMode::Light } else { ThemeMode::Dark };
        let c = &mut config.colors;
        c.background = set(&self.background);
        c.foreground = set(&self.foreground);
        c.border = set(&self.lighter_background);
        c.input = set(&self.muted);
        c.ring = set(&self.accent);
        c.caret = set(&self.bright_foreground);
        c.selection = set(&self.selection);
        c.muted = set(&self.lighter_background);
        // Themes differ in how faint their dim text is, and some cannot be read.
        c.muted_foreground = Some(mix(&self.foreground, &self.background, 0.68).into());
        c.accent = set(&self.selection);
        c.accent_foreground = set(&self.bright_foreground);
        c.primary = set(&self.accent);
        c.primary_foreground = set(&self.background);
        c.secondary = set(&self.lighter_background);
        c.secondary_foreground = set(&self.foreground);
        c.popover = set(&self.dark_background);
        c.popover_foreground = set(&self.foreground);
        c.sidebar = set(&self.dark_background);
        c.sidebar_foreground = set(&self.foreground);
        c.sidebar_border = set(&self.lighter_background);
        c.sidebar_accent = set(&self.selection);
        c.sidebar_accent_foreground = set(&self.bright_foreground);
        c.title_bar = set(&self.dark_background);
        c.title_bar_border = set(&self.lighter_background);
        c.list_active = set(&self.selection);
        c.list_active_border = set(&self.accent);
        c.link = set(&self.blue);
        c.danger = set(&self.red);
        c.warning = set(&self.yellow);
        c.success = set(&self.green);
        c.info = set(&self.blue);
        config.highlight = self.code().try_into().ok();
        let config = Rc::new(config);
        Theme::update(cx, |theme| theme.apply_config(&config));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // The window library has one of its own.
    use core::prelude::v1::test;

    #[test]
    fn our_themes_are_complete() {
        for text in [TOKYO_NIGHT, TOKYO_NIGHT_DAY] {
            let colors: Colors = toml::from_str(text).unwrap();
            assert!(Rgba::try_from(colors.background.as_str()).is_ok());
            assert_eq!(mix("#ffffff", "#000000", 0.5), "#808080");
        }
    }

    #[test]
    fn the_editor_has_the_colours_of_the_theme() {
        for text in [TOKYO_NIGHT, TOKYO_NIGHT_DAY] {
            let colors: Colors = toml::from_str(text).unwrap();
            let mut config = ThemeConfig::default();
            config.highlight = Some(colors.code().try_into().unwrap());
            let style = config.highlight.unwrap();
            let background = Hsla::from(Rgba::try_from(&*colors.background).unwrap());
            assert_eq!(style.editor_background, Some(background));
            assert!(style.syntax.style("keyword").is_some());
        }
    }
}

//! The Mustercode window. It shows what the daemon has, and sends it what the
//! user wants. Closing or losing it stops nothing.

// Windows would open a console next to the window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

extern crate gpui_kit as gpui;

mod code;
mod commands;
mod editor;
mod forge;
mod inbox;
mod keys;
mod language;
mod link;
mod model;
mod page;
mod pane;
mod patch;
mod picker;
mod review;
mod settings;
mod sidebar;
mod terminal;
#[cfg(test)]
mod tests;
mod theme;
mod workspace;

use std::path::PathBuf;

use gpui_kit::*;

use crate::{link::Link, settings::Settings, workspace::Workspace};

fn main() {
    mustercode_protocol::share_memory();
    let project = std::env::args_os().nth(1).map(PathBuf::from);
    let project = project.and_then(|path| std::path::absolute(path).ok());
    // Connecting does not hold up the first drawing.
    let (link, messages) = Link::connect();
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        // A picture of the window alone would miss them.
        #[cfg(feature = "driver")]
        gpui_kit::base::set_popups_beyond_window(false, cx);
        commands::bind_keys(cx);
        let settings = Settings::load();
        settings.apply(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            app_id: Some("mustercode".into()),
            titlebar: Some(TitlebarOptions {
                title: Some("Mustercode".into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(480.), px(320.))),
            ..Default::default()
        };
        let window = gpui_kit::open_window(options, cx, move |window, cx| {
            theme::follow(settings, window, cx);
            cx.new(|cx| Workspace::new(link, messages, project, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = window.await {
                eprintln!("could not open a window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

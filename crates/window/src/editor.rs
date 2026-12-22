//! A file of a task, to read or change it.
//!
//! It saves by itself shortly after the user stops typing, so that nothing is
//! lost with the window. It never replaces what someone else has written.

use std::{path::PathBuf, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::DiffFile,
        h_flex,
        input::{Editor, EditorState, InputEvent, Position},
        v_flex,
    },
    *,
};

use crate::{
    commands::{Command, Run},
    settings::TerminalFont,
};

const SAVE_DELAY: Duration = Duration::from_secs(1);
const MAX_FILE: u64 = 4 * 1024 * 1024;

pub enum EditorEvent {
    /// The file on the disk is different now.
    Saved,
}

pub struct FileEditor {
    /// Relative to the task's folder, for the user.
    pub name: String,
    path: PathBuf,
    state: Entity<EditorState>,
    /// What is on the disk, as far as we know.
    saved: String,
    saving: Option<Task<()>>,
    problem: Option<Problem>,
    _events: Subscription,
}

enum Problem {
    /// Someone else has changed the file, and the user too.
    Changed,
    Failed(SharedString),
}

impl EventEmitter<EditorEvent> for FileEditor {}

fn read(path: &PathBuf) -> Result<String, String> {
    let data = std::fs::metadata(path).map_err(|error| error.to_string())?;
    if !data.is_file() {
        return Err("it is not a file".into());
    }
    if data.len() > MAX_FILE {
        return Err("it is too large to edit here".into());
    }
    std::fs::read_to_string(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::InvalidData => "it is not text".into(),
        _ => error.to_string(),
    })
}

impl FileEditor {
    /// Fails if the file cannot be edited as text.
    pub fn open(
        folder: &std::path::Path,
        name: String,
        line: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, String> {
        let path = folder.join(&name);
        let saved = read(&path)?;
        let language = DiffFile::unchanged(name.clone(), "").language();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).language(language).line_number(true);
            state.set_value(saved.clone(), window, cx);
            state
        });
        let editor = cx.new(|cx| Self {
            name,
            path,
            saved,
            saving: None,
            problem: None,
            _events: cx.subscribe(&state, |this: &mut Self, _, event, cx| match event {
                InputEvent::Change => this.save_soon(cx),
                InputEvent::Blur => this.save(cx),
                _ => {}
            }),
            state,
        });
        editor.update(cx, |editor, cx| {
            editor.go_to_line(line, window, cx);
            // Also when the window closes.
            cx.on_release(|editor, cx| editor.save_at_end(cx)).detach();
        });
        Ok(editor)
    }

    pub fn go_to_line(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let position = Position::new(line.saturating_sub(1) as u32, 0);
        self.state.update(cx, |state, cx| state.set_cursor_position(position, window, cx));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.focus_handle(cx).focus(window, cx);
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.state.focus_handle(cx).contains_focused(window, cx)
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.save(cx));
        }));
    }

    /// Writes what the user has changed, unless the file has changed too.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        self.saving = None;
        let text = self.state.read(cx).value();
        if text == self.saved || matches!(self.problem, Some(Problem::Changed)) {
            return;
        }
        match read(&self.path) {
            Ok(now) if now == self.saved => self.write(cx),
            Ok(_) => self.problem = Some(Problem::Changed),
            Err(error) => self.problem = Some(Problem::Failed(error.into())),
        }
        cx.notify();
    }

    fn save_at_end(&self, cx: &App) {
        let text = self.state.read(cx).value();
        if text != self.saved && read(&self.path).is_ok_and(|now| now == self.saved) {
            let _ = std::fs::write(&self.path, &*text);
        }
    }

    fn write(&mut self, cx: &mut Context<Self>) {
        let text = self.state.read(cx).value().to_string();
        match std::fs::write(&self.path, &text) {
            Ok(()) => {
                self.saved = text;
                self.problem = None;
                cx.emit(EditorEvent::Saved);
            }
            Err(error) => self.problem = Some(Problem::Failed(error.to_string().into())),
        }
        cx.notify();
    }

    /// Shows what the file is now, unless the user has changed it as well.
    pub fn look_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(now) = read(&self.path) else { return };
        if now == self.saved {
            return;
        }
        if self.state.read(cx).value() == self.saved {
            self.load(now, window, cx);
        } else {
            self.problem = Some(Problem::Changed);
            cx.notify();
        }
    }

    fn load(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            let position = state.cursor_position();
            state.set_value(text.clone(), window, cx);
            state.set_cursor_position(position, window, cx);
        });
        self.saved = text;
        self.saving = None;
        self.problem = None;
        cx.notify();
    }

    fn problem(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let text = match self.problem.as_ref()? {
            Problem::Changed => "This file was changed by something else, and by you.".into(),
            Problem::Failed(error) => SharedString::from(format!("Not saved: {error}")),
        };
        let theirs = Button::new("theirs").label("Use the other version").small().outline();
        let mine = Button::new("mine").label("Keep mine").small().outline();
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(div().flex_1().min_w_0().child(text))
                .child(theirs.on_click(cx.listener(|this, _, window, cx| {
                    if let Ok(now) = read(&this.path) {
                        this.load(now, window, cx);
                    }
                })))
                .child(mine.on_click(cx.listener(|this, _, _, cx| this.write(cx)))),
        )
    }
}

impl Render for FileEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = cx.global::<TerminalFont>();
        let (family, size) = (font.family.clone(), px(font.size));
        let close = Button::new("close-file").label("✕").small().ghost();
        let close = close.on_click(|_, window, cx| {
            window.dispatch_action(Box::new(Run(Command::CloseSide)), cx);
        });
        v_flex()
            .key_context("FileEditor")
            .size_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .px_3()
                    .py_1()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .child(div().min_w_0().truncate().child(self.name.clone()))
                    .child(close),
            )
            .children(self.problem(cx))
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.state)
                        .h(relative(1.))
                        .bordered(false)
                        .font_family(family)
                        .text_size(size),
                ),
            )
    }
}

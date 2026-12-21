//! Stage 0 window: a view of the daemon's sessions, plus an editor and a diff.

extern crate gpui_kit as gpui;

mod daemon;
mod lsp;
mod terminal;

use std::{
    cell::Cell,
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
};

use anyhow::{Context as _, Result};
use daemon::Daemon;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffFile, DiffMode, DiffState},
    h_flex,
    input::{Editor, EditorState, InputEvent, Textarea, TextareaState},
    text::TextView,
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use proto::{Frame, FromDaemon, Item, Kind, SessionInfo, State, ToDaemon};

actions!(
    stage0,
    [
        ToggleEditor,
        ToggleDiff,
        NextNeedsYou,
        Save,
        SendTab,
        SendBackTab
    ]
);

#[derive(Clone, Copy, PartialEq)]
enum View {
    Agent,
    Editor,
    Diff,
}

struct Workspace {
    daemon: Daemon,
    project: PathBuf,
    file: PathBuf,
    sessions: Vec<SessionInfo>,
    selected: Option<u32>,
    frames: HashMap<u32, Frame>,
    transcripts: HashMap<u32, Vec<Item>>,
    view: View,
    status: String,
    terminal_focus: FocusHandle,
    /// Holds focus when no part of the content takes it, so shortcuts keep working.
    root_focus: FocusHandle,
    transcript_scroll: ScrollHandle,
    prompt: Entity<TextareaState>,
    editor: Entity<EditorState>,
    diff: Entity<DiffState>,
    /// The session and size last sent, so that drawing does not repeat it.
    sized: Rc<Cell<Option<(u32, u16, u16)>>>,
    server: Option<Rc<lsp::Server>>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    fn new(
        project: PathBuf,
        file: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Self> {
        let (daemon, messages) = Daemon::connect()?;
        daemon.send(ToDaemon::Watch);
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(message) = messages.recv().await {
                if this
                    .update_in(cx, |this, window, cx| this.receive(message, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let source = std::fs::read_to_string(&file)?;
        let language = file
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("text")
            .to_owned();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .default_value(source.clone())
        });
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(4)
                .placeholder("Prompt (Markdown). Ctrl+Enter sends.")
        });
        let diff = cx.new(|cx| DiffState::new([], cx).with_mode(DiffMode::Split));

        let mut status = String::new();
        let server = match lsp::Server::start("gopls", &project, &file, "go", source) {
            Ok((server, diagnostics)) => {
                let provider = Rc::new(lsp::Provider(server.clone()));
                editor.update(cx, |state, _| {
                    let lsp = state.lsp_mut();
                    lsp.hover_provider = Some(provider.clone());
                    lsp.definition_provider = Some(provider.clone());
                    lsp.completion_provider = Some(provider);
                });
                let editor = editor.downgrade();
                cx.spawn(async move |_, cx| {
                    while let Ok(list) = diagnostics.recv().await {
                        let _ = editor.update(cx, |state, cx| {
                            if let Some(set) = state.diagnostics_mut() {
                                set.clear();
                                set.extend(list);
                            }
                            cx.notify();
                        });
                    }
                })
                .detach();
                Some(server)
            }
            Err(error) => {
                status = format!("{error:#}");
                None
            }
        };

        let subscriptions = vec![
            cx.subscribe_in(
                &prompt,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter {
                        secondary: true, ..
                    } = event
                    {
                        this.send_prompt(window, cx);
                    }
                },
            ),
            cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
                if let (InputEvent::Change, Some(server)) = (event, &this.server) {
                    server.changed(&editor.read(cx).value());
                }
            }),
        ];

        let terminal_focus = cx.focus_handle();
        terminal_focus.focus(window, cx);
        Ok(Self {
            daemon,
            project,
            file,
            sessions: vec![],
            selected: None,
            frames: HashMap::new(),
            transcripts: HashMap::new(),
            view: View::Agent,
            status,
            terminal_focus,
            root_focus: cx.focus_handle(),
            transcript_scroll: ScrollHandle::new(),
            prompt,
            editor,
            diff,
            sized: Rc::default(),
            server,
            _subscriptions: subscriptions,
        })
    }

    fn receive(&mut self, message: FromDaemon, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            FromDaemon::Sessions(sessions) => {
                self.sessions = sessions;
                let gone = self
                    .selected
                    .is_none_or(|id| self.sessions.iter().all(|s| s.id != id));
                if gone {
                    self.selected = None;
                    if let Some(id) = self.sessions.first().map(|s| s.id) {
                        self.select(id, window, cx);
                    }
                }
            }
            FromDaemon::Created { id } => self.select(id, window, cx),
            FromDaemon::Frame { id, frame } => drop(self.frames.insert(id, frame)),
            FromDaemon::Transcript { id, items } => {
                self.transcripts.insert(id, items);
                self.transcript_scroll.scroll_to_bottom();
            }
            FromDaemon::Error(error) => self.status = error,
        }
        cx.notify();
    }

    fn select(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.view = View::Agent;
        self.sized.set(None);
        self.daemon.send(ToDaemon::Attach { id });
        self.focus_view(window, cx);
        cx.notify();
    }

    fn info(&self) -> Option<&SessionInfo> {
        self.sessions.iter().find(|s| Some(s.id) == self.selected)
    }

    fn focus_view(&self, window: &mut Window, cx: &mut Context<Self>) {
        let is_acp = self.info().is_some_and(|s| s.kind == Kind::Acp);
        match self.view {
            View::Agent if is_acp => self.prompt.focus_handle(cx).focus(window, cx),
            View::Agent => self.terminal_focus.focus(window, cx),
            View::Editor => self.editor.focus_handle(cx).focus(window, cx),
            View::Diff => self.root_focus.focus(window, cx),
        }
    }

    fn show(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.view = if self.view == view { View::Agent } else { view };
        if self.view == View::Diff {
            self.refresh_diff(cx);
        }
        self.focus_view(window, cx);
        cx.notify();
    }

    fn refresh_diff(&mut self, cx: &mut Context<Self>) {
        let git = |args: &[&str]| -> Result<String> {
            let output = Command::new("git")
                .arg("-C")
                .arg(&self.project)
                .args(args)
                .output();
            Ok(String::from_utf8_lossy(&output.context("could not run git")?.stdout).into_owned())
        };
        let files = (|| {
            let mut patch = git(&["diff", "HEAD"])?;
            // "git diff" leaves out files that were never added.
            for path in
                git(&["ls-files", "-z", "--others", "--exclude-standard"])?.split_terminator('\0')
            {
                patch += &git(&["diff", "--no-index", "--", "/dev/null", path])?;
            }
            Ok::<_, anyhow::Error>(DiffFile::parse(&patch)?)
        })();
        match files {
            Ok(files) => self.diff.update(cx, |state, cx| state.set_files(files, cx)),
            Err(error) => self.status = format!("{error:#}"),
        }
    }

    fn save(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value();
        self.status = match std::fs::write(&self.file, text.as_str()) {
            Ok(()) => format!("Saved {}", self.file.display()),
            Err(error) => error.to_string(),
        };
        cx.notify();
    }

    fn send_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.prompt.read(cx).value().trim().to_owned();
        let Some(id) = self.selected.filter(|_| !text.is_empty()) else {
            return;
        };
        self.daemon.send(ToDaemon::Prompt { id, text });
        self.prompt
            .update(cx, |state, cx| state.set_value("", window, cx));
    }

    fn next_needs_you(&mut self, _: &NextNeedsYou, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = || {
            self.sessions
                .iter()
                .filter(|s| s.state == State::NeedsYou)
                .map(|s| s.id)
        };
        let after = waiting().find(|id| Some(*id) > self.selected);
        if let Some(id) = after.or_else(|| waiting().next()) {
            self.select(id, window, cx);
        }
    }

    fn input(&self, data: String) {
        if let Some(id) = self.selected {
            self.daemon.send(ToDaemon::Input { id, data });
        }
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let frame = self.selected.and_then(|id| self.frames.get(&id));
        let m = key.modifiers;
        if m.control && m.shift && key.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                let wrap = frame.is_some_and(|f| f.bracketed_paste);
                self.input(if wrap {
                    format!("\x1b[200~{text}\x1b[201~")
                } else {
                    text
                });
            }
        } else if let Some(bytes) = terminal::key_bytes(key, frame.is_some_and(|f| f.app_cursor)) {
            self.input(bytes);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn new_session(&self, message: ToDaemon) {
        self.daemon.send(message);
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cwd = self.project.display().to_string();
        let needs = self
            .sessions
            .iter()
            .filter(|s| s.state == State::NeedsYou)
            .count();
        let mut list = v_flex().id("sessions").flex_1().overflow_y_scroll().gap_1();
        let mut project = None;
        let mut sorted: Vec<_> = self.sessions.iter().collect();
        sorted.sort_by(|a, b| (&a.cwd, a.id).cmp(&(&b.cwd, b.id)));
        for session in sorted {
            if project != Some(&session.cwd) {
                project = Some(&session.cwd);
                let name = Path::new(&session.cwd).file_name().unwrap_or_default();
                list = list.child(
                    div()
                        .pt_2()
                        .px_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(name.to_string_lossy().to_uppercase()),
                );
            }
            let id = session.id;
            let color = state_color(session.state, cx);
            list = list.child(
                v_flex()
                    .id(("session", id as usize))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(self.selected == Some(id), |e| e.bg(cx.theme().accent))
                    .on_click(cx.listener(move |this, _, window, cx| this.select(id, window, cx)))
                    .child(div().text_sm().truncate().child(session.title.clone()))
                    .child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(color)
                            .child(div().size_2().rounded_full().bg(color))
                            .child(session.state.label()),
                    ),
            );
        }
        let button = |id: &'static str, label: &'static str, message: ToDaemon| {
            Button::new(id)
                .label(label)
                .small()
                .outline()
                .on_click(cx.listener(move |this, _, _, _| this.new_session(message.clone())))
        };
        let terminal = |command: String| ToDaemon::NewTerminal {
            command: vec![command],
            cwd: cwd.clone(),
            cols: 100,
            rows: 30,
        };
        let shell = std::env::var("SHELL").unwrap_or("bash".into());
        let acp = ["npx", "-y", "@agentclientprotocol/claude-agent-acp@0.119.0"];
        let acp = ToDaemon::NewAcp {
            command: acp.map(String::from).to_vec(),
            cwd: cwd.clone(),
        };
        v_flex()
            .w(px(250.))
            .h_full()
            .flex_none()
            .p_2()
            .gap_2()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(div().font_weight(FontWeight::BOLD).child("Mustercode"))
            .child(
                div()
                    .text_sm()
                    .text_color(if needs > 0 {
                        state_color(State::NeedsYou, cx)
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(format!("{needs} need you")),
            )
            .child(list)
            .child(
                h_flex()
                    .gap_1()
                    .child(button("new-claude", "Claude", terminal("claude".into())))
                    .child(button("new-acp", "Claude ACP", acp))
                    .child(button("new-shell", "Shell", terminal(shell))),
            )
    }

    fn agent_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(info) = self.info() else {
            return div()
                .p_4()
                .child("Start an agent from the sidebar.")
                .into_any_element();
        };
        match info.kind {
            Kind::Terminal => self.terminal_view(info.id, window, cx).into_any_element(),
            Kind::Acp => self.acp_view(info.id, cx).into_any_element(),
        }
    }

    fn terminal_view(&self, id: u32, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sized, daemon) = (self.sized.clone(), self.daemon.clone());
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.terminal_focus)
            .size_full()
            .p_2()
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(|this, _: &SendTab, _, _| this.input("\t".into())))
            .on_action(cx.listener(|this, _: &SendBackTab, _, _| this.input("\x1b[Z".into())))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.terminal_focus.focus(window, cx)),
            )
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, window, _| {
                let height = terminal::cell_size(window).height;
                let lines = (event.delta.pixel_delta(height).y / height).round() as i32;
                if lines != 0 {
                    this.daemon.send(ToDaemon::Scroll { id, delta: lines });
                }
            }))
            .child(terminal::terminal(
                self.frames.get(&id).cloned(),
                cx.theme().foreground,
                cx.theme().background,
                self.terminal_focus.is_focused(window),
                move |cols, rows, _| {
                    if sized.get() != Some((id, cols, rows)) {
                        sized.set(Some((id, cols, rows)));
                        daemon.send(ToDaemon::Resize { id, cols, rows });
                    }
                },
            ))
    }

    fn acp_view(&self, id: u32, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex()
            .id("transcript")
            .track_scroll(&self.transcript_scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3();
        for (index, item) in self.transcripts.get(&id).into_iter().flatten().enumerate() {
            list = list.child(match item {
                Item::User(text) => div()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().accent)
                    .child(TextView::markdown(("user", index), text.clone())),
                Item::Agent(text) => {
                    div().child(TextView::markdown(("agent", index), text.clone()))
                }
                Item::Thought(text) => div().text_sm().text_color(muted).child(text.clone()),
                Item::Note(text) => div().text_color(cx.theme().danger).child(text.clone()),
                Item::Tool { title, status, .. } => div()
                    .text_sm()
                    .text_color(muted)
                    .child(format!("{title} ({status})")),
                Item::Permission {
                    request,
                    title,
                    options,
                    chosen,
                } => {
                    let request = *request;
                    v_flex()
                        .p_3()
                        .gap_2()
                        .rounded_md()
                        .border_1()
                        .border_color(state_color(State::NeedsYou, cx))
                        .child(format!("Allow: {title}"))
                        .child(h_flex().gap_2().children(options.iter().enumerate().map(
                            |(n, (option, name))| {
                                let picked = chosen.as_ref() == Some(option);
                                let option = option.clone();
                                Button::new(("option", request as usize * 10 + n))
                                    .label(name.clone())
                                    .small()
                                    .outline()
                                    .selected(picked)
                                    .disabled(chosen.is_some())
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        let option = option.clone();
                                        this.daemon.send(ToDaemon::Permit {
                                            id,
                                            request,
                                            option,
                                        });
                                    }))
                            },
                        )))
                }
            });
        }
        v_flex().size_full().child(list).child(
            v_flex()
                .p_2()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(Textarea::new(&self.prompt))
                .child(
                    h_flex().justify_end().child(
                        Button::new("send")
                            .label("Send")
                            .primary()
                            .small()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.send_prompt(window, cx)),
                            ),
                    ),
                ),
        )
    }
}

fn state_color(state: State, cx: &App) -> Hsla {
    match state {
        State::Working => cx.theme().info,
        State::NeedsYou => cx.theme().warning,
        State::Done => cx.theme().success,
        _ => cx.theme().muted_foreground,
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, label: &'static str, view: View| {
            Button::new(id)
                .label(label)
                .small()
                .ghost()
                .selected(self.view == view)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.view != view {
                        this.show(view, window, cx)
                    }
                }))
        };
        let tabs = h_flex()
            .p_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(tab("tab-agent", "Agent", View::Agent))
            .child(tab("tab-editor", "Editor  Ctrl+Alt+E", View::Editor))
            .child(tab("tab-diff", "Diff  Ctrl+Alt+D", View::Diff))
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.status.clone()),
            );
        let content = match self.view {
            View::Agent => self.agent_view(window, cx),
            View::Editor => Editor::new(&self.editor)
                .bordered(false)
                .h(relative(1.))
                .font_family("JetBrainsMono Nerd Font")
                .into_any_element(),
            View::Diff => Diff::new(&self.diff).into_any_element(),
        };
        h_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.root_focus)
            .size_full()
            .items_start()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &ToggleEditor, w, cx| this.show(View::Editor, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleDiff, w, cx| this.show(View::Diff, w, cx)))
            .on_action(cx.listener(Self::next_needs_you))
            .on_action(cx.listener(Self::save))
            .child(self.sidebar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(tabs)
                    .child(div().flex_1().min_h_0().child(content)),
            )
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: stage0-ui <project> <file>";
    let project = PathBuf::from(args.next().context(usage)?).canonicalize()?;
    let file = PathBuf::from(args.next().context(usage)?).canonicalize()?;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-alt-e", ToggleEditor, Some("Workspace")),
                KeyBinding::new("ctrl-alt-d", ToggleDiff, Some("Workspace")),
                KeyBinding::new("ctrl-alt-n", NextNeedsYou, Some("Workspace")),
                KeyBinding::new("ctrl-s", Save, Some("Workspace")),
                KeyBinding::new("tab", SendTab, Some("Terminal")),
                KeyBinding::new("shift-tab", SendBackTab, Some("Terminal")),
            ]);
            let options = WindowOptions {
                app_id: Some("mustercode-stage0".into()),
                titlebar: Some(TitlebarOptions {
                    title: Some("Mustercode".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| match Workspace::new(project, file, window, cx) {
                    Ok(workspace) => workspace,
                    Err(error) => {
                        eprintln!("{error:#}");
                        std::process::exit(1)
                    }
                })
            })
            .detach_and_log_err(cx);
        });
    Ok(())
}

//! One session on the screen: a terminal or a conversation, and the place to
//! write prompts. It exists only while it is shown.

use std::{cell::Cell, ops::Range, path::PathBuf, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{InputEvent, Textarea, TextareaState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{
    Content, Item, Kind, Outcome, PastPrompt, Request, Response, Screen, SessionId, SessionInfo,
    State, TerminalSize, Transcript,
};

use crate::{
    commands::{Command, Run, Tab, key_text},
    keys,
    link::Link,
    model::{is_agent, session_program},
    page::markdown,
    terminal::{self, Grid, Selection, Shown},
    theme::state_color,
};

/// How long to wait for more typing before a draft is sent to the daemon.
const DRAFT_DELAY: Duration = Duration::from_millis(400);
const REMEMBERED_PROMPTS: usize = 50;

pub enum PaneEvent {
    /// The user went to it.
    Focused,
}

pub struct Pane {
    pub info: SessionInfo,
    project: PathBuf,
    link: Rc<Link>,
    /// Around the terminal and the composer.
    focus: FocusHandle,
    terminal_focus: FocusHandle,

    screen: Rc<Screen>,
    grid: Rc<Cell<Grid>>,
    sent_size: Rc<Cell<Option<TerminalSize>>>,
    selection: Option<Selection>,
    /// Where the left button went down, while it is held.
    pressed_at: Option<(usize, u16)>,
    /// Scrolling that was too little for a line.
    scrolled: Pixels,
    /// Text that an input method is still composing.
    marked: Option<String>,

    items: Vec<Item>,
    list: ListState,

    composer: Entity<TextareaState>,
    writing: bool,
    saving: Option<Task<()>>,
    /// Earlier prompts of the project, and which one the composer shows.
    earlier: Vec<PastPrompt>,
    recalled: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaneEvent> for Pane {}

impl Pane {
    pub fn new(
        info: SessionInfo,
        project: PathBuf,
        link: Rc<Link>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let id = info.id;
        link.send(Request::Attach { session: id });
        let composer = cx.new(|cx| {
            let hint = "Write a prompt in Markdown";
            TextareaState::new(window, cx).auto_grow(2, 12).placeholder(hint)
        });
        let focus = cx.focus_handle();
        let subscriptions = vec![
            cx.subscribe_in(&composer, window, Self::on_composer),
            cx.on_focus_in(&focus, window, |_, _, cx| cx.emit(PaneEvent::Focused)),
        ];
        let this = cx.weak_entity();
        link.ask(Request::Draft { session: id }, move |answer, window, cx| {
            let Response::Text(draft) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                if !draft.is_empty() && this.composer.read(cx).value().is_empty() {
                    this.set_prompt(draft, window, cx);
                    this.writing = true;
                    cx.notify();
                }
            });
        });
        let list = ListState::new(0, ListAlignment::Bottom, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            writing: info.kind == Kind::Acp,
            info,
            project,
            link,
            terminal_focus: cx.focus_handle(),
            focus,
            screen: Rc::default(),
            grid: Rc::default(),
            sent_size: Rc::default(),
            selection: None,
            pressed_at: None,
            scrolled: px(0.),
            marked: None,
            items: vec![],
            list,
            composer,
            saving: None,
            earlier: vec![],
            recalled: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn id(&self) -> SessionId {
        self.info.id
    }

    pub fn set_info(&mut self, info: &SessionInfo, cx: &mut Context<Self>) {
        if self.info != *info {
            if self.info.state == State::Exited {
                // It may have been started again, with a size of its own.
                self.sent_size.set(None);
            }
            self.info = info.clone();
            cx.notify();
        }
    }

    pub fn show(&mut self, content: Content, cx: &mut Context<Self>) {
        match content {
            Content::Frame(frame) => Rc::make_mut(&mut self.screen).update(frame),
            Content::Transcript(Transcript { len, changes }) => {
                let before = self.items.len();
                if len < before {
                    self.items.truncate(len);
                    self.list.splice(len..before, 0);
                }
                for (index, item) in changes {
                    match self.items.get_mut(index) {
                        Some(old) => {
                            *old = item;
                            self.list.remeasure_items(index..index + 1);
                        }
                        None => {
                            self.items.push(item);
                            self.list.splice(self.items.len() - 1..self.items.len() - 1, 1);
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    /// Call this before dropping it.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.save_draft(cx);
        self.link.send(Request::Detach { session: self.id() });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.writing {
            self.composer.focus_handle(cx).focus(window, cx);
        } else {
            self.terminal_focus.focus(window, cx);
        }
    }

    // Prompts

    /// Shows the composer and goes to it, or back to the terminal from it.
    pub fn write_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_terminal = self.info.kind == Kind::Terminal;
        self.writing = !(is_terminal && self.writing && !self.terminal_focus.is_focused(window));
        self.focus(window, cx);
        cx.notify();
    }

    pub fn use_prompt(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_prompt(text, window, cx);
        self.writing = true;
        self.draft_changed(cx);
        self.focus(window, cx);
        cx.notify();
    }

    /// Adds to what the user has written, which must not be lost.
    pub fn add_prompt(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.composer.read(cx).value().trim_end().to_owned();
        let text = if old.is_empty() { text } else { format!("{old}\n\n{text}") };
        self.use_prompt(text, window, cx);
    }

    fn set_prompt(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.set_value(text, window, cx));
    }

    fn on_composer(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { secondary: true, .. } => self.send_prompt(window, cx),
            InputEvent::Change => {
                self.recalled = None;
                self.draft_changed(cx);
            }
            _ => {}
        }
    }

    fn draft_changed(&mut self, cx: &mut Context<Self>) {
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_DELAY).await;
            let _ = this.update(cx, |this, cx| this.save_draft(cx));
        }));
    }

    fn save_draft(&mut self, cx: &mut Context<Self>) {
        if self.saving.take().is_some() {
            let text = self.composer.read(cx).value().to_string();
            self.link.send(Request::SetDraft { session: self.id(), text });
        }
    }

    fn send_prompt(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        // Otherwise the draft could reach the daemon after the prompt.
        self.save_draft(cx);
        let request = Request::Prompt { session: self.id(), text: text.clone() };
        let this = cx.weak_entity();
        // It stays in the composer if the daemon does not accept it.
        self.link.ask(request, move |_, window, cx| {
            let _ = this.update(cx, |this, cx| {
                if this.composer.read(cx).value().trim() == text {
                    this.set_prompt(String::new(), window, cx);
                    this.saving = None;
                }
                this.recalled = None;
                this.earlier.clear();
                this.list.scroll_to_end();
                cx.notify();
            });
        });
    }

    /// Puts the prompt before or after the shown one in the composer.
    fn recall(&mut self, older: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.earlier.is_empty() {
            let this = cx.weak_entity();
            let request = Request::Prompts {
                project: Some(self.project.clone()),
                contains: String::new(),
                limit: REMEMBERED_PROMPTS,
            };
            self.link.ask(request, move |answer, window, cx| {
                let Response::Prompts(prompts) = answer else { return };
                let _ = this.update(cx, |this, cx| {
                    this.earlier = prompts;
                    if !this.earlier.is_empty() {
                        this.recall(older, window, cx);
                    }
                });
            });
            return;
        }
        let next = match (self.recalled, older) {
            (None, true) => Some(0),
            (Some(index), true) => Some((index + 1).min(self.earlier.len() - 1)),
            (Some(0) | None, false) => None,
            (Some(index), false) => Some(index - 1),
        };
        // Do not replace something the user has written.
        if self.recalled.is_none() && (next.is_none() || !self.composer.read(cx).value().is_empty())
        {
            return;
        }
        let text = next.map_or(String::new(), |index| self.earlier[index].text.clone());
        self.set_prompt(text, window, cx);
        self.recalled = next;
        self.draft_changed(cx);
        cx.notify();
    }

    // Terminal

    fn input(&mut self, data: String, cx: &mut Context<Self>) {
        if self.info.state == State::Exited {
            return;
        }
        self.link.send(Request::Input { session: self.id(), data });
        if self.selection.take().is_some() {
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        if let Some(bytes) = keys::bytes(&event.keystroke, self.screen.frame.app_cursor) {
            self.input(bytes, cx);
            cx.stop_propagation();
        }
    }

    pub fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn selected_text(&self) -> Option<String> {
        let text = self.selection?.text(&self.screen);
        Some(text).filter(|text| !text.is_empty())
    }

    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
        if self.terminal_focus.is_focused(window) {
            self.paste_text(&text, cx);
        } else if self.writing {
            self.composer.update(cx, |composer, cx| composer.insert(text, window, cx));
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        // An end marker inside the text would make the rest look typed.
        let text = text.replace('\x1b', "").replace("\r\n", "\n").replace('\n', "\r");
        let wrap = self.screen.frame.bracketed_paste;
        self.input(if wrap { format!("\x1b[200~{text}\x1b[201~") } else { text }, cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_focus.focus(window, cx);
        let (col, row) = self.grid.get().cell_at(event.position);
        self.selection = match event.click_count {
            2 => Some(Selection::word(&self.screen, row, col)),
            3 => Some(Selection::line(&self.screen, row)),
            _ => None,
        };
        let row = terminal::top(&self.screen) + row;
        self.pressed_at = self.selection.is_none().then_some((row, col));
        self.remember_selection(cx);
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.pressed_at.filter(|_| event.pressed_button.is_some()) else {
            return;
        };
        let (col, row) = self.grid.get().cell_at(event.position);
        let end = (terminal::top(&self.screen) + row, col);
        let selection =
            (self.selection.is_some() || end != start).then_some(Selection { start, end });
        if self.selection != selection {
            self.selection = selection;
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.pressed_at.take().is_some() {
            self.remember_selection(cx);
        }
    }

    /// On Linux, selected text can be pasted with the middle button.
    fn remember_selection(&self, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(text) = self.selected_text() {
            cx.write_to_primary(ClipboardItem::new_string(text));
        }
        let _ = cx;
    }

    fn on_middle_click(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_focus.focus(window, cx);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, _: &mut Context<Self>) {
        let height = self.grid.get().cell.height;
        if height <= px(0.) {
            return;
        }
        self.scrolled += event.delta.pixel_delta(height).y;
        let lines = (self.scrolled / height).trunc();
        if lines != 0. {
            self.scrolled -= height * lines;
            self.link.send(Request::Scroll { session: self.id(), lines: lines as i32 });
        }
    }

    fn terminal(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = Shown {
            screen: self.screen.clone(),
            selection: self.selection,
            focused: self.terminal_focus.is_focused(window) && window.is_window_active(),
            composing: self.marked.clone().map(Into::into),
        };
        let (link, sent, id) = (self.link.clone(), self.sent_size.clone(), self.id());
        let ended = self.info.state == State::Exited;
        let on_layout = move |grid: Grid, _: &mut Window, _: &mut App| {
            let size = TerminalSize { cols: grid.cols, rows: grid.rows };
            if !ended && sent.replace(Some(size)) != Some(size) {
                link.send(Request::Resize { session: id, size });
            }
        };
        let (focus, this) = (self.terminal_focus.clone(), cx.entity());
        let on_paint = move |bounds, window: &mut Window, cx: &mut App| {
            window.handle_input(&focus, ElementInputHandler::new(bounds, this), cx);
        };
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.terminal_focus)
            .flex_1()
            .min_h_0()
            .w_full()
            .p_2()
            .cursor_text()
            .on_key_down(cx.listener(Self::on_key))
            .on_action(cx.listener(|this, tab: &Tab, _, cx| {
                this.input(if tab.back { "\x1b[Z" } else { "\t" }.into(), cx);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_click))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(terminal::terminal(shown, self.grid.clone(), on_layout, on_paint))
    }

    // Conversation

    fn item(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        // Markdown from an agent. Nothing in it can load from the network,
        // because the window has no way to do so.
        let text = |text: &String| markdown(("text", index), text.clone());
        let content = match self.items.get(index) {
            None => div().into_any_element(),
            Some(Item::User(prompt)) => {
                div().p_3().rounded_md().bg(theme.secondary).child(text(prompt)).into_any_element()
            }
            Some(Item::Agent(answer)) => text(answer).into_any_element(),
            Some(Item::Thought(thought)) => {
                div().text_sm().italic().text_color(muted).child(thought.clone()).into_any_element()
            }
            Some(Item::Note(note)) => {
                div().text_sm().text_color(theme.warning).child(note.clone()).into_any_element()
            }
            Some(Item::Tool { title, status, .. }) => h_flex()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(div().min_w_0().truncate().child(title.clone()))
                .child(div().flex_none().child(format!("({status})")))
                .into_any_element(),
            Some(Item::Permission { request, title, options, outcome }) => {
                let (id, request) = (self.id(), *request);
                let link = self.link.clone();
                let buttons = options.iter().enumerate().map(|(number, option)| {
                    let chosen = matches!(outcome, Outcome::Chosen(chosen) if *chosen == option.id);
                    let (link, answer) = (link.clone(), option.id.clone());
                    Button::new(("option", number))
                        .label(option.name.clone())
                        .small()
                        .outline()
                        .selected(chosen)
                        .disabled(*outcome != Outcome::Waiting)
                        .on_click(move |_, _, _| {
                            let option = answer.clone();
                            link.send(Request::Answer { session: id, request, option });
                        })
                });
                v_flex()
                    .id(("permission", index))
                    .p_3()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(state_color(State::NeedsYou, cx))
                    .child(title.clone())
                    .child(h_flex().flex_wrap().gap_2().children(buttons))
                    .into_any_element()
            }
        };
        div().px_4().py_2().child(content).into_any_element()
    }

    fn composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let send = if cfg!(target_os = "macos") { "Send  ⌘⏎" } else { "Send  Ctrl+Enter" };
        let hint = |command, text: &str| match key_text(command) {
            Some(keys) => format!("{keys} {text}"),
            None => text.to_owned(),
        };
        let hints = [
            "Alt+Up and Alt+Down for earlier prompts".to_owned(),
            hint(Command::PromptHistory, "to search them"),
        ];
        v_flex()
            .key_context("Composer")
            .flex_none()
            .w_full()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let only_alt = key.modifiers.alt && key.modifiers.number_of_modifiers() == 1;
                let older = match key.key.as_str() {
                    "up" if only_alt => true,
                    "down" if only_alt => false,
                    _ => return,
                };
                this.recall(older, window, cx);
                cx.stop_propagation();
            }))
            .child(Textarea::new(&self.composer).aria_label("Prompt"))
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(hints.join(" · ")),
                    )
                    .child(
                        Button::new("send").label(send).primary().small().on_click(
                            cx.listener(|this, _, window, cx| this.send_prompt(window, cx)),
                        ),
                    ),
            )
    }

    fn ended(&self, cx: &App) -> impl IntoElement {
        let program = session_program(&self.info);
        let text = match self.info.exit_code {
            Some(code) if code != 0 => format!("{program} ended with error {code}"),
            _ => format!("{program} has ended"),
        };
        h_flex()
            .flex_none()
            .w_full()
            .px_3()
            .py_2()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(text)
            .child(Button::new("restart").label("Start again").small().outline().on_click(
                |_, window, cx| {
                    window.dispatch_action(Box::new(Run(Command::RestartSession)), cx);
                },
            ))
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_terminal = self.info.kind == Kind::Terminal;
        let ended = self.info.state == State::Exited;
        let note = self.info.note.clone();
        v_flex()
            .id("pane")
            .track_focus(&self.focus)
            .size_full()
            .min_w_0()
            .bg(cx.theme().background)
            .when(is_terminal, |pane| pane.child(self.terminal(window, cx)))
            .when(!is_terminal, |pane| {
                let items = list(self.list.clone(), cx.processor(Self::item));
                pane.child(items.flex_1().min_h_0().w_full())
            })
            .children(note.map(|note| {
                let color = cx.theme().muted_foreground;
                div().flex_none().px_3().py_1().text_sm().text_color(color).child(note)
            }))
            .when(ended, |pane| pane.child(self.ended(cx)))
            .when(!ended && self.writing && is_agent(&self.info), |pane| {
                pane.child(self.composer(cx))
            })
    }
}

/// Text from the keyboard and from input methods.
impl EntityInputHandler for Pane {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        // An empty selection, which says that text can be entered here.
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|text| 0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        if !text.is_empty() {
            self.input(text.to_owned(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = Some(text.to_owned()).filter(|text| !text.is_empty());
        cx.notify();
    }

    /// Where to show the input method's suggestions.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (col, row) = self.screen.frame.cursor?;
        Some(self.grid.get().cell_bounds(col, row))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

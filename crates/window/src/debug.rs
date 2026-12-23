//! The program that runs under a debugger: its calls, its values and what it
//! writes. The daemon owns it, so this only shows it.

use std::{cell::RefCell, collections::HashMap, ops::Range, path::PathBuf, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{LineDecoration, LineDecorationProvider, Position},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{
    DebugState, DebugStep, Debugging, Request, Response, StackFrame, TaskId,
};
use serde_json::{Value, json};

use crate::{
    commands::{Command, Run},
    link::Link,
    picker::{Choice, Picker},
    settings::TerminalFont,
    workspace::{Side, Workspace},
};

pub const BREAKPOINT: &str = "icons/breakpoint.svg";
pub const STOPPED: &str = "icons/stopped.svg";

/// The icons of the window library, and two of our own.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let shape = match path {
            BREAKPOINT => "<circle cx='12' cy='12' r='8'/>",
            STOPPED => "<path d='M3 7h9V3l10 9-10 9v-4H3z'/>",
            _ => return gpui_kit::assets::Assets.load(path),
        };
        let open = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='#000'>";
        Ok(Some(format!("{open}{shape}</svg>").into_bytes().into()))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

/// What the editor shows next to the lines, which it counts from 0.
#[derive(Default, PartialEq)]
pub struct Marks {
    pub breakpoints: Vec<usize>,
    /// Where the program stands still.
    pub stopped: Option<usize>,
}

impl Marks {
    /// Moves the marks with their lines when lines are added or removed.
    pub fn moved(&mut self, start: usize, old_end: usize, new_end: usize) {
        let place = |row: &mut usize| {
            if *row >= old_end && *row > start {
                *row = *row + new_end - old_end;
            } else if *row > start {
                *row = start;
            }
        };
        self.breakpoints.iter_mut().for_each(place);
        self.breakpoints.dedup();
        self.stopped.iter_mut().for_each(place);
    }
}

#[derive(Clone)]
pub struct Shown(pub Rc<RefCell<Marks>>);

impl LineDecorationProvider for Shown {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let marks = self.0.borrow();
        let theme = cx.theme();
        let point =
            |row: &usize| LineDecoration::new(*row).with_gutter_icon(BREAKPOINT, theme.danger);
        let points = marks.breakpoints.iter().filter(|row| Some(**row) != marks.stopped).map(point);
        let stopped = marks.stopped.iter().map(|row| {
            LineDecoration::new(*row)
                .with_background(theme.warning.opacity(0.18))
                .with_gutter_icon(STOPPED, theme.warning)
        });
        points.chain(stopped).filter(|mark| rows.contains(&mark.row())).collect()
    }

    fn has_gutter_icons(&self) -> bool {
        let marks = self.0.borrow();
        !marks.breakpoints.is_empty() || marks.stopped.is_some()
    }
}

/// A value, or something with values in it.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    name: String,
    value: String,
    /// To ask for what is in it. 0 if there is nothing.
    reference: u64,
    depth: usize,
    open: bool,
}

fn rows(answer: &Value, depth: usize) -> Vec<Row> {
    let text = |value: &Value| {
        let text = value.as_str().unwrap_or_default();
        text.lines().next().unwrap_or_default().chars().take(400).collect::<String>()
    };
    let row = |found: &Value| Row {
        name: text(&found["name"]),
        value: text(&found["value"]),
        reference: found["variablesReference"].as_u64().unwrap_or_default(),
        depth,
        open: false,
    };
    answer["variables"].as_array().into_iter().flatten().take(MOST_VALUES).map(row).collect()
}

const MOST_VALUES: usize = 500;
/// The end of the output that is kept here, in lines.
const MOST_LINES: usize = 5000;

/// Splits text into lines. The last one can still grow.
#[derive(Default)]
struct Lines {
    all: Vec<SharedString>,
    /// Without its end, it is the last of `all`.
    unfinished: String,
}

impl Lines {
    fn add(&mut self, text: &str) {
        if !self.unfinished.is_empty() {
            self.all.pop();
        }
        let text = std::mem::take(&mut self.unfinished) + text;
        let mut lines: Vec<_> = text.split('\n').collect();
        let last = lines.pop().unwrap_or_default();
        self.all.extend(lines.into_iter().map(|line| plain(line).into()));
        if !last.is_empty() {
            self.unfinished = last.to_owned();
            self.all.push(plain(last).into());
        }
        // Not each time, because it moves all of the rest.
        if self.all.len() > MOST_LINES * 2 {
            self.all.drain(..self.all.len() - MOST_LINES);
        }
    }
}

/// Leaves out colours and other commands to a terminal.
fn plain(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut letters = line.chars();
    while let Some(letter) = letters.next() {
        match letter {
            '\x1b' => {
                if letters.next() == Some('[') {
                    letters.by_ref().find(|c| ('@'..='~').contains(c));
                }
            }
            '\t' => plain += "    ",
            letter if letter.is_control() => {}
            letter => plain.push(letter),
        }
    }
    plain
}

/// Splits what the user typed into arguments, with quotes around spaces.
pub fn arguments(typed: &str) -> Vec<String> {
    let mut all = Vec::new();
    let mut now: Option<String> = None;
    let mut quote = None;
    for letter in typed.chars() {
        match (letter, quote) {
            (letter, Some(open)) if letter == open => quote = None,
            (letter, Some(_)) => now.get_or_insert_default().push(letter),
            ('"' | '\'', None) => {
                quote = Some(letter);
                now.get_or_insert_default();
            }
            (letter, None) if letter.is_whitespace() => all.extend(now.take()),
            (letter, None) => now.get_or_insert_default().push(letter),
        }
    }
    all.extend(now);
    all
}

pub struct Debugger {
    pub info: Debugging,
    link: Rc<Link>,
    /// Which of the calls the values belong to.
    frame: usize,
    values: Vec<Row>,
    lines: Lines,
    read: u64,
    reading: bool,
    scroll: UniformListScrollHandle,
    pub focus: FocusHandle,
}

impl Debugger {
    pub fn new(
        info: Debugging,
        link: Rc<Link>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            info,
            link,
            frame: 0,
            values: vec![],
            lines: Lines::default(),
            read: 0,
            reading: false,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        };
        this.look(window, cx);
        this
    }

    /// Takes over the newest state. Returns whether the program has stopped
    /// somewhere since the last one.
    pub fn set(&mut self, info: Debugging, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.info == info {
            return false;
        }
        let changed = self.info.state != info.state;
        // Started again.
        if info.written < self.read || (changed && info.state == DebugState::Starting) {
            self.lines = Lines::default();
            self.read = 0;
        }
        self.info = info;
        if changed {
            self.frame = 0;
        }
        self.look(window, cx);
        cx.notify();
        changed && matches!(self.info.state, DebugState::Stopped { .. })
    }

    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read_output(window, cx);
        self.read_values(window, cx);
    }

    fn read_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading || self.info.written <= self.read {
            return;
        }
        self.reading = true;
        let answer =
            self.link.quiet(Request::DebugOutput { task: self.info.task, from: self.read });
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reading = false;
                if let Ok(Ok(Response::DebugOutput { text, end })) = answer {
                    this.lines.add(&text);
                    this.read = end;
                    let last = this.lines.all.len().saturating_sub(1);
                    this.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
                    // More can have come in the meantime.
                    this.read_output(window, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn frames(&self) -> &[StackFrame] {
        match &self.info.state {
            DebugState::Stopped { frames, .. } => frames,
            _ => &[],
        }
    }

    /// The call that is looked at, or the innermost one with a source.
    pub fn place(&self) -> Option<(PathBuf, Position)> {
        let frame = self.frames().iter().skip(self.frame).find(|frame| frame.file.is_some())?;
        Some((frame.file.clone()?, Position::new(frame.line.saturating_sub(1), 0)))
    }

    pub fn choose(&mut self, frame: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.frame = frame;
        self.read_values(window, cx);
        cx.notify();
    }

    fn ask(&self, method: &str, params: Value) -> impl Future<Output = Option<Value>> + use<> {
        let (task, method) = (self.info.task, method.to_owned());
        let answer = self.link.quiet(Request::AskDebugger { task, method, params });
        async move {
            match answer.recv().await {
                Ok(Ok(Response::Answer(answer))) => Some(answer),
                _ => None,
            }
        }
    }

    fn read_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.values.clear();
        let Some(frame) = self.frames().get(self.frame).map(|frame| frame.id) else { return };
        let scopes = self.ask("scopes", json!({ "frameId": frame }));
        cx.spawn_in(window, async move |this, cx| {
            let scopes = scopes.await.unwrap_or_default();
            // The others, such as all globals, can take long.
            let cheap = scopes["scopes"].as_array().into_iter().flatten();
            let Some(scope) = cheap.into_iter().find(|scope| scope["expensive"] != true) else {
                return;
            };
            let params = json!({ "variablesReference": scope["variablesReference"] });
            let Ok(answer) = this.update(cx, |this, _| this.ask("variables", params)) else {
                return;
            };
            let answer = answer.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                // The program can have gone on.
                if this.frames().get(this.frame).is_some_and(|now| now.id == frame) {
                    this.values = rows(&answer, 0);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens or closes a value that has others in it.
    fn toggle(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.values.get_mut(at) else { return };
        row.open = !row.open;
        let row = row.clone();
        if !row.open {
            let inside = self.values[at + 1..].iter().take_while(|other| other.depth > row.depth);
            let end = at + 1 + inside.count();
            self.values.drain(at + 1..end);
            return cx.notify();
        }
        let answer = self.ask("variables", json!({ "variablesReference": row.reference }));
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                // It can be somewhere else, or gone, by now.
                if let Some(at) = this.values.iter().position(|other| *other == row) {
                    this.values.splice(at + 1..at + 1, rows(&answer, row.depth + 1));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn title(&self) -> String {
        match &self.info.state {
            DebugState::Starting => format!("Starting {}…", self.info.path),
            DebugState::Running => format!("{} is running", self.info.path),
            DebugState::Stopped { reason, .. } => format!("{} stopped: {reason}", self.info.path),
            DebugState::Ended { code: Some(code) } => {
                format!("{} ended with code {code}", self.info.path)
            }
            DebugState::Ended { code: None } => format!("{} ended", self.info.path),
        }
    }

    fn head(&self, cx: &App) -> impl IntoElement + use<> {
        let commands: &[(Command, &'static str)] = match &self.info.state {
            DebugState::Starting => &[(Command::DebugStop, "Stop")],
            DebugState::Running => &[(Command::DebugPause, "Pause"), (Command::DebugStop, "Stop")],
            DebugState::Stopped { .. } => &[
                (Command::Debug, "Continue"),
                (Command::StepOver, "Over"),
                (Command::StepInto, "Into"),
                (Command::StepOut, "Out"),
                (Command::Evaluate, "Look at…"),
                (Command::DebugStop, "Stop"),
            ],
            DebugState::Ended { .. } => &[(Command::Debug, "Again"), (Command::DebugStop, "Close")],
        };
        let buttons = commands.iter().map(|(command, label)| {
            let command = *command;
            let keys = crate::commands::key_text(command);
            let label = keys.map_or((*label).to_owned(), |keys| format!("{label}  {keys}"));
            Button::new(SharedString::from(label.clone()))
                .label(label)
                .xsmall()
                .ghost()
                .on_click(move |_, window, cx| window.dispatch_action(Box::new(Run(command)), cx))
        });
        h_flex()
            .flex_none()
            .w_full()
            .px_3()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(div().flex_1().min_w_0().truncate().child(self.title()))
            .children(buttons)
    }
}

/// The user wants to see a call's place.
pub struct ShowPlace;

impl EventEmitter<ShowPlace> for Debugger {}

impl Render for Debugger {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = cx.global::<TerminalFont>();
        let (family, size) = (font.family.clone(), px(font.size));
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let (accent, hover) = (cx.theme().accent, cx.theme().accent.opacity(0.5));
        let frames = self.frames().iter().enumerate().map(|(at, frame)| {
            let file = frame.file.as_ref().and_then(|file| file.file_name());
            let file = file.map(|name| format!("{}:{}", name.to_string_lossy(), frame.line));
            h_flex()
                .id(("frame", at))
                .px_3()
                .gap_3()
                .justify_between()
                .when(at == self.frame, |row| row.bg(accent))
                .hover(|row| row.bg(hover))
                .child(div().min_w_0().truncate().child(frame.name.clone()))
                .children(file.map(|file| div().flex_none().text_color(muted).child(file)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose(at, window, cx);
                    cx.emit(ShowPlace);
                }))
        });
        let values = self.values.iter().enumerate().map(|(at, row)| {
            let sign = match (row.reference, row.open) {
                (0, _) => " ",
                (_, true) => "▾",
                (_, false) => "▸",
            };
            h_flex()
                .id(("value", at))
                .px_3()
                .pl(px(12. + 14. * row.depth as f32))
                .gap_2()
                .hover(|row| row.bg(hover))
                .child(div().flex_none().w(px(10.)).text_color(muted).child(sign))
                .child(div().flex_none().child(row.name.clone()))
                .child(div().min_w_0().truncate().text_color(muted).child(row.value.clone()))
                .when(row.reference > 0, |row| {
                    row.on_click(
                        cx.listener(move |this, _, window, cx| this.toggle(at, window, cx)),
                    )
                })
        });
        let column =
            |id: &'static str| div().id(id).flex_1().min_w_0().h_full().py_1().overflow_y_scroll();
        let stopped = matches!(self.info.state, DebugState::Stopped { .. });
        let lines = self.lines.all.clone();
        let output = uniform_list("output", lines.len(), move |range, _, _| {
            range.map(|at| div().px_3().whitespace_nowrap().child(lines[at].clone())).collect()
        });
        v_flex()
            .id("debugger")
            .key_context("Debugger")
            .track_focus(&self.focus)
            .size_full()
            .border_t_1()
            .border_color(border)
            .bg(cx.theme().background)
            .child(self.head(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .font_family(family)
                    .text_size(size)
                    .when(stopped, |row| {
                        row.child(column("frames").children(frames)).child(
                            column("values").border_l_1().border_color(border).children(values),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .when(stopped, |output| output.border_l_1().border_color(border))
                            .child(output.track_scroll(&self.scroll).size_full()),
                    ),
            )
    }
}

/// The arguments that the user last gave a file's program.
pub type Given = HashMap<(TaskId, String), String>;

impl Workspace {
    /// Shows the program of the current task, and where it has stopped.
    pub fn sync_debugger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.task.filter(|_| !self.inbox);
        let info = self.overview.debugging.iter().find(|info| Some(info.task) == task).cloned();
        let Some(info) = info else {
            self.debugger = None;
            return self.mark_code(cx);
        };
        let open = self.debugger.as_ref().filter(|(open, _)| open.read(cx).info.task == info.task);
        let stopped = match open.map(|(open, _)| open.clone()) {
            Some(open) => open.update(cx, |open, cx| open.set(info, window, cx)),
            None => {
                let link = self.link.clone();
                let debugger = cx.new(|cx| Debugger::new(info, link, window, cx));
                let events =
                    cx.subscribe_in(&debugger, window, |this, _, _: &ShowPlace, window, cx| {
                        this.show_stop(window, cx);
                    });
                self.debugger = Some((debugger, events));
                // It was already there, perhaps before this window.
                false
            }
        };
        if stopped {
            // This is called while the workspace is being brought up to date.
            cx.defer_in(window, |this, window, cx| this.show_stop(window, cx));
        }
        self.mark_code(cx);
    }

    fn show_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.debugger.as_ref().and_then(|(debugger, _)| debugger.read(cx).place());
        if let Some((file, at)) = place {
            // Someone who writes to an agent goes on with that.
            let writes = !self.in_side && !self.panes.is_empty();
            let side = self.side_for(&file, at);
            self.show_place(side, window, cx);
            if writes {
                self.in_side = false;
                self.focus_content(window, cx);
            }
        }
        self.mark_code(cx);
    }

    /// Tells the editor about its breakpoints, and whether the program stands there.
    pub fn mark_code(&mut self, cx: &mut Context<Self>) {
        let Some((_, editor)) = self.editor.clone() else { return };
        let place = self.debugger.as_ref().and_then(|(debugger, _)| debugger.read(cx).place());
        let task = self.current_task().cloned();
        editor.update(cx, |editor, cx| editor.mark(task.as_ref(), place, cx));
    }

    fn debug_state(&self, cx: &App) -> Option<DebugState> {
        Some(self.debugger.as_ref()?.0.read(cx).info.state.clone())
    }

    fn open_name(&self) -> Option<String> {
        match self.side() {
            Side::File(name, _) => Some(name),
            _ => None,
        }
    }

    fn start_debugging(&mut self, path: String, typed: String, cx: &mut Context<Self>) {
        let Some(task) = self.task else { return };
        if let Some((_, editor)) = &self.editor {
            editor.update(cx, |editor, cx| editor.save(cx));
        }
        let arguments = arguments(&typed);
        self.given.insert((task, path.clone()), typed);
        self.link.send(Request::Debug { task, path, arguments });
    }

    fn given(&self, path: &str) -> String {
        let key = self.task.map(|task| (task, path.to_owned()));
        key.and_then(|key| self.given.get(&key).cloned()).unwrap_or_default()
    }

    fn step(&mut self, step: DebugStep, cx: &mut Context<Self>) {
        let Some(task) = self.task.filter(|_| self.debugger.is_some()) else {
            return self.report("Nothing is being debugged in this task", cx);
        };
        self.link.send(Request::DebugStep { task, step });
    }

    fn pick_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((debugger, _)) = &self.debugger else { return };
        let debugger = debugger.clone();
        let choice = |(at, frame): (usize, &StackFrame)| {
            let debugger = debugger.clone();
            let file = frame.file.as_ref().and_then(|file| file.file_name());
            let file = file.map(|name| format!("{}:{}", name.to_string_lossy(), frame.line));
            Choice::new(frame.name.clone(), move |this, window, cx| {
                debugger.update(cx, |debugger, cx| debugger.choose(at, window, cx));
                this.show_stop(window, cx);
            })
            .detail(file)
        };
        let choices: Vec<_> = debugger.read(cx).frames().iter().enumerate().map(choice).collect();
        if choices.is_empty() {
            return self.report("The program does not stand still", cx);
        }
        let picker = Picker::new("Calls, innermost first", "Choose one", window, cx);
        self.open_picker(picker.choices(choices), window, cx);
    }

    fn evaluate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((debugger, _)) = &self.debugger else { return };
        let debugger = debugger.clone();
        let open = debugger.read(cx);
        let Some(frame) = open.frames().get(open.frame).map(|frame| frame.id) else {
            return self.report("The program does not stand still", cx);
        };
        let picker = Picker::new("Look at a value", "Type a name or an expression", window, cx);
        let picker = picker.find(move |query, _, _, _| {
            let expression = query.trim().to_owned();
            if expression.is_empty() {
                return vec![];
            }
            let debugger = debugger.clone();
            vec![Choice::new(format!("Show {expression}"), move |_, window, cx| {
                let params =
                    json!({ "expression": expression, "frameId": frame, "context": "repl" });
                let answer = debugger.read(cx).ask("evaluate", params);
                let (debugger, name) = (debugger.clone(), expression.clone());
                cx.spawn_in(window, async move |_, cx| {
                    let answer = answer.await;
                    debugger.update(cx, |debugger, cx| {
                        let answer = answer.unwrap_or_else(|| json!({ "result": "not known" }));
                        let found = json!({ "variables": [{ "name": name,
                            "value": answer["result"],
                            "variablesReference": answer["variablesReference"] }] });
                        debugger.values.splice(0..0, rows(&found, 0));
                        cx.notify();
                    });
                })
                .detach();
            })]
        });
        self.open_picker(picker, window, cx);
    }

    /// Does what a command of this module asks for.
    pub fn run_debug(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Breakpoint => {
                if let Some((_, editor)) = self.editor.clone() {
                    editor.update(cx, |editor, cx| editor.toggle_breakpoint(None, cx));
                }
            }
            Command::Debug => match self.debug_state(cx) {
                Some(DebugState::Stopped { .. }) => self.step(DebugStep::Continue, cx),
                Some(DebugState::Starting | DebugState::Running) => {
                    self.report("The program is running already", cx);
                }
                // Again, even if the program led to another file.
                Some(DebugState::Ended { .. }) => {
                    if let Some((debugger, _)) = &self.debugger {
                        let path = debugger.read(cx).info.path.clone();
                        self.start_debugging(path.clone(), self.given(&path), cx);
                    }
                }
                None => match self.open_name() {
                    Some(path) => self.start_debugging(path.clone(), self.given(&path), cx),
                    None => self.report("Open the file to run first", cx),
                },
            },
            Command::DebugWith => {
                let Some(path) = self.open_name() else {
                    return self.report("Open the file to run first", cx);
                };
                let old = self.given(&path);
                let picker =
                    Picker::new("Debug with arguments", "Type them as in a shell", window, cx)
                        .find(move |query, _, _, _| {
                            let (path, typed) = (path.clone(), query.to_owned());
                            let label = format!("Start it with {:?}", arguments(&typed));
                            vec![Choice::new(label, move |this, _, cx| {
                                this.start_debugging(path.clone(), typed.clone(), cx);
                            })]
                        });
                picker.set_query(old, window, cx);
                self.open_picker(picker, window, cx);
            }
            Command::DebugPause => self.step(DebugStep::Pause, cx),
            Command::DebugStop => self.step(DebugStep::Stop, cx),
            Command::StepOver => self.step(DebugStep::Over, cx),
            Command::StepInto => self.step(DebugStep::Into, cx),
            Command::StepOut => self.step(DebugStep::Out, cx),
            Command::Calls => self.pick_call(window, cx),
            Command::Evaluate => self.evaluate(window, cx),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn marks_move_with_their_lines() {
        let moved = |start, old_end, new_end| {
            let mut marks = Marks { breakpoints: vec![2, 5, 9], stopped: None };
            marks.moved(start, old_end, new_end);
            marks.breakpoints
        };
        // Two lines more, inside and above.
        assert_eq!(moved(3, 3, 5), [2, 7, 11]);
        assert_eq!(moved(5, 5, 7), [2, 5, 11]);
        // Fewer lines.
        assert_eq!(moved(5, 7, 5), [2, 5, 7]);
        assert_eq!(moved(3, 6, 3), [2, 3, 6]);
        // All on one line.
        assert_eq!(moved(5, 5, 5), [2, 5, 9]);
    }

    #[test]
    fn output_grows_by_parts_of_lines() {
        let mut lines = Lines::default();
        lines.add("one\ntw");
        assert_eq!(lines.all, ["one", "tw"]);
        lines.add("o\r\n");
        lines.add("\n\x1b[31mred\x1b[0m\n");
        assert_eq!(lines.all, ["one", "two", "", "red"]);
    }

    #[test]
    fn arguments_can_hold_spaces() {
        assert_eq!(arguments("  a 'b c' d\"e f\" \"\" "), ["a", "b c", "de f", ""]);
        assert!(arguments(" ").is_empty());
    }
}

//! A file of a task, to read or change it.
//!
//! It saves by itself shortly after the user stops typing, so that nothing is
//! lost with the window. It never replaces what someone else has written.

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::DiffFile,
        h_flex,
        input::{Editor, EditorState, InputEditsEvent, InputEvent, Position, Rope, RopeExt as _},
        v_flex,
    },
    *,
};

use lsp_types::{Diagnostic, DiagnosticSeverity, TextEdit, WorkspaceEdit};
use mustercode_protocol::{Help, Paths, Request, Response, TaskId, TaskInfo, uri_file};

use crate::{
    commands::{Command, Run},
    debug::{Marks, Shown},
    language::{Actions, Document, Provider, apply, from_server, to_server},
    link::Link,
    settings::TerminalFont,
};

const SAVE_DELAY: Duration = Duration::from_secs(1);
const MAX_FILE: u64 = 4 * 1024 * 1024;

pub enum EditorEvent {
    /// The file on the disk is different now.
    Saved,
    /// The user wants to see a place in a file.
    Go(PathBuf, Position),
    /// What a language server proposes, and the text that it is about.
    Change(WorkspaceEdit, Rope),
}

/// Why a file is open.
#[derive(Clone, Copy, PartialEq)]
pub enum Use {
    Task(TaskId),
    /// It is not part of a task, so no language server knows it.
    Writing,
    Reading,
}

pub struct FileEditor {
    /// Relative to the task's folder, for the user.
    pub name: String,
    pub path: PathBuf,
    link: Rc<Link>,
    marks: Rc<RefCell<Marks>>,
    what_for: Use,
    help: Option<Help>,
    document: Option<Rc<Document>>,
    /// As the server said them, with its own columns.
    problems: Rc<RefCell<Vec<Diagnostic>>>,
    state: Entity<EditorState>,
    /// What is on the disk, as far as we know.
    saved: String,
    saving: Option<Task<()>>,
    problem: Option<Problem>,
    _events: [Subscription; 2],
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
        at: Position,
        what_for: Use,
        link: Rc<Link>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, String> {
        let path = folder.join(&name);
        let saved = read(&path)?;
        // An extension can say that it looks like a language that we know.
        let like = Paths::find().ok().and_then(|paths| {
            let ending = path.extension()?.to_str()?.to_lowercase();
            let mut known = paths.extensions().into_iter().flat_map(|found| found.languages);
            known.find(|language| language.endings.contains(&ending))?.like
        });
        let looks = like.map_or(name.clone(), |like| format!("file.{like}"));
        let language = DiffFile::unchanged(looks, "").language();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).language(language).line_number(true);
            state.set_value(saved.clone(), window, cx);
            state
        });
        let marks = Rc::<RefCell<Marks>>::default();
        state.update(cx, |state, cx| {
            state.create_line_decorations_collection(Rc::new(Shown(marks.clone())), cx);
        });
        let editor = cx.new(|cx| Self {
            name,
            path,
            link,
            marks,
            what_for,
            help: None,
            document: None,
            problems: Rc::default(),
            saved,
            saving: None,
            problem: None,
            _events: [
                cx.subscribe(&state, |this: &mut Self, _, event, cx| match event {
                    InputEvent::Change => {
                        if let Some(document) = &this.document {
                            document.sync(this.state.read(cx).text());
                        }
                        this.save_soon(cx);
                    }
                    InputEvent::Blur => this.save(cx),
                    _ => {}
                }),
                cx.subscribe(&state, |this: &mut Self, _, event: &InputEditsEvent, _| {
                    let before = this.marks.borrow().breakpoints.clone();
                    for (edit, text) in event.edits() {
                        // All of it was replaced, so no line is known to have moved.
                        if edit.start_byte == 0 && edit.new_end_byte == text.len() {
                            continue;
                        }
                        let (start, old) = (edit.start_position, edit.old_end_position);
                        let new = edit.new_end_position.row;
                        this.marks.borrow_mut().moved(start.row, old.row, new);
                    }
                    if this.marks.borrow().breakpoints != before {
                        this.send_breakpoints();
                    }
                }),
            ],
            state,
        });
        editor.update(cx, |editor, cx| {
            editor.go_to(at, window, cx);
            editor.find_help(false, window, cx);
            // Also when the window closes.
            cx.on_release(|editor, cx| {
                editor.save_at_end(cx);
                if let Some(document) = &editor.document {
                    document.close();
                }
            })
            .detach();
        });
        Ok(editor)
    }

    /// The place is as a language server counts it.
    pub fn go_to(&mut self, at: Position, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            let position = from_server(state.text(), at);
            state.set_cursor_position(position, window, cx);
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.focus_handle(cx).focus(window, cx);
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.state.focus_handle(cx).contains_focused(window, cx)
    }

    /// Whether this is that file of that task.
    pub fn is(&self, task: TaskId, path: &str) -> bool {
        self.what_for == Use::Task(task) && self.name == path
    }

    pub fn text<'a>(&self, cx: &'a App) -> &'a Rope {
        self.state.read(cx).text()
    }

    /// Where the cursor is, as a language server counts it.
    pub fn place(&self, cx: &App) -> Position {
        let state = self.state.read(cx);
        to_server(state.text(), state.cursor())
    }

    /// What a question to the language server is about, if one runs.
    pub fn at_cursor(&self, cx: &App) -> Option<(Rc<Document>, Rope, usize)> {
        let state = self.state.read(cx);
        Some((self.document.clone()?, state.text().clone(), state.cursor()))
    }

    /// The task's breakpoints, and where its program stands still.
    pub fn mark(
        &mut self,
        task: Option<&TaskInfo>,
        place: Option<(PathBuf, Position)>,
        cx: &mut Context<Self>,
    ) {
        let real = |path: &PathBuf| path.canonicalize().unwrap_or_else(|_| path.clone());
        let here = place.filter(|(file, _)| real(file) == real(&self.path));
        let lines = task
            .filter(|task| self.what_for == Use::Task(task.id))
            .and_then(|task| task.breakpoints.get(&self.name));
        let rows = lines.into_iter().flatten().map(|line| line.saturating_sub(1) as usize);
        let marks =
            Marks { breakpoints: rows.collect(), stopped: here.map(|(_, at)| at.line as usize) };
        if *self.marks.borrow() != marks {
            *self.marks.borrow_mut() = marks;
            self.state.update(cx, |_, cx| cx.notify());
        }
    }

    /// At a row from 0, or where the cursor is.
    pub fn toggle_breakpoint(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let row = row.unwrap_or_else(|| self.place(cx).line as usize);
        {
            let points = &mut self.marks.borrow_mut().breakpoints;
            match points.iter().position(|other| *other == row) {
                Some(at) => drop(points.remove(at)),
                None => points.push(row),
            }
        }
        self.send_breakpoints();
        self.state.update(cx, |_, cx| cx.notify());
    }

    fn send_breakpoints(&self) {
        let Use::Task(task) = self.what_for else { return };
        let lines = self.marks.borrow().breakpoints.iter().map(|row| *row as u32 + 1).collect();
        self.link.quiet(Request::SetBreakpoints { task, path: self.name.clone(), lines });
    }

    /// The row whose number is there.
    fn row_at(&self, position: Point<Pixels>, cx: &App) -> Option<usize> {
        let state = self.state.read(cx);
        let bounds = state.text_bounds()?;
        let numbers = bounds.left()..bounds.left() + state.line_number_width();
        if !numbers.contains(&position.x) || !(bounds.top()..bounds.bottom()).contains(&position.y)
        {
            return None;
        }
        let (offset, _) = state.index_for_mouse_position(position);
        Some(state.text().offset_to_point(offset).row)
    }

    // The language server

    fn find_help(&mut self, trusted: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Use::Task(task) = self.what_for else { return };
        let answer = self.link.quiet(Request::Help { task, path: self.name.clone(), trusted });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Response::Help(help))) = answer.recv().await else { return };
            let _ = this.update_in(cx, |this, window, cx| this.use_help(help, task, window, cx));
        })
        .detach();
    }

    fn use_help(&mut self, help: Help, task: TaskId, window: &mut Window, cx: &mut Context<Self>) {
        if let Help::Ready { capabilities, .. } = &help {
            let text = self.state.read(cx).text().to_string();
            let (link, path) = (self.link.clone(), self.name.clone());
            let document = Document::open(link, task, path, text, capabilities.clone());
            let this = cx.weak_entity();
            let change = {
                let this = this.clone();
                move |edit, _: &mut Window, cx: &mut App| {
                    let _ = this.update(cx, |this, cx| {
                        let text = this.state.read(cx).text().clone();
                        cx.emit(EditorEvent::Change(edit, text));
                    });
                }
            };
            let show =
                move |place: &lsp_types::ShowDocumentParams, _: &mut Window, cx: &mut App| {
                    let Some(path) = uri_file(place.uri.as_str()) else {
                        // Only what we know how to open: a server could name any address.
                        return true;
                    };
                    let at = place.selection.unwrap_or_default().start;
                    let _ = this.update(cx, |_, cx| cx.emit(EditorEvent::Go(path, at)));
                    true
                };
            self.state.update(cx, |state, cx| {
                let lsp = state.lsp_mut();
                let provider = Rc::new(Provider(document.clone()));
                if document.can("completionProvider") {
                    lsp.completion_provider = Some(provider.clone());
                }
                if document.can("hoverProvider") {
                    lsp.hover_provider = Some(provider.clone());
                }
                if document.can("definitionProvider") {
                    lsp.definition_provider = Some(provider);
                }
                if document.can("codeActionProvider") {
                    lsp.code_action_providers = vec![Rc::new(Actions {
                        document: document.clone(),
                        problems: self.problems.clone(),
                        change: Rc::new(change),
                    })];
                }
                lsp.show_document = Some(Rc::new(show));
                cx.notify();
            });
            self.document = Some(document);
        }
        let _ = window;
        self.help = Some(help);
        cx.notify();
    }

    pub fn show_problems(&mut self, problems: serde_json::Value, cx: &mut Context<Self>) {
        let mut problems: Vec<Diagnostic> = serde_json::from_value(problems).unwrap_or_default();
        problems.sort_by_key(|problem| (problem.range.start.line, problem.range.start.character));
        self.state.update(cx, |state, cx| {
            let text = state.text().clone();
            if let Some(shown) = state.diagnostics_mut() {
                shown.reset(&text);
                shown.extend(problems.iter().cloned().map(|mut problem| {
                    problem.range.start = from_server(&text, problem.range.start);
                    problem.range.end = from_server(&text, problem.range.end);
                    if problem.range.end == problem.range.start {
                        // Something is missing here. It still has to be seen.
                        problem.range.end.character += 1;
                    }
                    problem
                }));
            }
            cx.notify();
        });
        *self.problems.borrow_mut() = problems;
        cx.notify();
    }

    /// Where something is wrong, and what.
    pub fn problems(&self) -> Vec<(Position, String)> {
        let problem = |p: &Diagnostic| (p.range.start, p.message.clone());
        self.problems.borrow().iter().map(problem).collect()
    }

    /// After the last one comes the first.
    pub fn next_problem(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.place(cx);
        let places: Vec<_> = self.problems().into_iter().map(|(at, _)| at).collect();
        if let Some(next) = places.iter().find(|at| **at > here).or(places.first()) {
            self.go_to(*next, window, cx);
        }
    }

    pub fn edit(&mut self, edits: &[TextEdit], window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            let old = state.value().to_string();
            let new = apply(&old, edits);
            if new != old {
                let position = state.cursor_position();
                state.replace_all(new, window, cx);
                state.set_cursor_position(position, window, cx);
            }
        });
    }

    pub fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Trust => self.find_help(true, window, cx),
            Command::Complete => {
                self.state.update(cx, |state, cx| state.show_completions(window, cx));
            }
            Command::Explain => self.state.update(cx, |state, cx| state.show_hover(window, cx)),
            _ => {}
        }
    }

    /// Which server knows the file, and how many problems it sees.
    fn status(&self, cx: &App) -> Option<AnyElement> {
        let theme = cx.theme();
        let text = |text: String, color: Hsla| {
            div().flex_none().text_xs().text_color(color).child(text).into_any_element()
        };
        match self.help.as_ref()? {
            Help::Unknown => None,
            Help::Missing(programs) => {
                let first = programs.first()?;
                Some(text(format!("{first} is not installed"), theme.muted_foreground))
            }
            Help::NeedsTrust(server) => Some(
                // The code of others can make a server run something.
                Button::new("trust")
                    .label(format!("Let {server} run on this code"))
                    .xsmall()
                    .outline()
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(Run(Command::Trust)), cx);
                    })
                    .into_any_element(),
            ),
            Help::Ready { server, .. } => {
                let problems = self.problems.borrow();
                let error = |problem: &&Diagnostic| {
                    problem.severity.is_none_or(|severity| severity == DiagnosticSeverity::ERROR)
                };
                let errors = problems.iter().filter(error).count();
                Some(match (errors, problems.len()) {
                    (0, 0) => text(server.clone(), theme.muted_foreground),
                    (0, 1) => text("1 warning".into(), theme.warning),
                    (0, some) => text(format!("{some} warnings"), theme.warning),
                    (1, _) => text("1 error".into(), theme.danger),
                    (some, _) => text(format!("{some} errors"), theme.danger),
                })
            }
        }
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
                if let Some(document) = &self.document {
                    document.saved();
                }
                cx.emit(EditorEvent::Saved);
            }
            Err(error) => self.problem = Some(Problem::Failed(error.to_string().into())),
        }
        cx.notify();
    }

    /// Shows what the file is now, unless the user has changed it as well.
    pub fn look_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = &self.document {
            document.look_again();
        }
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
        if let Some(document) = &self.document {
            document.sync(self.state.read(cx).text());
        }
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
                    .gap_3()
                    .child(div().flex_1().min_w_0().truncate().child(self.name.clone()))
                    .children(self.status(cx))
                    .child(close),
            )
            .children(self.problem(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        let left = event.button == MouseButton::Left;
                        if left
                            && let Use::Task(_) = this.what_for
                            && let Some(row) = this.row_at(event.position, cx)
                        {
                            this.toggle_breakpoint(Some(row), cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        Editor::new(&self.state)
                            .readonly(self.what_for == Use::Reading)
                            .h(relative(1.))
                            .bordered(false)
                            .font_family(family)
                            .text_size(size),
                    ),
            )
    }
}

//! What the commands do that ask a language server about the open file.

use std::path::{Path, PathBuf};

use gpui_kit::{
    Context, Entity, Window,
    component::input::{Position, Rope, RopeExt as _},
};
use lsp_types::{
    DocumentSymbol, DocumentSymbolResponse, GotoDefinitionResponse, Location, TextEdit,
    WorkspaceEdit,
};
use mustercode_protocol::uri_file;
use serde_json::json;

use crate::{
    commands::Command,
    editor::FileEditor,
    language::{apply, files_of, links},
    picker::{Choice, Picker},
    workspace::{Side, Workspace},
};

/// How many places the user can go back.
const TRAIL: usize = 50;

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

/// The names in a file with their places, and how deep they are.
fn symbols(found: DocumentSymbolResponse) -> Vec<(String, Position, usize)> {
    fn add(symbols: Vec<DocumentSymbol>, depth: usize, all: &mut Vec<(String, Position, usize)>) {
        for symbol in symbols {
            all.push((symbol.name, symbol.selection_range.start, depth));
            add(symbol.children.unwrap_or_default(), depth + 1, all);
        }
    }
    let mut all = Vec::new();
    match found {
        DocumentSymbolResponse::Nested(symbols) => add(symbols, 0, &mut all),
        DocumentSymbolResponse::Flat(flat) => {
            all.extend(flat.into_iter().map(|s| (s.name, s.location.range.start, 0)));
        }
    }
    all
}

impl Workspace {
    fn open_editor(&self) -> Option<Entity<FileEditor>> {
        self.editor.as_ref().map(|(_, editor)| editor.clone())
    }

    /// The folder that the open file's language server knows.
    fn code_folder(&self) -> Option<PathBuf> {
        Some(real(self.current_task()?.folder()))
    }

    pub fn side_for(&self, path: &Path, at: Position) -> Side {
        let path = real(path);
        let inside = self.code_folder().and_then(|folder| {
            let name = path.strip_prefix(folder).ok()?.components();
            let name: Vec<_> = name.map(|part| part.as_os_str().to_string_lossy()).collect();
            Some(name.join("/"))
        });
        match inside {
            Some(name) => Side::File(name, at),
            None => Side::Outside(path, at),
        }
    }

    /// Goes to a place in any file. One that is not the task's is only read.
    pub fn go_to_place(
        &mut self,
        path: &Path,
        at: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let side = self.side_for(path, at);
        if let Some(editor) = self.open_editor() {
            let here = editor.read(cx).place(cx);
            let was = match self.side() {
                Side::File(name, _) => Some(Side::File(name, here)),
                Side::Outside(path, _) => Some(Side::Outside(path, here)),
                _ => None,
            };
            self.trail.extend(was);
            if self.trail.len() > TRAIL {
                self.trail.remove(0);
            }
        }
        self.show_place(side, window, cx);
    }

    pub fn show_place(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let at = match &side {
            Side::File(_, at) | Side::Outside(_, at) => *at,
            _ => return,
        };
        self.open_side(side, window, cx);
        // It can have been open already, at another place.
        if let Some(editor) = self.open_editor() {
            editor.update(cx, |editor, cx| editor.go_to(at, window, cx));
        }
    }

    fn pick_place(
        &mut self,
        title: String,
        places: Vec<Location>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = self.code_folder().unwrap_or_default();
        let mut read: Option<(PathBuf, String)> = None;
        let mut choices = Vec::new();
        for place in places {
            let Some(path) = uri_file(place.uri.as_str()) else { continue };
            if read.as_ref().is_none_or(|(old, _)| *old != path) {
                read = Some((path.clone(), std::fs::read_to_string(&path).unwrap_or_default()));
            }
            let at = place.range.start;
            let row = at.line as usize;
            let text = read.as_ref().and_then(|(_, text)| text.lines().nth(row)).unwrap_or("");
            let name = path.strip_prefix(&folder).unwrap_or(&path).display().to_string();
            let label = text.trim().chars().take(100).collect::<String>();
            let choice = Choice::new(label, move |this, window, cx| {
                this.go_to_place(&path, at, window, cx);
            });
            choices.push(choice.detail(Some(format!("{name}:{}", row + 1))));
        }
        let picker = Picker::new(title, "Choose a place", window, cx).choices(choices);
        self.open_picker(picker, window, cx);
    }

    fn go_to_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open_editor() else { return };
        let Some((document, text, offset)) = editor.read(cx).at_cursor(cx) else {
            return self.report("No language server runs for this file", cx);
        };
        let method = "textDocument/definition";
        let answer =
            document.ask_at::<Option<GotoDefinitionResponse>>(&text, offset, method, json!({}));
        cx.spawn_in(window, async move |this, cx| {
            let found = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let found = found.ok().flatten().map(links).unwrap_or_default();
                let place = |link: &lsp_types::LocationLink| Location {
                    uri: link.target_uri.clone(),
                    range: link.target_selection_range,
                };
                match found.as_slice() {
                    [] => this.report("The language server knows no definition of this", cx),
                    [only] => {
                        if let Some(path) = uri_file(only.target_uri.as_str()) {
                            let at = only.target_selection_range.start;
                            this.go_to_place(&path, at, window, cx);
                        }
                    }
                    several => {
                        let places = several.iter().map(place).collect();
                        this.pick_place("Definitions".into(), places, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn find_references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open_editor() else { return };
        let Some((document, text, offset)) = editor.read(cx).at_cursor(cx) else {
            return self.report("No language server runs for this file", cx);
        };
        let more = json!({ "context": { "includeDeclaration": true } });
        let method = "textDocument/references";
        let answer = document.ask_at::<Vec<Location>>(&text, offset, method, more);
        cx.spawn_in(window, async move |this, cx| {
            let found = answer.await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Ok(places) if !places.is_empty() => {
                    this.pick_place(format!("Used in {} places", places.len()), places, window, cx);
                }
                _ => this.report("The language server knows no use of this", cx),
            });
        })
        .detach();
    }

    fn pick_symbol(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open_editor() else { return };
        let Some((document, text, _)) = editor.read(cx).at_cursor(cx) else {
            return self.report("No language server runs for this file", cx);
        };
        let method = "textDocument/documentSymbol";
        let answer = document.ask::<Option<DocumentSymbolResponse>>(&text, method, json!({}));
        cx.spawn_in(window, async move |this, cx| {
            let found = answer.await.ok().flatten().map(symbols).unwrap_or_default();
            let _ = this.update_in(cx, |this, window, cx| {
                if found.is_empty() {
                    return this.report("The language server knows no names in this file", cx);
                }
                let choice = |(name, at, depth): (String, Position, usize)| {
                    Choice::new(format!("{}{name}", "  ".repeat(depth)), move |this, window, cx| {
                        let side = this.side();
                        if let Side::File(name, _) = side {
                            this.show_place(Side::File(name, at), window, cx);
                        } else if let Side::Outside(path, _) = side {
                            this.show_place(Side::Outside(path, at), window, cx);
                        }
                    })
                    .detail(Some((at.line + 1).to_string()))
                };
                let choices = found.into_iter().map(choice).collect();
                let picker = Picker::new("Names in this file", "Type part of one", window, cx);
                this.open_picker(picker.choices(choices), window, cx);
            });
        })
        .detach();
    }

    fn rename_symbol(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open_editor() else { return };
        let Some((document, text, offset)) = editor.read(cx).at_cursor(cx) else {
            return self.report("No language server runs for this file", cx);
        };
        let word = text.word_range(offset).map(|range| text.slice(range).to_string());
        let Some(old) = word.filter(|word| !word.trim().is_empty()) else {
            return self.report("Put the cursor on a name first", cx);
        };
        let title = format!("Rename {old} everywhere");
        let picker = Picker::new(title, "Type a name", window, cx).find(move |query, _, _, _| {
            let new = query.trim().to_owned();
            if new.is_empty() {
                return vec![];
            }
            let (document, text) = (document.clone(), text.clone());
            vec![Choice::new(format!("Rename it to {new}"), move |_, window, cx| {
                let more = json!({ "newName": new });
                let method = "textDocument/rename";
                let answer = document.ask_at::<WorkspaceEdit>(&text, offset, method, more);
                let text = text.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let found = answer.await;
                    let _ = this.update_in(cx, |this, window, cx| match found {
                        Ok(edit) => this.change_files(edit, &text, window, cx),
                        Err(problem) => this.report(format!("Not renamed: {problem}"), cx),
                    });
                })
                .detach();
            })]
        });
        self.open_picker(picker, window, cx);
    }

    /// Makes the changes that a language server proposes. `text` is that of the
    /// open file when it was asked.
    pub fn change_files(
        &mut self,
        edit: WorkspaceEdit,
        text: &Rope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(files) = files_of(edit) else {
            return self.report("This also moves files, which Mustercode cannot do yet", cx);
        };
        let Some((folder, editor)) = self.code_folder().zip(self.open_editor()) else { return };
        let open = real(&editor.read(cx).path);
        let files: Vec<_> = files.into_iter().filter(|(_, edits)| !edits.is_empty()).collect();
        if files.is_empty() {
            return self.report("There is nothing to change", cx);
        }
        // A server can only be trusted with what the task is about.
        if files.iter().any(|(path, _)| !real(path).starts_with(&folder)) {
            return self.report("This would change files outside the task", cx);
        }
        let others = files.iter().filter(|(path, _)| real(path) != open).count();
        if others == 0 {
            let edits: Vec<TextEdit> = files.into_iter().flat_map(|(_, edits)| edits).collect();
            return self.edit_open(&editor, &edits, text, window, cx);
        }
        let (count, text) = (files.len(), text.clone());
        let choices = vec![
            Choice::new("Not now", |_, _, _| {}),
            Choice::new("Change them", move |this, window, cx| {
                // First see that all of it can be done.
                let mut ready = Vec::new();
                for (path, edits) in files.iter().filter(|(path, _)| real(path) != open) {
                    match std::fs::read_to_string(path) {
                        Ok(old) => ready.push((path, apply(&old, edits))),
                        Err(error) => {
                            let problem = format!("Nothing changed. {}: {error}", path.display());
                            return this.report(problem, cx);
                        }
                    }
                }
                if *editor.read(cx).text(cx) != text {
                    return this.report("The file has changed since. Try it again", cx);
                }
                for (path, new) in ready {
                    if let Err(error) = std::fs::write(path, new) {
                        let problem = format!("Could not change {}: {error}", path.display());
                        return this.report(problem, cx);
                    }
                }
                let here = files.iter().filter(|(path, _)| real(path) == open);
                let edits: Vec<_> = here.flat_map(|(_, edits)| edits.clone()).collect();
                this.edit_open(&editor, &edits, &text, window, cx);
                this.look_again(window, cx);
            }),
        ];
        let title = format!("Change {count} files? The review shows what changed");
        let picker = Picker::new(title, "Are you sure?", window, cx).choices(choices);
        self.open_picker(picker, window, cx);
    }

    fn edit_open(
        &mut self,
        editor: &Entity<FileEditor>,
        edits: &[TextEdit],
        text: &Rope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if editor.read(cx).text(cx) != text {
            return self.report("The file has changed since. Try it again", cx);
        }
        editor.update(cx, |editor, cx| editor.edit(edits, window, cx));
    }

    fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open_editor() else { return };
        let Some((document, text, _)) = editor.read(cx).at_cursor(cx) else {
            return self.report("No language server runs for this file", cx);
        };
        if !document.can("documentFormattingProvider") {
            return self.report("This language server does not format files", cx);
        }
        let options = json!({ "options": { "tabSize": 4, "insertSpaces": true } });
        let method = "textDocument/formatting";
        let answer = document.ask::<Vec<TextEdit>>(&text, method, options);
        cx.spawn_in(window, async move |this, cx| {
            let found = answer.await;
            let _ = this.update_in(cx, |this, window, cx| match found {
                Ok(edits) => this.edit_open(&editor, &edits, &text, window, cx),
                Err(problem) => this.report(format!("Not formatted: {problem}"), cx),
            });
        })
        .detach();
    }

    fn pick_problem(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.open_editor() else { return };
        let choice = |(at, message): (Position, String)| {
            let editor = editor.clone();
            let label = message.lines().next().unwrap_or_default().to_owned();
            Choice::new(label, move |_, window, cx| {
                editor.update(cx, |editor, cx| editor.go_to(at, window, cx));
            })
            .detail(Some((at.line + 1).to_string()))
        };
        let choices: Vec<_> = editor.read(cx).problems().into_iter().map(choice).collect();
        if choices.is_empty() {
            return self.report("No problems are known in this file", cx);
        }
        let picker = Picker::new("Problems in this file", "Choose one", window, cx);
        self.open_picker(picker.choices(choices), window, cx);
    }

    /// Does what a command of this module asks for.
    pub fn run_code(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.open_editor();
        match command {
            Command::Definition => self.go_to_definition(window, cx),
            Command::References => self.find_references(window, cx),
            Command::Symbols => self.pick_symbol(window, cx),
            Command::RenameSymbol => self.rename_symbol(window, cx),
            Command::Format => self.format(window, cx),
            Command::Problems => self.pick_problem(window, cx),
            Command::GoBack => {
                if let Some(side) = self.trail.pop() {
                    self.show_place(side, window, cx);
                }
            }
            Command::NextProblem => {
                if let Some(editor) = editor {
                    editor.update(cx, |editor, cx| editor.next_problem(window, cx));
                }
            }
            Command::Complete | Command::Explain | Command::Trust => {
                if let Some(editor) = editor {
                    editor.update(cx, |editor, cx| editor.run(command, window, cx));
                }
            }
            _ => {}
        }
    }
}

//! What the editor asks a language server, through the daemon.
//!
//! The editor counts columns in characters and servers count them in UTF-16
//! units. Everything that crosses goes through [`to_server`] or [`from_server`].

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
};

use anyhow::{Result, anyhow};
use gpui_kit::{
    component::input::{
        CodeActionProvider, CompletionProvider, DefinitionProvider, EditorState, HoverProvider,
        Position, Rope, RopeExt as _,
    },
    *,
};
use lsp_types::{
    CodeAction, CodeActionOrCommand, CompletionContext, CompletionResponse, CompletionTextEdit,
    DocumentChangeOperation, DocumentChanges, GotoDefinitionResponse, Hover, LocationLink, OneOf,
    TextEdit, WorkspaceEdit,
};
use mustercode_protocol::{DocumentEdit, Request, Response, TaskId, uri_file};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::link::Link;

pub fn to_server(text: &Rope, offset: usize) -> Position {
    let point = text.offset_to_point(offset);
    let line = text.slice_line(point.row);
    Position::new(point.row as u32, line.byte_to_utf16_idx(point.column) as u32)
}

pub fn from_server(text: &Rope, at: Position) -> Position {
    if at.line as usize >= text.lines_len() {
        return text.offset_to_position(text.len());
    }
    let line = text.slice_line(at.line as usize);
    let column = line.utf16_to_byte_idx((at.character as usize).min(line.len_utf16()));
    text.offset_to_position(text.line_start_offset(at.line as usize) + column)
}

fn range_from_server(text: &Rope, range: &mut lsp_types::Range) {
    range.start = from_server(text, range.start);
    range.end = from_server(text, range.end);
}

/// Puts edits into a text. Their places are those before any of them.
pub fn apply(text: &str, edits: &[TextEdit]) -> String {
    let rope = Rope::from(text);
    let place = |at| rope.position_to_offset(&from_server(&rope, at));
    let mut edits: Vec<_> = edits
        .iter()
        .map(|edit| (place(edit.range.start), place(edit.range.end), &edit.new_text))
        .collect();
    // Several at one place stay in their order.
    edits.sort_by_key(|(start, end, _)| (*start, *end));
    let (mut result, mut at) = (String::with_capacity(text.len()), 0);
    for (start, end, new) in edits {
        // The protocol forbids that they overlap.
        if start < at || end < start {
            continue;
        }
        result += &text[at..start];
        result += new;
        at = end;
    }
    result + &text[at..]
}

/// The one part that differs, with places in the old text.
fn difference(old: &str, new: &str) -> Option<DocumentEdit> {
    if old == new {
        return None;
    }
    let same = |(a, b): &(u8, u8)| a == b;
    let mut start = old.bytes().zip(new.bytes()).take_while(same).count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let ends = old.bytes().rev().zip(new.bytes().rev());
    let mut end = ends.take(old.len().min(new.len()) - start).take_while(same).count();
    while !old.is_char_boundary(old.len() - end) || !new.is_char_boundary(new.len() - end) {
        end -= 1;
    }
    let place = |offset: usize| {
        let before = &old[..offset];
        let line = before.rfind('\n').map_or(0, |at| at + 1);
        let row = before.bytes().filter(|byte| *byte == b'\n').count();
        (row as u32, before[line..].encode_utf16().count() as u32)
    };
    Some(DocumentEdit {
        range: Some((place(start), place(old.len() - end))),
        text: new[start..new.len() - end].to_owned(),
    })
}

/// A file that a language server has open for us.
pub struct Document {
    link: Rc<Link>,
    task: TaskId,
    path: String,
    /// What the server has.
    sent: RefCell<String>,
    /// It wants all of the text for each change.
    whole: bool,
    /// The user's typing of one of these asks for completions.
    triggers: Vec<String>,
    capabilities: Value,
    closed: Cell<bool>,
}

impl Document {
    pub fn open(
        link: Rc<Link>,
        task: TaskId,
        path: String,
        text: String,
        capabilities: Value,
    ) -> Rc<Self> {
        let sync = &capabilities["textDocumentSync"];
        let kind = sync.as_u64().or(sync["change"].as_u64());
        let triggers = capabilities["completionProvider"]["triggerCharacters"].clone();
        link.quiet(Request::OpenDocument { task, path: path.clone(), text: text.clone() });
        Rc::new(Self {
            link,
            task,
            path,
            sent: text.into(),
            whole: kind != Some(2),
            triggers: serde_json::from_value(triggers).unwrap_or_default(),
            capabilities,
            closed: Cell::new(false),
        })
    }

    pub fn can(&self, what: &str) -> bool {
        !matches!(self.capabilities[what], Value::Null | Value::Bool(false))
    }

    /// Tells the server what has changed since the last time.
    pub fn sync(&self, text: &Rope) {
        let text = text.to_string();
        let mut sent = self.sent.borrow_mut();
        let Some(edit) = difference(&sent, &text) else { return };
        let edit = if self.whole { DocumentEdit { range: None, text: text.clone() } } else { edit };
        *sent = text;
        let (task, path) = (self.task, self.path.clone());
        self.link.quiet(Request::ChangeDocument { task, path, edits: vec![edit] });
    }

    pub fn saved(&self) {
        self.link.quiet(Request::SavedDocument { task: self.task, path: self.path.clone() });
    }

    /// Other files can have changed too.
    pub fn look_again(&self) {
        self.link.quiet(Request::FilesChanged { task: self.task });
    }

    pub fn close(&self) {
        if !self.closed.replace(true) {
            self.link.quiet(Request::CloseDocument { task: self.task, path: self.path.clone() });
        }
    }

    /// Asks about the text as it is now. An answer of nothing is the default.
    pub fn ask<T: DeserializeOwned + Default + 'static>(
        &self,
        text: &Rope,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<T>> + use<T> {
        self.sync(text);
        let (task, path, method) = (self.task, self.path.clone(), method.to_owned());
        let answer = self.link.quiet(Request::AskLanguage { task, path, method, params });
        async move {
            match answer.recv().await? {
                Ok(Response::Answer(answer)) => {
                    Ok(serde_json::from_value::<Option<T>>(answer)?.unwrap_or_default())
                }
                Ok(_) => Err(anyhow!("the daemon gave another answer")),
                Err(problem) => Err(anyhow!(problem)),
            }
        }
    }

    pub fn ask_at<T: DeserializeOwned + Default + 'static>(
        &self,
        text: &Rope,
        offset: usize,
        method: &str,
        more: Value,
    ) -> impl Future<Output = Result<T>> + use<T> {
        let mut params = json!({ "position": to_server(text, offset) });
        if let (Value::Object(params), Value::Object(more)) = (&mut params, more) {
            params.extend(more);
        }
        self.ask(text, method, params)
    }
}

/// Every file that an edit changes. `None` if it also moves or deletes files.
pub fn files_of(edit: WorkspaceEdit) -> Option<BTreeMap<PathBuf, Vec<TextEdit>>> {
    let mut files = BTreeMap::<PathBuf, Vec<TextEdit>>::new();
    for (uri, edits) in edit.changes.unwrap_or_default() {
        files.entry(uri_file(uri.as_str())?).or_default().extend(edits);
    }
    let documents = match edit.document_changes {
        None => vec![],
        Some(DocumentChanges::Edits(edits)) => edits,
        Some(DocumentChanges::Operations(all)) => {
            let edit = |operation| match operation {
                DocumentChangeOperation::Edit(edit) => Some(edit),
                DocumentChangeOperation::Op(_) => None,
            };
            all.into_iter().map(edit).collect::<Option<_>>()?
        }
    };
    for document in documents {
        let edits = document.edits.into_iter().map(|edit| match edit {
            OneOf::Left(edit) => edit,
            OneOf::Right(annotated) => annotated.text_edit,
        });
        files.entry(uri_file(document.text_document.uri.as_str())?).or_default().extend(edits);
    }
    Some(files)
}

/// The editor owns its providers, so this shares one document.
#[derive(Clone)]
pub struct Provider(pub Rc<Document>);

impl HoverProvider for Provider {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<Hover>>> {
        let answer = self.0.ask_at::<Option<Hover>>(text, offset, "textDocument/hover", json!({}));
        let text = text.clone();
        cx.foreground_executor().spawn(async move {
            let mut hover = answer.await?;
            if let Some(range) = hover.as_mut().and_then(|hover| hover.range.as_mut()) {
                range_from_server(&text, range);
            }
            Ok(hover)
        })
    }
}

pub fn links(found: GotoDefinitionResponse) -> Vec<LocationLink> {
    let link = |place: lsp_types::Location| LocationLink {
        origin_selection_range: None,
        target_uri: place.uri,
        target_range: place.range,
        target_selection_range: place.range,
    };
    match found {
        GotoDefinitionResponse::Scalar(place) => vec![link(place)],
        GotoDefinitionResponse::Array(places) => places.into_iter().map(link).collect(),
        GotoDefinitionResponse::Link(links) => links,
    }
}

impl DefinitionProvider for Provider {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        let method = "textDocument/definition";
        let answer =
            self.0.ask_at::<Option<GotoDefinitionResponse>>(text, offset, method, json!({}));
        let text = text.clone();
        cx.foreground_executor().spawn(async move {
            let mut found = answer.await?.map(links).unwrap_or_default();
            for link in &mut found {
                if let Some(range) = &mut link.origin_selection_range {
                    range_from_server(&text, range);
                }
            }
            Ok(found)
        })
    }
}

/// Servers can know thousands, which nobody reads.
const MOST_COMPLETIONS: usize = 200;

impl CompletionProvider for Provider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        context: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        // The editor names what was typed, which need not be a trigger.
        let typed = context.trigger_character.filter(|typed| self.0.triggers.contains(typed));
        let context = match typed {
            Some(typed) => json!({ "triggerKind": 2, "triggerCharacter": typed }),
            None => json!({ "triggerKind": 1 }),
        };
        let more = json!({ "context": context });
        let method = "textDocument/completion";
        let answer = self.0.ask_at::<Option<CompletionResponse>>(text, offset, method, more);
        let text = text.clone();
        cx.foreground_executor().spawn(async move {
            let mut items = match answer.await? {
                Some(CompletionResponse::Array(items)) => items,
                Some(CompletionResponse::List(list)) => list.items,
                None => vec![],
            };
            let typed: String = {
                let before = text.slice(..offset).to_string();
                let word = |c: &char| c.is_alphanumeric() || *c == '_';
                let typed: Vec<_> = before.chars().rev().take_while(word).collect();
                typed.into_iter().rev().flat_map(char::to_lowercase).collect()
            };
            // Not every server leaves out what does not fit.
            items.retain(|item| {
                let name = item.filter_text.as_ref().unwrap_or(&item.label).to_lowercase();
                let mut letters = name.chars();
                typed.chars().all(|c| letters.any(|letter| letter == c))
            });
            items.sort_by(|a, b| {
                let starts = |item: &lsp_types::CompletionItem| {
                    item.filter_text
                        .as_ref()
                        .unwrap_or(&item.label)
                        .to_lowercase()
                        .starts_with(&typed)
                };
                let order = |item: &lsp_types::CompletionItem| {
                    item.sort_text.clone().unwrap_or_else(|| item.label.clone())
                };
                starts(b).cmp(&starts(a)).then_with(|| order(a).cmp(&order(b)))
            });
            items.truncate(MOST_COMPLETIONS);
            for item in &mut items {
                match &mut item.text_edit {
                    Some(CompletionTextEdit::Edit(edit)) => {
                        range_from_server(&text, &mut edit.range)
                    }
                    Some(CompletionTextEdit::InsertAndReplace(edit)) => {
                        range_from_server(&text, &mut edit.insert);
                        range_from_server(&text, &mut edit.replace);
                    }
                    None => {}
                }
                for edit in item.additional_text_edits.iter_mut().flatten() {
                    range_from_server(&text, &mut edit.range);
                }
            }
            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        // Not for what was pasted.
        let mut letters = new_text.chars();
        let (Some(letter), None) = (letters.next(), letters.next()) else { return false };
        letter == '_' || letter.is_alphanumeric() || self.0.triggers.iter().any(|t| t == new_text)
    }
}

/// Does what an action says, wherever that is.
pub type Change = Rc<dyn Fn(WorkspaceEdit, &mut Window, &mut App)>;

pub struct Actions {
    pub document: Rc<Document>,
    /// What is wrong in the file, as the server said it.
    pub problems: Rc<RefCell<Vec<lsp_types::Diagnostic>>>,
    pub change: Change,
}

impl CodeActionProvider for Actions {
    fn id(&self) -> SharedString {
        "language-server".into()
    }

    fn code_actions(
        &self,
        state: Entity<EditorState>,
        range: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let text = state.read(cx).text().clone();
        let (start, end) = (to_server(&text, range.start), to_server(&text, range.end));
        let problems = self.problems.borrow();
        let here = |problem: &&lsp_types::Diagnostic| {
            problem.range.start.line <= end.line && problem.range.end.line >= start.line
        };
        let here: Vec<_> = problems.iter().filter(here).collect();
        let params = json!({
            "range": { "start": start, "end": end }, "context": { "diagnostics": here },
        });
        let answer =
            self.document.ask::<Vec<CodeActionOrCommand>>(&text, "textDocument/codeAction", params);
        cx.foreground_executor().spawn(async move {
            // A command would let the server do what it likes.
            let action = |action| match action {
                CodeActionOrCommand::CodeAction(action)
                    if action.disabled.is_none() && action.command.is_none() =>
                {
                    Some(action)
                }
                _ => None,
            };
            Ok(answer.await?.into_iter().filter_map(action).collect())
        })
    }

    fn perform_code_action(
        &self,
        state: Entity<EditorState>,
        action: CodeAction,
        _: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let change = self.change.clone();
        if let Some(edit) = action.edit {
            change(edit, window, cx);
            return Task::ready(Ok(()));
        }
        let text = state.read(cx).text().clone();
        let action = serde_json::to_value(action).unwrap_or_default();
        let answer = self.document.ask::<Option<CodeAction>>(&text, "codeAction/resolve", action);
        window.spawn(cx, async move |cx| {
            let edit = answer.await?.and_then(|action| action.edit);
            let edit = edit.ok_or_else(|| anyhow!("the action changes nothing"))?;
            cx.update(|window, cx| change(edit, window, cx))
        })
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn columns_are_counted_as_servers_do() {
        let text = Rope::from("a\n😀ä = b\n");
        let offset = "a\n😀ä = ".len();
        assert_eq!(to_server(&text, offset), Position::new(1, 6));
        assert_eq!(from_server(&text, Position::new(1, 6)), Position::new(1, 5));
        // A server may name a place that is gone.
        assert_eq!(from_server(&text, Position::new(1, 99)).line, 1);
        assert_eq!(from_server(&text, Position::new(99, 0)).line, 2);
    }

    #[test]
    fn only_what_differs_is_sent() {
        let edit = |old: &str, new: &str| {
            let edit = difference(old, new).unwrap();
            let ((a, b), (c, d)) = edit.range.unwrap();
            let range = lsp_types::Range::new(Position::new(a, b), Position::new(c, d));
            assert_eq!(apply(old, &[TextEdit::new(range, edit.text.clone())]), new);
            edit.text
        };
        assert_eq!(edit("one\ntwo\n", "one\ntoo\n"), "o");
        assert_eq!(edit("aaa", "aaaa"), "a");
        assert_eq!(edit("aaaa", "aa"), "");
        assert_eq!(edit("", "x"), "x");
        // Both letters begin with the same byte, and end with the same one.
        assert_eq!(edit("x ä y", "x ö y"), "ö");
        assert_eq!(edit("😀1", "😁1"), "😁");
        assert_eq!(difference("a", "a"), None);
    }

    #[test]
    fn edits_that_move_files_are_refused_as_a_whole() {
        let edit = json!({ "range": { "start": { "line": 0, "character": 0 },
            "end": { "line": 0, "character": 0 } }, "newText": "x" });
        let file = if cfg!(windows) { "file:///C:/a.txt" } else { "file:///a.txt" };
        let change = json!({ "textDocument": { "uri": file, "version": 1 }, "edits": [edit] });
        let files = |edit| files_of(serde_json::from_value(edit).unwrap());
        assert_eq!(files(json!({ "changes": { file: [edit] } })).unwrap().len(), 1);
        assert_eq!(files(json!({ "documentChanges": [change] })).unwrap().len(), 1);
        let delete = json!({ "kind": "delete", "uri": file });
        assert_eq!(files(json!({ "documentChanges": [change, delete] })), None);
    }

    #[test]
    fn several_edits_keep_their_places() {
        let edit = |from: (u32, u32), to: (u32, u32), text: &str| {
            let range =
                lsp_types::Range::new(Position::new(from.0, from.1), Position::new(to.0, to.1));
            TextEdit::new(range, text.into())
        };
        let edits =
            [edit((1, 0), (1, 3), "2"), edit((0, 0), (0, 0), "x"), edit((0, 0), (0, 3), "1")];
        assert_eq!(apply("one\ntwo\n", &edits), "x1\n2\n");
    }
}

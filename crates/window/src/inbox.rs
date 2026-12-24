//! What needs the user, and what has finished, from every project.

use gpui_kit::{
    component::{ActiveTheme as _, Sizable as _, button::Button, h_flex, v_flex},
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{Message, Project, Request, SessionId, SessionInfo, State};

use crate::{
    model::{OverviewExt as _, clean, session_program, state_text},
    theme::state_color,
    workspace::Workspace,
};

/// Something in the inbox.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Entry {
    /// A message between agents, by its id.
    Held(u64),
    Session(SessionId),
}

impl Workspace {
    fn inbox_entries(&self) -> Vec<Entry> {
        let held = self.overview.held.iter().map(|message| Entry::Held(message.id));
        let sessions = self.overview.inbox().into_iter().map(|session| Entry::Session(session.id));
        held.chain(sessions).collect()
    }

    /// The marked entry, or the first one.
    fn marked(&self) -> Option<(usize, Entry)> {
        let entries = self.inbox_entries();
        let at = self.marked.and_then(|marked| entries.iter().position(|entry| *entry == marked));
        let at = at.unwrap_or(0);
        entries.get(at).map(|entry| (at, *entry))
    }

    /// Up and Down choose an entry, Enter goes to it, and a number gives the
    /// answer with that number.
    fn inbox_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let Some((at, entry)) = self.marked().filter(|_| !key.modifiers.modified()) else {
            return;
        };
        let move_to = |index: usize| {
            let entries = self.inbox_entries();
            entries.get(index.min(entries.len() - 1)).copied()
        };
        match (key.key.as_str(), entry) {
            ("up", _) => self.marked = move_to(at.saturating_sub(1)),
            ("down", _) => self.marked = move_to(at + 1),
            ("enter", Entry::Session(id)) => self.open_session(id, window, cx),
            ("enter", Entry::Held(id)) => {
                let held = self.overview.held.iter().find(|message| message.id == id);
                if let Some(to) = held.map(|message| message.to) {
                    self.open_session(to, window, cx);
                }
            }
            ("1", Entry::Held(id)) => self.release(id, true),
            ("2", Entry::Held(id)) => self.release(id, false),
            (_, Entry::Held(_)) => return,
            (number, Entry::Session(id)) => {
                let number = number.parse::<usize>().ok().and_then(|number| number.checked_sub(1));
                // The answer is for what is on the screen, so never for more
                // than the first request.
                let ask = self.overview.session(id).and_then(|session| session.asks.first());
                let answer = ask.and_then(|ask| Some((ask.request?, ask.options.get(number?)?)));
                let Some((request, option)) = answer else { return };
                self.answer(id, request, option.id.clone());
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn release(&self, message: u64, send: bool) {
        self.link.send(Request::Release { message, send });
    }

    /// Shows all of the text, because the user decides about all of it.
    fn held(&self, message: &Message, marked: bool, cx: &mut Context<Self>) -> AnyElement {
        let (id, theme) = (message.id, cx.theme());
        let project = Project::at(message.project.clone()).name();
        let who = format!("{} wants to prompt {}", message.sender, message.receiver);
        let steps = message.depth.saturating_sub(1);
        let times = if steps == 1 { "once".to_owned() } else { format!("{steps} times") };
        let why = match message.unattended {
            true => format!("{project} · {} acts without asking", message.receiver),
            false => format!("{project} · agents prompted each other {times} since your prompt"),
        };
        let button = |number, label: &'static str, send| {
            Button::new((label, id as usize))
                .label(format!("{number}  {label}"))
                .small()
                .outline()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.release(id, send);
                    cx.stop_propagation();
                }))
        };
        let buttons = [button(1, "Send", true), button(2, "Discard", false)];
        let text: Vec<_> = message.text.lines().map(|line| div().child(clean(line))).collect();
        v_flex()
            .id(("held", id as usize))
            .p_3()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(if marked { theme.ring } else { theme.border })
            .child(div().text_color(state_color(State::NeedsYou, cx)).child(clean(&who)))
            .child(div().text_color(theme.muted_foreground).child(clean(&why)))
            .child(v_flex().children(text))
            .child(h_flex().flex_wrap().gap_2().children(buttons))
            .into_any_element()
    }

    fn answer(&self, session: SessionId, request: u64, option: String) {
        self.link.send(Request::Answer { session, request, option });
    }

    fn entry(&self, session: &SessionInfo, marked: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = session.id;
        let color = state_color(session.state, cx);
        let theme = cx.theme();
        let place = self.overview.task(session.task).map_or(String::new(), |task| {
            let project = Project::at(task.project.clone()).name();
            format!("{project} · {}", self.overview.task_title(task))
        });
        let what = match session.asks.first() {
            Some(ask) => ask.title.clone(),
            None if session.state == State::NeedsYou => "It waits for an answer".into(),
            None => "It has finished".into(),
        };
        let ask = session.asks.first().and_then(|ask| Some((ask.request?, ask.options.clone())));
        let answers = ask.into_iter().flat_map(|(request, options)| {
            options.into_iter().enumerate().map(move |(at, option)| (at, request, option))
        });
        let answers = answers.map(|(at, request, option)| {
            Button::new(("answer", at))
                .label(format!("{}  {}", at + 1, option.name))
                .small()
                .outline()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.answer(id, request, option.id.clone());
                    cx.stop_propagation();
                }))
        });
        v_flex()
            .id(("entry", id as usize))
            .p_3()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(if marked { theme.ring } else { theme.border })
            .cursor_pointer()
            .hover(|entry| entry.bg(theme.secondary.opacity(0.4)))
            .on_click(cx.listener(move |this, _, window, cx| this.open_session(id, window, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_none().text_color(color).child(state_text(session.state)))
                    .child(div().flex_none().child(session_program(session)))
                    .child(
                        div().min_w_0().truncate().text_color(theme.muted_foreground).child(place),
                    ),
            )
            .child(div().line_clamp(3).child(what))
            .child(h_flex().flex_wrap().gap_2().children(answers))
            .into_any_element()
    }

    pub fn inbox_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let marked = self.marked().map(|(at, _)| at);
        let entries: Vec<AnyElement> = self
            .inbox_entries()
            .into_iter()
            .enumerate()
            .filter_map(|(at, entry)| {
                let marked = marked == Some(at);
                Some(match entry {
                    Entry::Held(id) => {
                        let held = self.overview.held.iter().find(|message| message.id == id)?;
                        self.held(held, marked, cx)
                    }
                    Entry::Session(id) => self.entry(self.overview.session(id)?, marked, cx),
                })
            })
            .collect();
        let empty = entries.is_empty();
        let muted = cx.theme().muted_foreground;
        v_flex()
            .id("inbox-view")
            .key_context("Inbox")
            .track_focus(&self.inbox_focus)
            .on_key_down(cx.listener(Self::inbox_key))
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .gap_2()
            .child(div().text_lg().child("Inbox"))
            .when(empty, |inbox| {
                inbox.child(div().text_color(muted).child("No agent needs you or has finished."))
            })
            .when(!empty, |inbox| {
                let help = "Up and Down to choose, Enter to go there, a number to answer";
                inbox.child(div().text_xs().text_color(muted).child(help))
            })
            .children(entries)
    }
}

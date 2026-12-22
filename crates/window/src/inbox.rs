//! What needs the user, and what has finished, from every project.

use gpui_kit::{
    component::{ActiveTheme as _, Sizable as _, button::Button, h_flex, v_flex},
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{Project, Request, SessionId, SessionInfo, State};

use crate::{
    model::{OverviewExt as _, session_program, state_text},
    theme::state_color,
    workspace::Workspace,
};

impl Workspace {
    /// The marked entry, or the first one.
    fn marked(&self) -> Option<(usize, SessionInfo)> {
        let inbox = self.overview.inbox();
        let at = self.marked.and_then(|id| inbox.iter().position(|session| session.id == id));
        let at = at.unwrap_or(0);
        inbox.get(at).map(|session| (at, (*session).clone()))
    }

    /// Up and Down choose an entry, Enter goes to it, and a number gives the
    /// answer with that number.
    fn inbox_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let Some((at, session)) = self.marked().filter(|_| !key.modifiers.modified()) else {
            return;
        };
        let move_to = |index: usize| {
            let inbox = self.overview.inbox();
            inbox.get(index.min(inbox.len() - 1)).map(|session| session.id)
        };
        match key.key.as_str() {
            "up" => self.marked = move_to(at.saturating_sub(1)),
            "down" => self.marked = move_to(at + 1),
            "enter" => self.open_session(session.id, window, cx),
            number => {
                let number = number.parse::<usize>().ok().and_then(|number| number.checked_sub(1));
                // The answer is for what is on the screen, so never for more
                // than the first request.
                let ask = session.asks.first();
                let answer = ask.and_then(|ask| Some((ask.request?, ask.options.get(number?)?)));
                let Some((request, option)) = answer else { return };
                self.answer(session.id, request, option.id.clone());
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn answer(&self, session: SessionId, request: u64, option: String) {
        self.link.send(Request::Answer { session, request, option });
    }

    fn entry(&self, session: &SessionInfo, marked: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = session.id;
        let color = state_color(session.state, cx);
        let theme = cx.theme();
        let place = self.overview.task(session.task).map_or(String::new(), |task| {
            let project = Project { path: task.project.clone() }.name();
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
        let sessions: Vec<SessionInfo> = self.overview.inbox().into_iter().cloned().collect();
        let empty = sessions.is_empty();
        let entries: Vec<_> = sessions
            .iter()
            .enumerate()
            .map(|(at, session)| self.entry(session, marked == Some(at), cx))
            .collect();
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

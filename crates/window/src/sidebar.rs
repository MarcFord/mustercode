//! Projects, their tasks, and how each task is doing.
//!
//! This is a view of its own so that it is drawn again only when it changes,
//! not for every line that a terminal prints.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{Overview, Standing, State, TaskId, TaskInfo};

use crate::{
    commands::{Command, Run, key_text},
    model::{OverviewExt as _, is_agent, session_program, state_text},
    theme::{state_color, state_dot},
    workspace::Workspace,
};

#[derive(Clone, PartialEq)]
pub struct Shown {
    pub overview: Rc<Overview>,
    pub task: Option<TaskId>,
    pub inbox: bool,
}

pub struct Sidebar {
    workspace: WeakEntity<Workspace>,
    shown: Shown,
}

impl Sidebar {
    pub fn new(workspace: WeakEntity<Workspace>, shown: Shown) -> Self {
        Self { workspace, shown }
    }

    pub fn show(&mut self, shown: Shown, cx: &mut Context<Self>) {
        if self.shown != shown {
            self.shown = shown;
            cx.notify();
        }
    }

    fn inbox_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.shown.overview.needing_you();
        let color =
            if count > 0 { state_color(State::NeedsYou, cx) } else { cx.theme().muted_foreground };
        let text = match count {
            0 => "Inbox".to_owned(),
            1 => "1 needs you".to_owned(),
            _ => format!("{count} need you"),
        };
        let keys = key_text(if count > 0 { Command::NextNeedsYou } else { Command::Inbox });
        let theme = cx.theme();
        h_flex()
            .id("inbox")
            .flex_none()
            .px_2()
            .py_1p5()
            .gap_2()
            .rounded_md()
            .cursor_pointer()
            .hover(|row| row.bg(theme.sidebar_accent.opacity(0.6)))
            .when(self.shown.inbox, |row| row.bg(theme.sidebar_accent))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(Run(Command::Inbox)), cx))
            .child(div().flex_none().size_2().rounded_full().bg(color))
            .child(div().flex_1().min_w_0().truncate().text_color(color).child(text))
            .children(keys.map(|keys| {
                div().flex_none().text_xs().text_color(theme.muted_foreground).child(keys)
            }))
    }

    fn task(&self, task: &TaskInfo, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let overview = &self.shown.overview;
        let id = task.id;
        let state = overview.task_state(id);
        let has_agent = overview.sessions_of(id).any(is_agent);
        let mut programs: Vec<String> = overview.sessions_of(id).map(session_program).collect();
        programs.dedup();
        let mut detail = programs.join(", ");
        if programs.is_empty() {
            detail = "Nothing is running".into();
        }
        if has_agent {
            detail = format!("{} · {detail}", state_text(state));
        }
        if let Some(merge) = &task.merge {
            let label = match (merge.standing, merge.checks) {
                (Standing::Open | Standing::Draft, Some(checks)) => {
                    format!("pipeline {}", checks.label())
                }
                _ => merge.standing.label().to_owned(),
            };
            detail = format!("!{} {label} · {detail}", merge.number);
        }
        let color = state_color(state, cx);
        let theme = cx.theme();
        let selected = self.shown.task == Some(id) && !self.shown.inbox;
        let quiet = matches!(state, State::Idle | State::Exited | State::Unknown);
        h_flex()
            .id(("task", id as usize))
            .items_start()
            .px_2()
            .py_1()
            .gap_2()
            .rounded_md()
            .cursor_pointer()
            .hover(|row| row.bg(theme.sidebar_accent.opacity(0.6)))
            .when(selected, |row| row.bg(theme.sidebar_accent))
            .on_click(cx.listener(move |this, _, window, cx| {
                let _ = this.workspace.update(cx, |workspace, cx| workspace.go_to(id, window, cx));
            }))
            .child(state_dot(state, cx).mt_1p5())
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().child(overview.task_title(task)))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(if quiet { theme.muted_foreground } else { color })
                            .child(detail),
                    ),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overview = self.shown.overview.clone();
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex().id("tasks").flex_1().min_h_0().overflow_y_scroll().gap_0p5();
        for (index, project) in overview.projects.iter().enumerate() {
            let path = project.path.clone();
            let heading = h_flex()
                .group("project")
                .px_2()
                .pt_3()
                .pb_1()
                .justify_between()
                .text_xs()
                .text_color(muted)
                .child(div().min_w_0().truncate().child(project.name()))
                .child(
                    Button::new(("new-in", index))
                        .label("+")
                        .ghost()
                        .xsmall()
                        .tooltip("New task in this project")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let path = path.clone();
                            let _ = this.workspace.update(cx, |workspace, cx| {
                                workspace.pick_agent(Some(path), window, cx);
                            });
                        })),
                );
            list = list.child(heading);
            for task in overview.tasks_of(&project.path) {
                list = list.child(self.task(task, cx));
            }
        }
        let hover = cx.theme().sidebar_accent.opacity(0.6);
        let button = |id: &'static str, label: &'static str, command: Command| {
            let keys = key_text(command);
            h_flex()
                .id(id)
                .px_2()
                .py_1()
                .justify_between()
                .rounded_md()
                .cursor_pointer()
                .text_sm()
                .hover(|row| row.bg(hover))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(Run(command)), cx);
                })
                .child(label)
                .children(keys.map(|keys| div().text_xs().text_color(muted).child(keys)))
        };
        v_flex()
            .size_full()
            .p_2()
            .gap_2()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(self.inbox_button(cx))
            .child(list)
            .child(
                v_flex()
                    .flex_none()
                    .child(button("new-task", "New task", Command::NewTask))
                    .child(button("palette", "All commands", Command::Palette)),
            )
    }
}

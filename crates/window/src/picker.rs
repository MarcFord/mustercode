//! A list to choose from that opens over the window: the command palette, new
//! tasks, projects, earlier prompts, names and confirmations.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, IndexPath,
        command::{Command as CommandList, CommandItem, CommandState},
        h_flex, v_flex,
    },
    *,
};

use crate::workspace::Workspace;

type Action = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;
/// Gets what the user has typed.
type Find = Rc<dyn Fn(&str, &mut Workspace, &mut Window, &mut Context<Workspace>) -> Vec<Choice>>;

#[derive(Clone)]
pub struct Choice {
    label: SharedString,
    /// On the right, such as keys or a project.
    detail: Option<SharedString>,
    action: Action,
}

impl Choice {
    pub fn new(
        label: impl Into<SharedString>,
        action: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> Self {
        Self { label: label.into(), detail: None, action: Rc::new(action) }
    }

    pub fn detail(mut self, detail: Option<impl Into<SharedString>>) -> Self {
        self.detail = detail.map(Into::into);
        self
    }

    fn row(&self) -> CommandItem {
        let (label, detail) = (self.label.clone(), self.detail.clone());
        CommandItem::new().label(label.clone()).child(move |_, cx| {
            let muted = cx.theme().muted_foreground;
            h_flex()
                .w_full()
                .justify_between()
                .gap_4()
                .child(div().min_w_0().truncate().child(label.clone()))
                .children(
                    detail
                        .clone()
                        .map(|detail| div().flex_none().text_xs().text_color(muted).child(detail)),
                )
        })
    }
}

pub struct Picker {
    pub title: SharedString,
    hint: SharedString,
    pub choices: Vec<Choice>,
    /// Without it, the list keeps the choices whose label matches.
    find: Option<Find>,
    state: Entity<CommandState>,
}

impl Picker {
    pub fn new(
        title: impl Into<SharedString>,
        hint: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let state = cx.new(|cx| CommandState::new(window, cx));
        Self { title: title.into(), hint: hint.into(), choices: vec![], find: None, state }
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = hint.into();
        self
    }

    pub fn choices(mut self, choices: Vec<Choice>) -> Self {
        self.choices = choices;
        self
    }

    /// Finds the choices each time the text changes, starting with this text.
    pub fn find(
        mut self,
        find: impl Fn(&str, &mut Workspace, &mut Window, &mut Context<Workspace>) -> Vec<Choice>
        + 'static,
    ) -> Self {
        self.find = Some(Rc::new(find));
        self
    }

    pub fn query(&self, cx: &App) -> SharedString {
        self.state.read(cx).query(cx)
    }

    pub fn set_query(&self, query: String, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.set_query(query, window, cx));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }
}

impl Workspace {
    pub fn open_picker(&mut self, picker: Picker, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_side(window, cx);
        picker.focus(window, cx);
        self.picker = Some(picker);
        self.update_picker(window, cx);
        cx.notify();
    }

    pub fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus_content(window, cx);
            cx.notify();
        }
    }

    /// Finds the choices again.
    pub fn update_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.picker else { return };
        let (Some(find), query) = (picker.find.clone(), picker.query(cx)) else { return };
        let choices = find(&query, self, window, cx);
        if let Some(picker) = &mut self.picker {
            picker.choices = choices;
        }
        cx.notify();
    }

    fn choose(&mut self, index: IndexPath, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.picker else { return };
        let Some(choice) = picker.choices.get(index.row).cloned() else { return };
        self.close_picker(window, cx);
        (choice.action)(self, window, cx);
    }

    pub fn picker_view(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let picker = self.picker.as_ref()?;
        let this = cx.weak_entity();
        let (on_confirm, on_query, on_cancel) = (this.clone(), this.clone(), this);
        let list = CommandList::new(&picker.state)
            .items(picker.choices.iter().map(Choice::row))
            .filterable(picker.find.is_none())
            .placeholder(picker.hint.clone())
            .bordered(false)
            .max_h(rems(24.))
            .on_confirm(move |index, window, cx| {
                let _ = on_confirm.update(cx, |this, cx| this.choose(index, window, cx));
            })
            .on_query(move |_, window, cx| {
                let _ = on_query.update(cx, |this, cx| this.update_picker(window, cx));
            })
            .on_cancel(move |window, cx| {
                let _ = on_cancel.update(cx, |this, cx| this.close_picker(window, cx));
            });
        let theme = cx.theme();
        let title = div().px_3().pt_2().text_xs().text_color(theme.muted_foreground);
        let panel = v_flex()
            .id("picker")
            .occlude()
            .w_full()
            .max_w(px(640.))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded_lg()
            .shadow_lg()
            .overflow_hidden()
            .child(title.child(picker.title.clone()))
            .child(list);
        let outside = cx.listener(|this, _: &MouseDownEvent, window, cx| {
            this.close_picker(window, cx);
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(theme.overlay)
                .flex()
                .justify_center()
                .items_start()
                .px_4()
                .pt(px(80.))
                .on_mouse_down(MouseButton::Left, outside)
                .child(panel.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())),
        )
    }
}

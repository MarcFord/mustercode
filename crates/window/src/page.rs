//! Something from GitHub or GitLab next to a task: an issue, a merge request, a
//! pipeline, a log, a page of the wiki, or a form to write a new one.
//!
//! It asks for its content when it is opened, when the user comes back to the
//! window and after each change. While it is only shown, it asks for nothing.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState},
        text::TextView,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use mustercode_protocol::{
    Check, CheckState, Checks, Discussion, Merge, Place, Post, Project, Proposal, Request,
    Response, Standing, TaskId, Thread, TopicChange, TopicId, TopicKind,
};

use crate::{
    commands::{Command, Run, key_text},
    link::Link,
    settings::TerminalFont,
    theme::check_color,
};

/// Coming back to the window sooner than this shows what is there already.
const FRESH: Duration = Duration::from_secs(20);
const STEP: f32 = 60.;

/// What a page is about.
#[derive(Clone, Debug, PartialEq)]
pub enum Subject {
    Topic(TopicId),
    /// The pipeline of the project's default branch.
    Pipeline,
    Log(Check),
    /// A file in our copy of the wiki.
    Wiki(PathBuf),
    NewIssue,
    /// With what it could say.
    NewMerge(TaskId, Proposal),
}

pub enum PageEvent {
    Open(Subject),
    /// Tell the user.
    Say(SharedString),
}

/// What the text that is being written is for.
#[derive(Clone)]
enum Writing {
    Nothing,
    Comment,
    /// The thread, and what to call it.
    Answer(String, SharedString),
    Form,
}

/// What was written on a page that is not shown any more.
pub struct Unsent {
    project: PathBuf,
    subject: Subject,
    writing: Writing,
    title: SharedString,
    text: SharedString,
    draft: bool,
}

impl Unsent {
    pub fn is_for(&self, project: &Path, subject: &Subject) -> bool {
        self.project == project && self.subject == *subject
    }
}

enum Content {
    Loading,
    Topic(Box<Discussion>),
    Checks(Checks),
    Lines(Rc<Vec<SharedString>>),
    Text(SharedString),
    Nothing,
}

pub struct Page {
    pub project: PathBuf,
    pub subject: Subject,
    link: Rc<Link>,
    content: Content,
    loaded: Option<Instant>,
    /// Counts requests, so that only the answer to the last one is shown.
    asked: usize,
    writing: Writing,
    title: Entity<InputState>,
    text: Entity<TextareaState>,
    draft: bool,
    focus: FocusHandle,
    list: ListState,
    lines: UniformListScrollHandle,
    _events: Vec<Subscription>,
}

impl EventEmitter<PageEvent> for Page {}

/// Markdown by an agent or by someone on the internet. A click opens only web
/// addresses. Images are not loaded: that would tell their server who reads this.
pub fn markdown(id: impl Into<ElementId>, text: impl Into<SharedString>) -> TextView {
    let text = links_for_images(text.into());
    let none = |_: &SharedUri| ImageSource::Custom(Arc::new(|_, _| None));
    TextView::markdown(id, text).selectable(true).image_source(none).on_link_click(
        |address, _, _, cx| {
            let lower = address.to_lowercase();
            if ["https://", "http://", "mailto:"].iter().any(|start| lower.starts_with(start)) {
                cx.open_url(address);
            }
        },
    )
}

/// A link in place of each image, except in code.
fn links_for_images(text: SharedString) -> SharedString {
    if !text.contains("![") && !text.contains("<img") {
        return text;
    }
    let mut in_code = false;
    let line = |line: &str| {
        let fence = line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~");
        in_code ^= fence;
        if fence || in_code { line.to_owned() } else { links_in_line(line) }
    };
    text.split_inclusive('\n').map(line).collect::<String>().into()
}

fn links_in_line(line: &str) -> String {
    let mut shown = String::new();
    let mut rest = line;
    while let Some(at) = [rest.find("!["), rest.find("<img")].into_iter().flatten().min() {
        let (before, image) = rest.split_at(at);
        shown += before;
        // An odd number of these means that this is in code, and `vec![` is too.
        let code = shown.matches('`').count() % 2 == 1 || before.ends_with(char::is_alphanumeric);
        let found = if code { None } else { image_link(image) };
        let (link, length) = found.unwrap_or_else(|| (image[..2].to_owned(), 2));
        shown += &link;
        rest = &image[length..];
    }
    shown + rest
}

/// The link for an image at the start of a text, and the length of the image.
fn image_link(text: &str) -> Option<(String, usize)> {
    if let Some(after) = text.strip_prefix("![") {
        let (name, address) = after.split_once("](")?;
        let name = if name.is_empty() { String::new() } else { format!(": {name}") };
        // The address stays as it is.
        (!name.contains(['[', ']'])).then_some(())?;
        return Some((format!("[Image{name}]("), text.len() - address.len()));
    }
    let end = text.find('>')? + 1;
    let source = text[..end].split_once("src=")?.1;
    let quote = source.chars().next().filter(|first| matches!(first, '"' | '\''))?;
    let address = source[1..].split(quote).next()?;
    Some((format!("[Image]({address})"), end))
}

/// Such as "3 h ago".
fn ago(time: u64) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let minutes = now.as_secs().saturating_sub(time) / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} h ago", minutes / 60),
        1440..2880 => "yesterday".into(),
        2880..86_400 => format!("{} days ago", minutes / 1440),
        86_400..1_051_200 => format!("{} months ago", minutes / 43_800),
        _ => format!("{} years ago", minutes / 525_600),
    }
}

fn place_text(place: &Place) -> String {
    match place.line {
        Some(line) => format!("{}:{line}", place.path),
        None => format!("{}, on a line that has changed", place.path),
    }
}

/// One line that tells threads apart.
pub fn thread_label(thread: &Thread) -> String {
    let post = thread.posts.first();
    let author = post.map_or("", |post| post.author.as_str());
    let text = post.and_then(|post| post.text.lines().next()).unwrap_or_default();
    let place = thread.place.as_ref().map(|place| format!("{} · ", place_text(place)));
    format!("{}{author}: {text}", place.unwrap_or_default())
}

impl Page {
    pub fn new(
        project: PathBuf,
        subject: Subject,
        link: Rc<Link>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let text = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(3, 14).placeholder("Write in Markdown")
        });
        let mut writing = Writing::Nothing;
        match &subject {
            Subject::NewIssue => writing = Writing::Form,
            Subject::NewMerge(_, proposal) => {
                writing = Writing::Form;
                title.update(cx, |title, cx| title.set_value(&proposal.title, window, cx));
                text.update(cx, |text, cx| text.set_value(&proposal.text, window, cx));
            }
            _ => {}
        }
        let events = vec![
            cx.subscribe_in(&text, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { secondary: true, .. } => this.send(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
            cx.subscribe_in(&title, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { secondary: true, .. } => this.send(window, cx),
                InputEvent::PressEnter { .. } => this.text.focus_handle(cx).focus(window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        ];
        let mut this = Self {
            project,
            subject,
            link,
            content: Content::Loading,
            loaded: None,
            asked: 0,
            writing,
            title,
            text,
            draft: false,
            focus: cx.focus_handle(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            lines: UniformListScrollHandle::new(),
            _events: events,
        };
        this.refresh(cx);
        this
    }

    /// What would be lost with this page.
    pub fn unsent(&self, cx: &App) -> Option<Unsent> {
        let (title, text) = (self.title.read(cx).value(), self.text.read(cx).value());
        let empty = title.trim().is_empty() && text.trim().is_empty();
        (!empty).then(|| Unsent {
            project: self.project.clone(),
            subject: self.subject.clone(),
            writing: self.writing.clone(),
            title,
            text,
            draft: self.draft,
        })
    }

    pub fn write_on(&mut self, unsent: Unsent, window: &mut Window, cx: &mut Context<Self>) {
        self.title.update(cx, |title, cx| title.set_value(unsent.title, window, cx));
        self.text.update(cx, |text, cx| text.set_value(unsent.text, window, cx));
        (self.writing, self.draft) = (unsent.writing, unsent.draft);
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.writing {
            Writing::Nothing => self.focus.focus(window, cx),
            Writing::Form => self.title.focus_handle(cx).focus(window, cx),
            _ => self.text.focus_handle(cx).focus(window, cx),
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        let handles = [self.focus.clone(), self.title.focus_handle(cx), self.text.focus_handle(cx)];
        handles.iter().any(|handle| handle.contains_focused(window, cx))
    }

    pub fn discussion(&self) -> Option<&Discussion> {
        match &self.content {
            Content::Topic(found) => Some(found),
            _ => None,
        }
    }

    pub fn topic(&self) -> Option<TopicId> {
        match self.subject {
            Subject::Topic(id) => Some(id),
            _ => None,
        }
    }

    pub fn merge(&self) -> Option<&Merge> {
        self.discussion()?.merge.as_ref()
    }

    /// The jobs that are shown.
    pub fn checks(&self) -> &[Check] {
        match (&self.content, &self.subject) {
            (Content::Checks(checks), _) => &checks.list,
            (_, Subject::Log(check)) => std::slice::from_ref(check),
            _ => self.merge().map_or(&[], |merge| &merge.checks.list),
        }
    }

    // Loading

    /// The user has come back, so something can have happened.
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        if self.loaded.is_none_or(|time| time.elapsed() > FRESH) {
            self.refresh(cx);
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let request = match &self.subject {
            Subject::Topic(topic) => Request::Topic { project, topic: *topic },
            Subject::Pipeline => Request::Checks { project, branch: None },
            Subject::Log(Check { id: Some(id), .. }) => {
                Request::CheckLog { project, check: id.clone() }
            }
            Subject::Wiki(file) => {
                self.content = match std::fs::read_to_string(file) {
                    Ok(text) => Content::Text(text.into()),
                    Err(error) => Content::Text(format!("Could not read it: {error}").into()),
                };
                return cx.notify();
            }
            Subject::Log(_) | Subject::NewIssue | Subject::NewMerge(..) => {
                self.content = Content::Nothing;
                return;
            }
        };
        self.asked += 1;
        self.loaded = Some(Instant::now());
        let (this, asked) = (cx.weak_entity(), self.asked);
        self.link.ask(request, move |answer, _, cx| {
            let _ = this.update(cx, |this, cx| {
                if this.asked == asked {
                    this.show(answer, cx);
                }
            });
        });
    }

    fn show(&mut self, answer: Response, cx: &mut Context<Self>) {
        let first = matches!(self.content, Content::Loading);
        self.content = match answer {
            Response::Discussion(found) => {
                let count = found.threads.len() + 1;
                let old = self.list.item_count();
                match old {
                    0 => self.list.reset(count),
                    // Keeps the place where the user is reading.
                    _ => self.list.splice(0..old, count),
                }
                Content::Topic(found)
            }
            Response::Checks(checks) => Content::Checks(checks),
            Response::Text(log) => {
                let lines: Vec<SharedString> = log.lines().map(|l| l.to_owned().into()).collect();
                if first && !lines.is_empty() {
                    // What went wrong is at the end.
                    self.lines.scroll_to_item(lines.len() - 1, ScrollStrategy::Bottom);
                }
                Content::Lines(Rc::new(lines))
            }
            _ => return,
        };
        cx.notify();
    }

    // Changing

    /// Sends a change, and shows what is there after it.
    pub fn change(&mut self, change: TopicChange, cx: &mut Context<Self>) {
        let Some(topic) = self.topic() else { return };
        let request = Request::ChangeTopic { project: self.project.clone(), topic, change };
        self.then_refresh(request, cx);
    }

    pub fn then_refresh(&mut self, request: Request, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        self.link.ask(request, move |_, _, cx| {
            let _ = this.update(cx, |this, cx| this.refresh(cx));
        });
    }

    pub fn write_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.topic().is_some() {
            self.write(Writing::Comment, window, cx);
        }
    }

    pub fn write_answer(&mut self, thread: &Thread, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = &thread.id {
            let label = thread_label(thread).into();
            self.write(Writing::Answer(id.clone(), label), window, cx);
        }
    }

    fn write(&mut self, writing: Writing, window: &mut Window, cx: &mut Context<Self>) {
        self.writing = writing;
        self.focus(window, cx);
        cx.notify();
    }

    fn stop_writing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_here = self.text.focus_handle(cx).is_focused(window);
        self.writing = Writing::Nothing;
        if was_here {
            self.focus(window, cx);
        }
        cx.notify();
    }

    /// Sends what was written. It stays until it has arrived.
    fn send(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().trim().to_owned();
        let project = self.project.clone();
        let change = match &self.writing {
            Writing::Nothing => return,
            Writing::Form => return self.send_form(text, cx),
            Writing::Comment => TopicChange::Comment(text.clone()),
            Writing::Answer(thread, _) => {
                TopicChange::Reply { thread: thread.clone(), text: text.clone() }
            }
        };
        let Some(topic) = self.topic().filter(|_| !text.is_empty()) else { return };
        let this = cx.weak_entity();
        let request = Request::ChangeTopic { project, topic, change };
        self.link.ask(request, move |_, window, cx| {
            let _ = this.update(cx, |this, cx| {
                if this.text.read(cx).value().trim() == text {
                    this.text.update(cx, |text, cx| text.set_value("", window, cx));
                    this.stop_writing(window, cx);
                }
                this.refresh(cx);
            });
        });
    }

    fn send_form(&mut self, text: String, cx: &mut Context<Self>) {
        let title = self.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            return cx.emit(PageEvent::Say("It needs a title".into()));
        }
        let request = match &self.subject {
            Subject::NewIssue => Request::NewIssue { project: self.project.clone(), title, text },
            Subject::NewMerge(task, _) => {
                let proposal = Proposal { title, text };
                Request::Propose { task: *task, proposal, draft: self.draft }
            }
            _ => return,
        };
        let this = cx.weak_entity();
        self.link.ask(request, move |answer, window, cx| {
            let Response::Topic(made) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                this.title.update(cx, |title, cx| title.set_value("", window, cx));
                this.text.update(cx, |text, cx| text.set_value("", window, cx));
                cx.emit(PageEvent::Open(Subject::Topic(made)));
            });
        });
    }

    /// Ends what the user is writing, or `false` if there is nothing. The text
    /// stays, in case that was not meant.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.writing {
            Writing::Nothing => return false,
            Writing::Form => self.focus.focus(window, cx),
            _ => {
                self.writing = Writing::Nothing;
                self.focus(window, cx);
                cx.notify();
            }
        }
        true
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let page = 8. * STEP;
        let distance = match event.keystroke.key.as_str() {
            "down" => STEP,
            "up" => -STEP,
            "pagedown" | "space" => page,
            "pageup" => -page,
            "home" => f32::MIN / 4.,
            "end" => f32::MAX / 4.,
            _ => return,
        };
        if matches!(self.content, Content::Lines(_)) {
            let scroll = self.lines.0.borrow().base_handle.clone();
            let mut offset = scroll.offset();
            let lowest = -scroll.max_offset().y;
            offset.y = (offset.y - px(distance)).clamp(lowest, px(0.));
            scroll.set_offset(offset);
        } else {
            self.list.scroll_by(px(distance));
        }
        cx.stop_propagation();
        cx.notify();
    }

    // Drawing

    fn name(&self) -> String {
        match &self.subject {
            Subject::Topic(id) if id.kind == TopicKind::Issue => format!("Issue {id}"),
            // GitHub has its own name for it.
            Subject::Topic(id)
                if self.discussion().is_some_and(|found| found.topic.url.contains("/pull/")) =>
            {
                format!("Pull request #{}", id.number)
            }
            Subject::Topic(id) => format!("Merge request {id}"),
            Subject::Pipeline => "Pipeline".into(),
            Subject::Log(check) => format!("Log of {}", check.name),
            Subject::Wiki(file) => page_name(file),
            Subject::NewIssue => "New issue".into(),
            Subject::NewMerge(..) => "New merge request".into(),
        }
    }

    fn top(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut buttons = Vec::new();
        let mut add = |id, label: &'static str, command| buttons.push(button(id, label, command));
        match &self.subject {
            Subject::Topic(id) => {
                let open = self.discussion().is_some_and(|found| found.topic.standing.is_open());
                let draft =
                    self.discussion().is_some_and(|found| found.topic.standing == Standing::Draft);
                let may_merge = self.merge().is_some_and(|merge| !merge.ways.is_empty());
                if open {
                    let issue = id.kind == TopicKind::Issue;
                    let label = if issue { "Start a task" } else { "Check it out" };
                    add("start-topic", label, Command::StartTopic);
                    if !issue {
                        add("approve", "Approve", Command::Approve);
                    }
                }
                if draft {
                    add("ready", "Mark as ready", Command::Ready);
                } else if open && may_merge {
                    add("merge", "Merge", Command::MergeTopic);
                }
            }
            Subject::Log(_) => {
                add("brief", "Give it to an agent", Command::BriefCheck);
                add("run-again", "Run it again", Command::RunCheck);
            }
            Subject::Wiki(_) => add("edit", "Edit", Command::EditWiki),
            _ => {}
        }
        if !matches!(self.subject, Subject::Wiki(_) | Subject::NewIssue | Subject::NewMerge(..)) {
            add("browse", "In the browser", Command::Browse);
        }
        h_flex()
            .flex_none()
            .w_full()
            .flex_wrap()
            .p_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().min_w(px(80.)).px_2().text_sm().truncate().child(format!(
                "{} · {}",
                self.name(),
                Project { path: self.project.clone() }.name()
            )))
            .children(buttons)
            .child(button("close-page", "✕", Command::CloseSide).ghost())
    }

    fn check_row(&self, index: usize, check: &Check, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let color = check_color(check.state, cx);
        let group = check.group.as_ref().map(|group| format!("{group} / ")).unwrap_or_default();
        let has_log = check.id.is_some();
        let (id, url) = (check.clone(), check.url.clone());
        h_flex()
            .id(("check", index))
            .gap_2()
            .px_1()
            .rounded_sm()
            .text_sm()
            .cursor_pointer()
            .hover(|row| row.bg(theme.secondary.opacity(0.5)))
            .child(div().flex_none().size_2().rounded_full().bg(color))
            .child(div().min_w_0().truncate().child(format!("{group}{}", check.name)))
            .child(div().flex_none().text_xs().text_color(theme.muted_foreground).child(
                if check.optional && check.state == CheckState::Failed {
                    "failed, but may".into()
                } else {
                    SharedString::from(check.state.label())
                },
            ))
            .on_click(cx.listener(move |_, _, _, cx| match &url {
                _ if has_log => cx.emit(PageEvent::Open(Subject::Log(id.clone()))),
                Some(url) if url.starts_with("https://") => cx.open_url(url),
                _ => {}
            }))
            .into_any_element()
    }

    fn checks_view(&self, checks: &Checks, all: bool, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let Some(state) = checks.state else {
            return div().text_sm().text_color(muted).child("There is no pipeline.");
        };
        let calm = |check: &Check| {
            matches!(check.state, CheckState::Passed | CheckState::Skipped | CheckState::Manual)
        };
        let shown = checks.list.iter().enumerate().filter(|(_, check)| all || !calm(check));
        let rows: Vec<_> = shown.map(|(at, check)| self.check_row(at, check, cx)).collect();
        let passed = checks.list.iter().filter(|check| check.state == CheckState::Passed).count();
        let mut text = format!("Pipeline: {}", state.label());
        if passed > 0 && !all {
            text += &format!(" · {passed} jobs passed");
        }
        v_flex()
            .gap_0p5()
            .child(div().text_sm().text_color(check_color(state, cx)).child(text))
            .children(rows)
    }

    fn post(&self, id: (&'static str, usize), post: &Post, cx: &App) -> Div {
        let head = format!("{} · {}", post.author, ago(post.time));
        v_flex()
            .gap_1()
            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(head))
            .child(markdown(id, post.text.clone()))
    }

    fn head(&self, found: &Discussion, cx: &mut Context<Self>) -> AnyElement {
        let topic = &found.topic;
        let theme = cx.theme();
        let (muted, warning) = (theme.muted_foreground, theme.warning);
        let mut line = format!("{} · {}", topic.standing.label(), topic.author);
        line += &format!(" · {}", ago(found.time));
        if !topic.labels.is_empty() {
            line += &format!(" · {}", topic.labels.join(", "));
        }
        let merge = found.merge.as_ref().map(|merge| {
            let approved = if merge.approved { " · approved" } else { "" };
            let branches = format!("{} into {}{approved}", merge.from, merge.into);
            let obstacle =
                merge.obstacle.as_ref().map(|why| format!("Cannot be merged now: {why}"));
            v_flex()
                .gap_1()
                .child(div().text_sm().text_color(muted).child(branches))
                .children(obstacle.map(|text| div().text_sm().text_color(warning).child(text)))
                .child(self.checks_view(&merge.checks, false, cx))
        });
        let text = match found.text.is_empty() {
            true => "*Nothing is written here.*".to_owned(),
            false => found.text.clone(),
        };
        let head = v_flex()
            .w_full()
            .min_w_0()
            .p_3()
            .gap_3()
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(topic.title.clone()))
            .child(div().text_sm().text_color(muted).child(line))
            .children(merge)
            .child(markdown("topic-text", text))
            .when(found.cut, |view| {
                let text = "There are more comments than these. See the rest in the browser.";
                view.child(div().text_sm().text_color(warning).child(text))
            });
        // As wide as the page. Without this, long lines would not be broken.
        div().w_full().child(head).into_any_element()
    }

    fn thread(&self, index: usize, thread: &Thread, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let resolved = thread.resolved == Some(true);
        let place = thread.place.as_ref().map(|place| {
            let end = if resolved { " · resolved" } else { "" };
            let text = format!("{}{end}", place_text(place));
            div().text_xs().text_color(theme.muted_foreground).child(text)
        });
        // A resolved one is only shown in short.
        let count = if resolved { 1 } else { thread.posts.len() };
        let posts = thread.posts.iter().take(count).enumerate();
        // Ids have two parts, so the posts are counted through all threads.
        let posts: Vec<_> =
            posts.map(|(at, post)| self.post(("post", index * 1000 + at), post, cx)).collect();
        let answer = thread.id.is_some().then(|| {
            let label = if resolved { "Open it again" } else { "Resolve" };
            let resolve = Button::new(("resolve", index)).label(label).xsmall().ghost();
            let reply = Button::new(("reply", index)).label("Answer").xsmall().ghost();
            h_flex()
                .gap_1()
                .child(reply.on_click(cx.listener(move |this, _, window, cx| {
                    let found = this.discussion().and_then(|found| found.threads.get(index));
                    if let Some(thread) = found.cloned() {
                        this.write_answer(&thread, window, cx);
                    }
                })))
                .when(thread.resolved.is_some(), |row| {
                    row.child(resolve.on_click(cx.listener(move |this, _, _, cx| {
                        let found = this.discussion().and_then(|found| found.threads.get(index));
                        if let Some(change) = found.and_then(resolve_change) {
                            this.change(change, cx);
                        }
                    })))
                })
        });
        let frame = v_flex()
            .p_2()
            .gap_2()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .when(resolved, |view| view.opacity(0.6));
        div()
            .px_3()
            .pb_3()
            .child(frame.children(place).children(posts).children(answer))
            .into_any_element()
    }

    fn item(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(found) = self.discussion() else { return div().into_any_element() };
        match index.checked_sub(1) {
            None => self.head(found, cx),
            Some(at) => match found.threads.get(at) {
                Some(thread) => self.thread(at, thread, cx),
                None => div().into_any_element(),
            },
        }
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.content {
            Content::Loading => div().p_3().text_color(muted).child("Loading…").into_any_element(),
            Content::Topic(_) => {
                list(self.list.clone(), cx.processor(Self::item)).size_full().into_any_element()
            }
            Content::Checks(checks) => div()
                .id("checks")
                .size_full()
                .overflow_y_scroll()
                .p_3()
                .child(self.checks_view(checks, true, cx))
                .into_any_element(),
            Content::Lines(lines) if lines.is_empty() => {
                div().p_3().text_color(muted).child("The log is empty.").into_any_element()
            }
            Content::Lines(lines) => {
                let font = cx.global::<TerminalFont>();
                let (family, size) = (font.family.clone(), px(font.size));
                let longest = (0..lines.len()).max_by_key(|at| lines[*at].len());
                let lines = lines.clone();
                let rows = uniform_list("log", lines.len(), move |range, _, _| {
                    range
                        .map(|at| div().px_3().whitespace_nowrap().child(lines[at].clone()))
                        .collect()
                });
                rows.track_scroll(&self.lines)
                    .with_width_from_item(longest)
                    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                    .size_full()
                    .font_family(family)
                    .text_size(size)
                    .into_any_element()
            }
            Content::Text(text) => div()
                .id("wiki-text")
                .size_full()
                .p_3()
                .child(markdown("wiki", text.clone()).scrollable(true))
                .into_any_element(),
            Content::Nothing => div().into_any_element(),
        }
    }

    fn form(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_merge = matches!(self.subject, Subject::NewMerge(..));
        let label = if is_merge { "Push and open it" } else { "Create the issue" };
        let empty = self.title.read(cx).value().trim().is_empty();
        let make = Button::new("make").label(label).small().primary().disabled(empty);
        let draft = if self.draft { "It is a draft ✓" } else { "Make it a draft" };
        let draft = Button::new("draft").label(draft).small().ghost();
        let note = "Everyone who can see the project can read it.";
        v_flex()
            .p_3()
            .gap_3()
            .child(Input::new(&self.title))
            .child(Textarea::new(&self.text))
            .child(
                h_flex()
                    .gap_2()
                    .child(make.on_click(cx.listener(|this, _, window, cx| this.send(window, cx))))
                    .when(is_merge, |row| {
                        row.child(draft.on_click(cx.listener(|this, _, _, cx| {
                            this.draft = !this.draft;
                            cx.notify();
                        })))
                    }),
            )
            .child(div().text_xs().text_color(cx.theme().muted_foreground).child(note))
    }

    /// The place to write in, or how to get there.
    fn bottom(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let topic = self.topic()?;
        let row = v_flex()
            .flex_none()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border);
        let label = match &self.writing {
            Writing::Comment => "New comment".into(),
            Writing::Answer(_, label) => SharedString::from(format!("Answer to {label}")),
            Writing::Nothing | Writing::Form => {
                let open = self.discussion().map_or(0, |found| {
                    found.threads.iter().filter(|t| t.resolved == Some(false)).count()
                });
                let give = "Give the open threads to an agent";
                return Some(
                    row.child(
                        h_flex()
                            .gap_2()
                            .child(button("comment", "Comment", Command::WriteComment))
                            .when(open > 0 && topic.kind == TopicKind::Merge, |row| {
                                row.child(button("threads", give, Command::BriefThreads))
                            }),
                    ),
                );
            }
        };
        let empty = self.text.read(cx).value().trim().is_empty();
        let send = Button::new("send").label("Send").small().primary().disabled(empty);
        let cancel = Button::new("cancel").label("Cancel").small().ghost();
        let muted = cx.theme().muted_foreground;
        Some(
            row.child(div().text_xs().text_color(muted).truncate().child(label))
                .child(Textarea::new(&self.text))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            send.on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                        )
                        .child(cancel.on_click(cx.listener(|this, _, window, cx| {
                            this.cancel(window, cx);
                        }))),
                ),
        )
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = matches!(self.writing, Writing::Form);
        // Only here is a letter a command. Where text is written it is not.
        let body = div()
            .id("page-body")
            .key_context("PageBody")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex_1()
            .min_h_0()
            .w_full()
            .child(self.body(cx));
        v_flex()
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if !this.cancel(window, cx) {
                    cx.propagate();
                }
            }))
            .size_full()
            .bg(cx.theme().background)
            .child(self.top(cx))
            .when(form, |view| view.child(self.form(cx)))
            .child(body)
            .children(self.bottom(cx))
    }
}

/// What resolving a thread, or opening it again, is.
pub fn resolve_change(thread: &Thread) -> Option<TopicChange> {
    let (thread, resolved) = (thread.id.clone()?, !thread.resolved?);
    Some(TopicChange::Resolve { thread, resolved })
}

/// The wikis write a page's name with "-" for each space.
pub fn page_name(file: &Path) -> String {
    file.with_extension("").file_name().unwrap_or_default().to_string_lossy().replace('-', " ")
}

fn button(id: &'static str, label: &'static str, command: Command) -> Button {
    let button = Button::new(id).label(label).small().outline();
    let button = button.on_click(move |_, window, cx| {
        window.dispatch_action(Box::new(Run(command)), cx);
    });
    match key_text(command) {
        Some(keys) => button.tooltip(keys),
        None => button,
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn images_become_links() {
        let shown = |text: &'static str| links_for_images(text.into()).to_string();
        assert_eq!(shown("a ![b](https://c/d) e"), "a [Image: b](https://c/d) e");
        assert_eq!(
            shown("![](x)\n<img width=\"9\" src=\"https://c\">"),
            "[Image](x)\n[Image](https://c)"
        );
        for same in ["`![b](c)`", "```\n![b](c)\n```", "vec![1](2)", "![ no", "<img é", "a <img>"]
        {
            assert_eq!(shown(same), same);
        }
    }

    #[test]
    fn times_are_short() {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        let texts = [5, 60 * 7, 3600 * 5, 86_400 * 3, 86_400 * 80, 86_400 * 800]
            .map(|seconds| ago(now - seconds));
        let expected =
            ["just now", "7 min ago", "5 h ago", "3 days ago", "2 months ago", "2 years ago"];
        assert_eq!(texts, expected);
    }
}

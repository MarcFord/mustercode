//! The window as a user has it, with the test in the daemon's place.

// The window library has a "test" of its own.
use core::prelude::v1::test;
use std::{path::PathBuf, rc::Rc, sync::mpsc};

use gpui_kit::{test::TestWindowExt as _, *};
use mustercode_protocol::{
    About, Against, Agent, Ask, Call, Changes, Check, CheckState, Checks, Comment, Content,
    Discussion, Event, Extension, Fate, Frame, Item, Kind, Leftover, Merge, MergeWay, Message,
    Overview, PastPrompt, PermissionOption, Post, Proposal, Request, Response, Review,
    Run as Cells, Search, ServerMessage, SessionId, SessionInfo, Standing, State, Style, TaskMerge,
    Thread, Topic, TopicChange, TopicId, TopicKind, Transcript, Unfinished, Worktree,
};

use crate::{
    commands::{self, Command, Run},
    link::{FromDaemon, Link},
    model::tests::{overview, session},
    settings::{Settings, ThemeChoice},
    theme,
    workspace::Workspace,
};

struct Test {
    calls: mpsc::Receiver<Call>,
    messages: async_channel::Sender<FromDaemon>,
    workspace: Entity<Workspace>,
    window: AnyWindowHandle,
}

impl Test {
    fn new(overview: Overview, cx: &mut TestAppContext) -> Self {
        let (link, calls, messages, received) = Link::unconnected();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            commands::bind_keys(cx);
            let settings = Settings { theme: ThemeChoice::TokyoNight, ..Settings::default() };
            settings.apply(cx);
            let options = WindowOptions::default();
            gpui_kit::open_window(options, cx, move |window, cx| {
                theme::follow(settings, window, cx);
                cx.new(|cx| Workspace::new(link, received, None, window, cx))
            })
        });
        cx.run_until_parked();
        let (window, workspace) = cx.foreground_executor().block_test(window).unwrap();
        let test = Self { calls, messages, workspace, window };
        cx.update_window(window, |_, window, _| window.activate_window()).unwrap();
        test.send(overview, cx);
        test
    }

    fn message(&self, message: ServerMessage, cx: &mut TestAppContext) {
        self.messages.try_send(FromDaemon::Message(message)).ok().unwrap();
        cx.run_until_parked();
        cx.update_window(self.window, |_, window, cx| window.render_frame(cx)).unwrap();
        cx.run_until_parked();
    }

    fn send(&self, overview: Overview, cx: &mut TestAppContext) {
        self.message(ServerMessage::Event(Event::Overview(overview)), cx);
    }

    fn content(&self, session: SessionId, content: Content, cx: &mut TestAppContext) {
        self.message(ServerMessage::Event(Event::Content { session, content }), cx);
    }

    /// What the window has asked for since the last time.
    fn asked(&self) -> Vec<Request> {
        self.calls.try_iter().map(|call| call.request).collect()
    }

    /// Answers the last request that fits.
    fn answer(&self, fits: impl Fn(&Request) -> bool, answer: Response, cx: &mut TestAppContext) {
        let call = self.calls.try_iter().filter(|call| fits(&call.request)).last();
        let id = call.expect("the window asked").id;
        self.message(ServerMessage::Reply { id, result: Ok(answer) }, cx);
    }

    fn press(&self, keys: &str, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| window.press(keys, cx)).unwrap();
        cx.run_until_parked();
    }

    fn type_text(&self, text: &str, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| window.input(text, cx)).unwrap();
        cx.run_until_parked();
    }

    fn run(&self, command: Command, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            window.dispatch_action(Box::new(Run(command)), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn looking(&self) -> Vec<Option<SessionId>> {
        let look = |request| match request {
            Request::Look { session } => Some(session),
            _ => None,
        };
        self.asked().into_iter().filter_map(look).collect()
    }
}

fn three() -> Overview {
    overview(vec![
        session(1, 1, State::Idle),
        session(2, 1, State::Working),
        session(3, 2, State::Idle),
    ])
}

fn acp(id: SessionId, state: State) -> SessionInfo {
    SessionInfo { kind: Kind::Acp, ..session(id, 1, state) }
}

fn inputs(requests: Vec<Request>) -> String {
    let data = |request| match request {
        Request::Input { data, .. } => Some(data),
        _ => None,
    };
    requests.into_iter().filter_map(data).collect()
}

#[gpui_kit::test]
fn only_what_is_shown_is_attached(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    let asked = test.asked();
    assert!(asked.contains(&Request::Attach { session: 1 }));
    assert!(!asked.contains(&Request::Attach { session: 3 }));

    test.run(Command::NextTask, cx);
    let asked = test.asked();
    assert!(asked.contains(&Request::Attach { session: 3 }));
    assert!(asked.contains(&Request::Detach { session: 1 }));
    assert!(asked.contains(&Request::Look { session: Some(3) }));

    // The inbox covers the task, so nothing is looked at.
    test.press(if cfg!(target_os = "macos") { "cmd-i" } else { "ctrl-shift-m" }, cx);
    let asked = test.asked();
    assert!(asked.contains(&Request::Look { session: None }));
    assert!(asked.contains(&Request::Detach { session: 3 }));
}

/// The answer to the first request is older than an event that follows it.
#[gpui_kit::test]
fn an_older_overview_does_not_replace_a_newer_one(cx: &mut TestAppContext) {
    let test = Test::new(Overview::default(), cx);
    let watch = test.calls.try_iter().find(|call| call.request == Request::Watch).unwrap();
    let old = Ok(Response::Overview(Overview::default()));
    let new = ServerMessage::Event(Event::Overview(three()));
    for message in [ServerMessage::Reply { id: watch.id, result: old }, new] {
        test.messages.try_send(FromDaemon::Message(message)).ok().unwrap();
    }
    cx.run_until_parked();
    assert_eq!(*cx.read(|cx| test.workspace.read(cx).overview.clone()), three());
}

#[gpui_kit::test]
fn keys_reach_the_terminal(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.asked();
    test.type_text("ls é", cx);
    for keys in ["enter", "ctrl-c", "tab", "shift-tab", "up", "escape"] {
        test.press(keys, cx);
    }
    assert_eq!(inputs(test.asked()), "ls é\r\x03\t\x1b[Z\x1b[A\x1b");
}

#[gpui_kit::test]
fn pasted_text_cannot_end_the_paste(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    let frame = Frame { cols: 80, rows: 1, bracketed_paste: true, ..Frame::default() };
    test.content(1, Content::Frame(frame), cx);
    test.asked();
    cx.write_to_clipboard(ClipboardItem::new_string("a\nb\x1b[201~\nrm".into()));
    test.run(Command::Paste, cx);
    assert_eq!(inputs(test.asked()), "\x1b[200~a\rb[201~\rrm\x1b[201~");
}

#[gpui_kit::test]
fn the_next_agent_that_needs_you_is_one_key_away(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.send(
        overview(vec![
            session(1, 1, State::Idle),
            session(2, 1, State::NeedsYou),
            session(3, 2, State::NeedsYou),
        ]),
        cx,
    );
    test.asked();
    test.run(Command::NextNeedsYou, cx);
    assert_eq!(test.looking(), [Some(2)]);
    test.run(Command::NextNeedsYou, cx);
    assert_eq!(test.looking(), [Some(3)]);
    test.run(Command::NextNeedsYou, cx);
    assert_eq!(test.looking(), [Some(2)]);
}

#[gpui_kit::test]
fn the_inbox_answers_only_what_it_shows(cx: &mut TestAppContext) {
    let option = |id: &str| PermissionOption { id: id.into(), name: id.into() };
    let ask = |request, title: &str| Ask {
        title: title.into(),
        request: Some(request),
        options: vec![option("yes"), option("no")],
    };
    let mut waiting = acp(1, State::NeedsYou);
    waiting.asks = vec![ask(7, "Run make"), ask(8, "Remove everything")];
    let mut terminal = session(2, 1, State::NeedsYou);
    terminal.asks = vec![Ask { title: "Bash: ls".into(), request: None, options: vec![] }];
    let test = Test::new(overview(vec![waiting, terminal]), cx);
    test.run(Command::Inbox, cx);
    test.asked();
    test.press("3", cx);
    assert_eq!(test.asked(), []);
    test.press("2", cx);
    assert_eq!(test.asked(), [Request::Answer { session: 1, request: 7, option: "no".into() }]);
    // A terminal's question is answered in the terminal.
    test.press("down", cx);
    test.press("1", cx);
    assert_eq!(test.asked(), []);
    test.press("enter", cx);
    assert!(test.asked().contains(&Request::Look { session: Some(2) }));
}

#[gpui_kit::test]
fn a_prompt_stays_until_the_daemon_takes_it(cx: &mut TestAppContext) {
    let test = Test::new(overview(vec![acp(1, State::Idle)]), cx);
    let items = vec![(0, Item::User("hi".into())), (1, Item::Agent("**hello**".into()))];
    test.content(1, Content::Transcript(Transcript { len: 2, changes: items }), cx);
    test.asked();
    test.type_text("do it", cx);
    let send = if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" };
    test.press(send, cx);
    let prompt = Request::Prompt { session: 1, text: "do it".into() };
    let call = test.calls.try_iter().find(|call| call.request == prompt).unwrap();
    let refused = ServerMessage::Reply { id: call.id, result: Err("it is busy".into()) };
    test.message(refused, cx);
    test.press(send, cx);
    test.answer(|request| *request == prompt, Response::Done, cx);
    test.press(send, cx);
    assert!(!test.asked().contains(&prompt));
}

#[gpui_kit::test]
fn earlier_prompts_come_back(cx: &mut TestAppContext) {
    let test = Test::new(overview(vec![acp(1, State::Idle)]), cx);
    let prompt = |text: &str| PastPrompt { time: 0, project: "/a".into(), text: text.into() };
    test.press("alt-up", cx);
    let earlier = Response::Prompts(vec![prompt("newest"), prompt("older")]);
    test.answer(|request| matches!(request, Request::Prompts { .. }), earlier, cx);
    test.press("alt-up", cx);
    let send = if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" };
    test.press(send, cx);
    assert!(test.asked().contains(&Request::Prompt { session: 1, text: "older".into() }));
}

#[gpui_kit::test]
fn a_new_task_starts_the_chosen_agent(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    let agent = |name: &str| Agent {
        name: name.into(),
        kind: Kind::Terminal,
        command: vec![name.to_lowercase()],
    };
    let agents = Response::Agents(vec![agent("Claude"), agent("Codex")]);
    test.answer(|request| *request == Request::Agents, agents, cx);
    test.run(Command::NewTask, cx);
    test.type_text("cod", cx);
    test.press("enter", cx);
    let started = test.asked().into_iter().find_map(|request| match request {
        Request::Start { spec, .. } => Some(spec),
        _ => None,
    });
    let spec = started.expect("it starts");
    assert_eq!((spec.command, spec.task), (vec!["codex".to_owned()], None));
    assert_eq!(spec.cwd, std::path::Path::new("/a"));
}

#[gpui_kit::test]
fn closing_an_agent_asks_first(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.asked();
    test.run(Command::CloseSession, cx);
    // The first choice is to keep it.
    test.press("enter", cx);
    assert_eq!(test.asked(), []);
    test.run(Command::CloseSession, cx);
    test.press("down", cx);
    test.press("enter", cx);
    assert_eq!(test.asked(), [Request::Close { session: 1 }]);
}

#[gpui_kit::test]
fn splits_show_sessions_next_to_each_other(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.asked();
    test.run(Command::Split, cx);
    test.press("enter", cx);
    let asked = test.asked();
    assert!(asked.contains(&Request::Attach { session: 2 }));
    assert!(!asked.contains(&Request::Detach { session: 1 }));
    test.run(Command::NextSplit, cx);
    assert_eq!(test.looking(), [Some(1)]);
    // It ends by itself.
    test.send(overview(vec![session(2, 1, State::Working)]), cx);
    assert_eq!(test.looking(), [Some(2)]);
}

#[gpui_kit::test]
fn the_window_says_when_the_daemon_is_gone(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.messages.try_send(FromDaemon::Lost("The daemon has stopped".into())).ok().unwrap();
    cx.run_until_parked();
    cx.update_window(test.window, |_, window, cx| {
        window.render_frame(cx);
        window.find("reconnect");
    })
    .unwrap();
}

/// Every kind of thing a terminal can show is drawn without failing.
#[gpui_kit::test]
fn draws_a_terminal(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    let style = Style { bold: true, inverse: true, underline: true, ..Style::default() };
    let run = |col, width, text: &str| Cells { col, width, text: text.into(), style };
    let lines = vec![(0, vec![run(0, 2, "ab"), run(2, 2, "日"), run(4, 1, "e\u{301}")])];
    let frame = Frame { cols: 80, rows: 2, lines, cursor: Some((5, 0)), ..Frame::default() };
    test.content(1, Content::Frame(frame), cx);
    let shown = cx.read(|cx| test.workspace.read(cx).overview.clone());
    assert_eq!(shown, Rc::new(three()));
}

const PATCH: &str = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,2 +1,2 @@
-one
+two
 same
@@ -20,1 +20,2 @@
 same
+added
";

impl Test {
    /// Opens the review and answers with two changes.
    fn review(&self, cx: &mut TestAppContext) {
        self.run(Command::Review, cx);
        let changes = Changes { patch: PATCH.into(), uncommitted: true, ..Changes::default() };
        let asks = |request: &Request| matches!(request, Request::Changes { .. });
        self.answer(asks, Response::Changes(changes), cx);
        self.asked();
    }

    fn review_sent(&self) -> Option<Review> {
        self.asked().into_iter().rev().find_map(|request| match request {
            Request::SetReview { review, .. } => Some(review),
            _ => None,
        })
    }
}

#[gpui_kit::test]
fn changes_are_accepted_and_rejected_with_the_keyboard(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.review(cx);
    let parts = crate::patch::split(PATCH);
    test.press("a", cx);
    assert_eq!(test.review_sent().unwrap().accepted, [parts[0].hash]);

    // It went on to the next one.
    test.press("r", cx);
    let rejected =
        Request::Apply { task: 1, patch: parts[1].patch(PATCH), staged: false, reverse: true };
    let call = test.calls.try_iter().find(|call| call.request == rejected).unwrap();
    test.message(ServerMessage::Reply { id: call.id, result: Ok(Response::Done) }, cx);
    // What is there now is asked for again.
    assert!(test.asked().iter().any(|request| matches!(request, Request::Changes { .. })));
    test.press("u", cx);
    let back =
        Request::Apply { task: 1, patch: parts[1].patch(PATCH), staged: false, reverse: false };
    assert!(test.asked().contains(&back));

    // Letters reach the terminal again once the review is closed.
    test.run(Command::Review, cx);
    test.press("a", cx);
    assert_eq!(inputs(test.asked()), "a");
}

#[gpui_kit::test]
fn comments_are_kept_by_the_daemon_and_sent_to_the_agent(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.review(cx);
    test.press("j", cx);
    test.press("c", cx);
    // While writing, letters are only letters.
    test.type_text("rename it, a r", cx);
    test.press(if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" }, cx);
    let review = test.review_sent().unwrap();
    let comment = Comment {
        path: "a.rs".into(),
        line: 21,
        old: false,
        quote: "added".into(),
        text: "rename it, a r".into(),
    };
    assert_eq!(review.comments, [comment]);

    let mut known = three();
    known.tasks[0].review = review;
    test.send(known, cx);
    test.press("g", cx);
    assert!(test.asked().contains(&Request::SendComments { task: 1, session: 1 }));
}

#[gpui_kit::test]
fn a_commit_needs_a_message(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.review(cx);
    let keys = if cfg!(target_os = "macos") { "cmd-shift-enter" } else { "ctrl-shift-enter" };
    test.press(keys, cx);
    assert!(!test.asked().iter().any(|request| matches!(request, Request::Commit { .. })));
    test.type_text("Say two", cx);
    test.press(keys, cx);
    let commit = Request::Commit { task: 1, message: "Say two".into(), all: true };
    let call = test.calls.try_iter().find(|call| call.request == commit).unwrap();
    // The place to write in is gone now, and the keys must still work.
    test.message(ServerMessage::Reply { id: call.id, result: Ok(Response::Done) }, cx);
    let asks = |request: &Request| matches!(request, Request::Changes { .. });
    let clean = Changes { patch: PATCH.into(), ahead: 1, ..Changes::default() };
    test.answer(asks, Response::Changes(clean), cx);
    test.press("2", cx);
    let request = Request::Changes { task: 1, against: Against::NotStaged };
    assert!(test.asked().contains(&request));
}

#[gpui_kit::test]
fn the_review_follows_the_agent(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.review(cx);
    let asks = |test: &Test| {
        test.asked().iter().filter(|request| matches!(request, Request::Changes { .. })).count()
    };
    test.send(three(), cx);
    assert_eq!(asks(&test), 0);
    let mut finished = three();
    finished.sessions[1].turns += 1;
    test.send(finished, cx);
    assert_eq!(asks(&test), 1);
}

#[gpui_kit::test]
fn a_file_is_saved_but_never_over_another_change(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.txt");
    std::fs::write(&file, "one\r\n").unwrap();
    let mut known = three();
    known.tasks[0].project = folder.path().into();
    known.projects[0].path = folder.path().into();
    let test = Test::new(known, cx);
    test.run(Command::OpenFile, cx);
    let asks = |request: &Request| matches!(request, Request::Files { .. });
    test.answer(asks, Response::Files(vec!["a.txt".into(), "b.txt".into()]), cx);
    test.type_text("a.t", cx);
    test.press("enter", cx);
    test.type_text("new ", cx);
    test.run(Command::SaveFile, cx);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new one\r\n");

    // It also saves by itself, and when it is closed.
    test.type_text("x", cx);
    cx.executor().advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new xone\r\n");
    std::fs::write(&file, "by the agent").unwrap();
    test.type_text("y", cx);
    test.run(Command::SaveFile, cx);
    test.run(Command::CloseSide, cx);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "by the agent");
}

#[gpui_kit::test]
fn a_task_with_unfinished_work_is_closed_only_as_chosen(cx: &mut TestAppContext) {
    let mut known = three();
    known.tasks[0].worktree = Some(Worktree {
        path: "/trees/x".into(),
        branch: "mustercode/x".into(),
        base: "main".into(),
        start: "0".into(),
    });
    let test = Test::new(known, cx);
    let unfinished = Response::Unfinished(Unfinished { files: 2, commits: 0 });
    let closing = |test: &Test| {
        test.asked().into_iter().find(|request| matches!(request, Request::CloseTask { .. }))
    };
    for (steps, leftover) in [(0, None), (1, Some(Leftover::Keep)), (2, Some(Leftover::Discard))] {
        test.run(Command::CloseTask, cx);
        let asks = |request: &Request| *request == Request::Unfinished { task: 1 };
        test.answer(asks, unfinished.clone(), cx);
        for _ in 0..steps {
            test.press("down", cx);
        }
        test.press("enter", cx);
        let expected = leftover.map(|leftover| Request::CloseTask { task: 1, leftover });
        assert_eq!(closing(&test), expected);
    }
}

#[gpui_kit::test]
fn the_review_has_keys_when_nothing_has_changed(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.run(Command::Review, cx);
    let asks = |request: &Request| matches!(request, Request::Changes { .. });
    test.answer(asks, Response::Changes(Changes::default()), cx);
    test.press("2", cx);
    let request = Request::Changes { task: 1, against: Against::NotStaged };
    assert!(test.asked().contains(&request));
}

#[gpui_kit::test]
fn conflicts_are_resolved_with_the_keyboard(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.txt");
    let conflict =
        |ours, theirs| format!("<<<<<<< HEAD\n{ours}\n=======\n{theirs}\n>>>>>>> main\n");
    let text = format!("top\n{}middle\n{}end\n", conflict("a", "b"), conflict("c", "d"));
    std::fs::write(&file, &text).unwrap();
    let mut known = three();
    known.tasks[0].project = folder.path().into();
    known.projects[0].path = folder.path().into();
    let test = Test::new(known, cx);
    test.run(Command::Review, cx);
    let changes = Changes { merging: true, conflicts: vec!["a.txt".into()], ..Changes::default() };
    let asks = |request: &Request| matches!(request, Request::Changes { .. });
    test.answer(asks, Response::Changes(changes), cx);
    test.press("t", cx);
    // Nothing is written while one is open.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    test.press("b", cx);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "top\nb\nmiddle\nc\nd\nend\n");
    let stage = Request::Stage { task: 1, paths: vec!["a.txt".into()], staged: true };
    let call = test.calls.try_iter().find(|call| call.request == stage).unwrap();
    test.message(ServerMessage::Reply { id: call.id, result: Ok(Response::Done) }, cx);

    // The merge needs no message of the user's.
    let branch = Some("mine".to_owned());
    let changes = Changes { merging: true, branch, patch: PATCH.into(), ..Changes::default() };
    test.answer(asks, Response::Changes(changes), cx);
    test.run(Command::Commit, cx);
    let commit = Request::Commit { task: 1, message: "Merge into mine".into(), all: true };
    assert!(test.asked().contains(&commit));
}

#[gpui_kit::test]
fn a_comment_stays_with_its_line(cx: &mut TestAppContext) {
    let comment = |line, quote: &str| Comment {
        path: "a.rs".into(),
        line,
        old: false,
        quote: quote.into(),
        text: "why?".into(),
    };
    let mut known = three();
    known.tasks[0].review.comments = vec![comment(21, "added"), comment(1, "was here")];
    let test = Test::new(known, cx);
    test.review(cx);
    let placed = |cx: &mut TestAppContext| {
        let review = test.workspace.read_with(cx, |this, _| this.review.clone()).unwrap();
        review.read_with(cx, |review, _| review.placed().to_vec())
    };
    assert_eq!(placed(cx), [true, false]);
    test.press("x", cx);
    assert_eq!(test.review_sent().unwrap().comments, [comment(21, "added")]);
}

#[gpui_kit::test]
fn a_closed_review_is_forgotten(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.review(cx);
    let review = test.workspace.read_with(cx, |this, _| this.review.as_ref().unwrap().downgrade());
    test.run(Command::Review, cx);
    // The last drawing still had it.
    test.run(Command::NextTask, cx);
    assert!(review.upgrade().is_none());
}

fn topic(id: TopicId, title: &str) -> Topic {
    Topic {
        id,
        title: title.into(),
        author: "ann".into(),
        standing: Standing::Open,
        labels: vec!["bug".into()],
        url: "https://example.com/1".into(),
    }
}

fn discussion(id: TopicId) -> Response {
    let post = Post { author: "bob".into(), time: 0, text: "Why? ![x](https://x.test/a)".into() };
    let thread =
        Thread { id: Some("t1".into()), place: None, resolved: Some(false), posts: vec![post] };
    let failed = Check {
        id: Some("77".into()),
        name: "lint".into(),
        group: None,
        state: CheckState::Failed,
        optional: false,
        url: None,
    };
    let merge = Merge {
        from: "work".into(),
        into: "main".into(),
        forked: false,
        commit: "abc123".into(),
        obstacle: None,
        approved: false,
        ways: vec![MergeWay::Merge, MergeWay::Squash],
        checks: Checks { state: Some(CheckState::Failed), list: vec![failed] },
    };
    Response::Discussion(Box::new(Discussion {
        topic: topic(id, "It breaks"),
        time: 0,
        text: "Some *text*".into(),
        threads: vec![thread],
        cut: false,
        merge: (id.kind == TopicKind::Merge).then_some(merge),
    }))
}

const SEND: &str = if cfg!(target_os = "macos") { "cmd-enter" } else { "ctrl-enter" };

fn change(id: TopicId, change: TopicChange) -> Request {
    Request::ChangeTopic { project: "/a".into(), topic: id, change }
}

/// Three sessions, and a merge request for the first task, which is shown.
fn on_merge(cx: &mut TestAppContext) -> (Test, TopicId) {
    let id = TopicId::merge(12);
    let mut overview = three();
    overview.tasks[0].merge = Some(TaskMerge {
        number: 12,
        branch: Some("work".into()),
        standing: Standing::Open,
        checks: Some(CheckState::Failed),
    });
    let test = Test::new(overview, cx);
    test.run(Command::TaskMerge, cx);
    let asks = Request::Topic { project: "/a".into(), topic: id };
    test.answer(|request| *request == asks, discussion(id), cx);
    test.asked();
    (test, id)
}

#[gpui_kit::test]
fn a_task_starts_from_an_issue(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    let agent =
        Agent { name: "Claude".into(), kind: Kind::Terminal, command: vec!["claude".into()] };
    test.answer(|request| *request == Request::Agents, Response::Agents(vec![agent]), cx);
    test.run(Command::Issues, cx);
    let asks =
        Request::Topics { project: "/a".into(), kind: TopicKind::Issue, search: Search::default() };
    let issues = [(4, "Slow start"), (5, "It breaks")];
    let issues = issues.map(|(number, title)| topic(TopicId::issue(number), title)).to_vec();
    test.answer(|request| *request == asks, Response::Topics(issues), cx);
    test.type_text("BREAKS ann", cx);
    test.press("enter", cx);
    let id = TopicId::issue(5);
    let asks = Request::Topic { project: "/a".into(), topic: id };
    test.answer(|request| *request == asks, discussion(id), cx);
    test.press("s", cx);
    test.press("enter", cx);
    let started = test.asked().into_iter().find_map(|request| match request {
        Request::Start { spec, worktree, topic, .. } => Some((spec.command, worktree, topic)),
        _ => None,
    });
    assert_eq!(started, Some((vec!["claude".into()], true, Some(id))));
}

#[gpui_kit::test]
fn a_merge_is_confirmed_and_names_the_commit_that_was_seen(cx: &mut TestAppContext) {
    let (test, id) = on_merge(cx);
    test.press("m", cx);
    // The first choice is not to.
    test.press("enter", cx);
    assert_eq!(test.asked(), []);
    test.press("m", cx);
    test.press("down", cx);
    test.press("down", cx);
    test.press("enter", cx);
    let squash = TopicChange::Merge { commit: "abc123".into(), way: MergeWay::Squash };
    assert_eq!(test.asked(), [change(id, squash)]);
}

/// The letters are commands only where nothing is written.
#[gpui_kit::test]
fn a_comment_stays_until_it_has_arrived(cx: &mut TestAppContext) {
    let (test, id) = on_merge(cx);
    test.press("c", cx);
    test.type_text("max", cx);
    assert_eq!(test.asked(), []);
    let comment = change(id, TopicChange::Comment("max".into()));
    test.press(SEND, cx);
    let call = test.calls.try_iter().find(|call| call.request == comment).unwrap();
    test.message(ServerMessage::Reply { id: call.id, result: Err("no network".into()) }, cx);
    test.press(SEND, cx);
    test.answer(|request| *request == comment, Response::Done, cx);
    // It is gone, and the keys work again.
    test.asked();
    test.press("v", cx);
    test.press("enter", cx);
    let resolve = TopicChange::Resolve { thread: "t1".into(), resolved: true };
    assert!(test.asked().contains(&change(id, resolve)));
}

/// What strangers wrote reaches an agent only when the user sends it.
#[gpui_kit::test]
fn a_failed_job_becomes_a_draft(cx: &mut TestAppContext) {
    let mut own = overview(vec![acp(1, State::Idle)]);
    own.tasks[0].merge = Some(TaskMerge {
        number: 12,
        branch: Some("work".into()),
        standing: Standing::Open,
        checks: None,
    });
    let test = Test::new(own, cx);
    test.type_text("Mine.", cx);
    test.run(Command::TaskMerge, cx);
    let shown = discussion(TopicId::merge(12));
    test.answer(|request| matches!(request, Request::Topic { .. }), shown, cx);
    test.press("f", cx);
    let about = About::Check { id: "77".into(), name: "lint".into() };
    let brief = Request::Brief { project: "/a".into(), about };
    test.answer(|request| *request == brief, Response::Text("Fix the job.".into()), cx);
    assert!(
        !test.asked().iter().any(|r| matches!(r, Request::Prompt { .. } | Request::Input { .. }))
    );
    test.press(SEND, cx);
    let text = "Mine.\n\nFix the job.".into();
    assert!(test.asked().contains(&Request::Prompt { session: 1, text }));
}

#[gpui_kit::test]
fn a_new_merge_request_can_be_changed_before_it_is_opened(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.run(Command::TaskMerge, cx);
    let proposal = Proposal { title: "Add it".into(), text: "Because.".into() };
    test.answer(|r| *r == Request::Proposal { task: 1 }, Response::Proposal(proposal), cx);
    test.press("end", cx);
    test.type_text(" now", cx);
    test.press(SEND, cx);
    let proposal = Proposal { title: "Add it now".into(), text: "Because.".into() };
    let propose = Request::Propose { task: 1, proposal, draft: false };
    test.answer(|request| *request == propose, Response::Topic(TopicId::merge(3)), cx);
    let made = Request::Topic { project: "/a".into(), topic: TopicId::merge(3) };
    assert!(test.asked().contains(&made));
}

#[gpui_kit::test]
fn a_project_without_tasks_can_show_its_pipeline(cx: &mut TestAppContext) {
    let mut empty = three();
    empty.tasks.clear();
    empty.sessions.clear();
    let test = Test::new(empty, cx);
    test.run(Command::Pipeline, cx);
    // There are two projects, and nothing says which one is meant.
    test.press("enter", cx);
    let Response::Discussion(found) = discussion(TopicId::merge(1)) else { unreachable!() };
    let checks = found.merge.unwrap().checks;
    test.answer(|r| matches!(r, Request::Checks { .. }), Response::Checks(checks), cx);
    test.press("l", cx);
    let log = Request::CheckLog { project: "/b".into(), check: "77".into() };
    test.answer(|r| *r == log, Response::Text("one\ntwo".into()), cx);
    test.press("up", cx);
    test.run(Command::CloseSide, cx);
    assert!(cx.read(|cx| test.workspace.read(cx).page.is_none()));
}

#[gpui_kit::test]
fn a_new_issue_never_goes_to_a_guessed_project(cx: &mut TestAppContext) {
    let mut empty = three();
    empty.tasks.clear();
    empty.sessions.clear();
    let test = Test::new(empty, cx);
    test.run(Command::NewIssue, cx);
    assert!(cx.read(|cx| test.workspace.read(cx).page.is_none()));
    test.press("down", cx);
    test.press("enter", cx);
    test.type_text("It breaks", cx);
    test.press(SEND, cx);
    let title = "It breaks".into();
    let new = Request::NewIssue { project: "/a".into(), title, text: String::new() };
    test.answer(|request| *request == new, Response::Topic(TopicId::issue(9)), cx);
    // Now it is clear which project is meant.
    test.asked();
    test.run(Command::Pull, cx);
    assert!(test.asked().contains(&Request::Pull { project: "/a".into() }));
}

#[gpui_kit::test]
fn only_chosen_files_are_copied_to_new_tasks(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.run(Command::Copies, cx);
    let files = vec![".env".to_owned(), "web/.env".to_owned()];
    let project = PathBuf::from("/a");
    let asks = Request::Ignored { project: project.clone() };
    test.answer(|request| *request == asks, Response::Files(files.clone()), cx);
    assert!(!test.asked().iter().any(|r| matches!(r, Request::SetCopies { .. })));
    // The list stays open for more.
    test.press("enter", cx);
    let set =
        |files: &[String]| Request::SetCopies { project: project.clone(), files: files.into() };
    assert!(test.asked().contains(&set(&files[..1])));
    test.press("down", cx);
    test.press("enter", cx);
    assert!(test.asked().contains(&set(&files)));
    test.press("enter", cx);
    assert!(test.asked().contains(&set(&files[1..])));
}

#[gpui_kit::test]
fn a_half_written_issue_is_kept(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.run(Command::NewIssue, cx);
    test.type_text("It br", cx);
    test.run(Command::NextTask, cx);
    test.run(Command::PreviousTask, cx);
    test.run(Command::NewIssue, cx);
    test.press("end", cx);
    test.type_text("eaks", cx);
    test.press(SEND, cx);
    let title = "It breaks".into();
    let new = Request::NewIssue { project: "/a".into(), title, text: String::new() };
    test.answer(|request| *request == new, Response::Topic(TopicId::issue(9)), cx);
    // It was sent, so the next one starts empty.
    test.run(Command::NewIssue, cx);
    test.press(SEND, cx);
    assert!(!test.asked().iter().any(|r| matches!(r, Request::NewIssue { .. })));
}

#[gpui_kit::test]
fn the_user_decides_about_a_long_chain_of_agents(cx: &mut TestAppContext) {
    let message = |id| Message {
        id,
        time: 1,
        project: "/a".into(),
        from: 1,
        to: 2,
        sender: "claude 1".into(),
        receiver: "claude 2".into(),
        depth: 6,
        unattended: id == 8,
        text: "go on".into(),
        fate: Fate::Held,
    };
    let held = Overview { held: vec![message(7), message(8)], ..three() };
    let test = Test::new(held, cx);
    test.asked();
    // No agent waits, so this goes to the inbox.
    test.run(Command::NextNeedsYou, cx);
    test.asked();
    test.press("3", cx);
    assert_eq!(test.asked(), []);
    test.press("1", cx);
    assert_eq!(test.asked(), [Request::Release { message: 7, send: true }]);
    test.press("down", cx);
    test.press("2", cx);
    assert_eq!(test.asked(), [Request::Release { message: 8, send: false }]);
    test.press("enter", cx);
    assert!(test.asked().contains(&Request::Look { session: Some(2) }));
}

#[gpui_kit::test]
fn an_extension_is_added_only_when_the_user_agrees(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.run(Command::Extensions, cx);
    test.answer(|request| *request == Request::Extensions, Response::Extensions(vec![]), cx);
    test.type_text("/x/dart", cx);
    test.press("enter", cx);
    let inspect = Request::InspectExtension { source: "/x/dart".into() };
    let agreed = Extension {
        name: "dart".into(),
        description: String::new(),
        languages: vec![],
        themes: vec!["sea".into()],
    };
    test.answer(|request| *request == inspect, Response::Extension(agreed.clone()), cx);
    test.press("enter", cx);
    let add = Request::AddExtension { source: "/x/dart".into(), agreed: agreed.clone() };
    assert!(!test.asked().contains(&add));

    test.run(Command::Extensions, cx);
    test.answer(|request| *request == Request::Extensions, Response::Extensions(vec![]), cx);
    test.type_text("/x/dart", cx);
    test.press("enter", cx);
    test.answer(|request| *request == inspect, Response::Extension(agreed), cx);
    test.press("down", cx);
    test.press("enter", cx);
    assert!(test.asked().contains(&add));
}

#[gpui_kit::test]
fn the_limit_for_agents_is_chosen_per_project(cx: &mut TestAppContext) {
    let test = Test::new(three(), cx);
    test.run(Command::ChainLimit, cx);
    test.press("enter", cx);
    let never = Request::SetChainLimit { project: "/a".into(), limit: Some(0) };
    assert!(test.asked().contains(&never));
}

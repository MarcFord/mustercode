//! What the commands about issues, merge requests, pipelines and wikis do.

use std::path::{Path, PathBuf};

use gpui_kit::{Context, SharedString, Window};
use mustercode_protocol::{
    About, Check, CheckState, MergeWay, Project, Request, Response, Search, SessionId, SessionInfo,
    Standing, TaskId, Thread, Topic, TopicChange, TopicId, TopicKind, Wiki,
};

use crate::{
    commands::{Command, label},
    model::{OverviewExt as _, is_agent, session_title, state_text},
    page::{Subject, page_name, resolve_change, thread_label},
    picker::{Choice, Picker},
    workspace::{Side, Start, Workspace},
};

fn count(number: usize, one: &str) -> String {
    if number == 1 { format!("1 {one}") } else { format!("{number} {one}s") }
}

impl Workspace {
    fn open_page(
        &mut self,
        project: PathBuf,
        subject: Subject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_side(Side::Page(project, subject), window, cx);
    }

    // Lists

    fn pick_topics(
        &mut self,
        project: PathBuf,
        kind: TopicKind,
        search: Search,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let what = if kind == TopicKind::Issue { "Issues" } else { "Merge requests" };
        let name = Project { path: project.clone() }.name();
        let mut title = match search.closed {
            true => format!("Closed {} of {name}", what.to_lowercase()),
            false => format!("{what} of {name}"),
        };
        if search.mine {
            title += ", assigned to you";
        }
        if !search.contains.is_empty() {
            title += &format!(", with “{}”", search.contains);
        }
        let picker = Picker::new(title.clone(), "Loading…", window, cx);
        self.open_picker(picker, window, cx);
        let this = cx.weak_entity();
        let request = Request::Topics { project: project.clone(), kind, search: search.clone() };
        self.link.ask(request, move |answer, window, cx| {
            let Response::Topics(topics) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                if this.picker.as_ref().is_none_or(|picker| picker.title != title) {
                    return;
                }
                let find =
                    move |query: &str, this: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                        this.topic_choices(&topics, &project, kind, &search, query)
                    };
                this.picker = this
                    .picker
                    .take()
                    .map(|picker| picker.hint("Type part of a title, or a number").find(find));
                this.update_picker(window, cx);
            });
        });
    }

    fn topic_choices(
        &self,
        topics: &[Topic],
        project: &Path,
        kind: TopicKind,
        search: &Search,
        query: &str,
    ) -> Vec<Choice> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let choice = |topic: &Topic| {
            let (id, project) = (topic.id, project.to_owned());
            let draft = if topic.standing == Standing::Draft { "draft · " } else { "" };
            Choice::new(format!("{id}  {}", topic.title), move |this, window, cx| {
                this.open_page(project.clone(), Subject::Topic(id), window, cx);
            })
            .detail(Some(format!("{draft}{}", topic.author)))
        };
        let fits = |topic: &&Topic| {
            let Topic { id, title, author, labels, .. } = topic;
            let all = format!("{id} {title} {author} {}", labels.join(" ")).to_lowercase();
            words.iter().all(|word| all.contains(word))
        };
        let mut choices: Vec<_> = topics.iter().filter(fits).map(choice).collect();
        let mut more = |label: String, search: Search| {
            let project = project.to_owned();
            choices.push(Choice::new(label, move |this, window, cx| {
                this.pick_topics(project.clone(), kind, search.clone(), window, cx);
            }));
        };
        let typed = query.trim();
        if !typed.is_empty() {
            let contains = typed.to_owned();
            let label = format!("Search the server for “{typed}”");
            more(label, Search { contains: contains.clone(), ..search.clone() });
            if !search.closed {
                let label = format!("Search the closed ones for “{typed}”");
                more(label, Search { contains, closed: true, ..search.clone() });
            }
        } else {
            if !search.mine {
                more("Only those assigned to you".into(), Search { mine: true, ..search.clone() });
            }
            if !search.closed {
                more("The closed ones".into(), Search { closed: true, ..search.clone() });
            }
            if self.overview.projects.len() > 1 {
                choices.push(Choice::new("In another project…", move |this, window, cx| {
                    this.pick_project("Look in", window, cx, move |this, path, window, cx| {
                        this.pick_topics(path, kind, Search::default(), window, cx);
                    });
                }));
            }
        }
        if let (TopicKind::Issue, true) = (kind, typed.is_empty()) {
            let project = project.to_owned();
            choices.push(Choice::new("New issue", move |this, window, cx| {
                this.open_page(project.clone(), Subject::NewIssue, window, cx);
            }));
        }
        choices
    }

    // A topic

    /// What the open page is about, if it is a topic.
    fn open_topic(&self, cx: &Context<Self>) -> Option<(PathBuf, TopicId)> {
        let page = self.page.as_ref()?.read(cx);
        Some((page.project.clone(), page.topic()?))
    }

    fn task_about(&self, project: &Path, id: TopicId) -> Option<TaskId> {
        let is = |task: &&mustercode_protocol::TaskInfo| {
            let number = match id.kind {
                TopicKind::Issue => task.issue,
                TopicKind::Merge => task.merge.as_ref().map(|merge| merge.number),
            };
            number == Some(id.number)
        };
        self.overview.tasks_of(project).find(is).map(|task| task.id)
    }

    fn start_topic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project, id)) = self.open_topic(cx) else { return };
        if let Some(task) = self.task_about(&project, id).filter(|task| Some(*task) != self.task) {
            return self.go_to(task, window, cx);
        }
        self.ask_agents(cx);
        let title = match id.kind {
            TopicKind::Issue => {
                format!("New task about {id}. You see the prompt before it is sent")
            }
            TopicKind::Merge => format!("Get the commits of {id} into a folder of their own"),
        };
        let hint = "Choose an agent, or type a command to run";
        let picker = Picker::new(title, hint, window, cx).find(move |query, this, _, _| {
            let path = project.clone();
            this.agent_choices(query, move |agent, this, _, cx| {
                let start = Start { worktree: true, topic: Some(id), ..Start::default() };
                this.start(agent, path.clone(), start, cx);
            })
        });
        self.open_picker(picker, window, cx);
    }

    /// Asks before something that others see.
    fn confirm_change(
        &mut self,
        title: String,
        yes: Vec<(&'static str, TopicChange)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut choices = vec![Choice::new("Not now", |_, _, _| {})];
        choices.extend(yes.into_iter().map(|(label, change)| {
            Choice::new(label, move |this, _, cx| {
                if let Some(page) = &this.page {
                    page.update(cx, |page, cx| page.change(change.clone(), cx));
                }
            })
        }));
        let picker = Picker::new(title, "Are you sure?", window, cx).choices(choices);
        self.open_picker(picker, window, cx);
    }

    fn merge_topic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, id)) = self.open_topic(cx) else { return };
        let page = self.page.as_ref().map(|page| page.read(cx));
        let Some(merge) = page.and_then(|page| page.merge()) else { return };
        if merge.ways.is_empty() {
            return self.report("You may not merge in this project", cx);
        }
        let title = match (&merge.obstacle, merge.checks.state) {
            (Some(why), _) => format!("Merge {id} into {}? It may be refused: {why}", merge.into),
            (_, Some(CheckState::Failed)) => {
                format!("Merge {id} into {}? Its pipeline failed", merge.into)
            }
            (_, Some(CheckState::Running)) => {
                format!("Merge {id} into {}? Its pipeline is still running", merge.into)
            }
            _ => format!("Merge {id} into {}?", merge.into),
        };
        let way = |way: &MergeWay| {
            let label = match way {
                MergeWay::Merge => "Merge it",
                MergeWay::Squash => "Merge it as one commit",
                MergeWay::Rebase => "Put its commits on top, without a merge commit",
            };
            (label, TopicChange::Merge { commit: merge.commit.clone(), way: *way })
        };
        let ways = merge.ways.iter().map(way).collect();
        self.confirm_change(title, ways, window, cx);
    }

    fn approve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, id)) = self.open_topic(cx) else { return };
        let page = self.page.as_ref().map(|page| page.read(cx));
        let Some(merge) = page.and_then(|page| page.merge()) else { return };
        let commit = merge.commit.clone();
        let short = commit.get(..8).unwrap_or(&commit);
        let title = format!("Approve {id} at commit {short}?");
        let approve = TopicChange::Approve { commit: commit.clone() };
        self.confirm_change(title, vec![("Approve it", approve)], window, cx);
    }

    fn close_or_reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.page.as_ref().map(|page| page.read(cx));
        let Some(topic) = page.and_then(|page| page.discussion()).map(|found| &found.topic) else {
            return;
        };
        let (title, label, change) = match topic.standing {
            Standing::Merged => return self.report("It is merged already", cx),
            Standing::Closed => ("Open", "Open it again", TopicChange::Reopen),
            _ => ("Close", "Close it", TopicChange::Close),
        };
        let title = format!("{title} {} “{}”?", topic.id, topic.title);
        self.confirm_change(title, vec![(label, change)], window, cx);
    }

    fn pick_thread(
        &mut self,
        title: &'static str,
        fits: impl Fn(&Thread) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, &Thread, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) {
        let page = self.page.as_ref().map(|page| page.read(cx));
        let Some(found) = page.and_then(|page| page.discussion()) else { return };
        let choice = |thread: &Thread| {
            let (thread, then) = (thread.clone(), then.clone());
            let resolved = (thread.resolved == Some(true)).then_some("resolved");
            Choice::new(thread_label(&thread), move |this: &mut Self, window, cx| {
                then(this, &thread, window, cx);
            })
            .detail(resolved)
        };
        let choices: Vec<_> = found.threads.iter().filter(|t| fits(t)).map(choice).collect();
        if choices.is_empty() {
            return self.report("There are no threads for that", cx);
        }
        let picker = Picker::new(title, "Choose a thread", window, cx).choices(choices);
        self.open_picker(picker, window, cx);
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.page.as_ref().map(|page| page.read(cx)) else { return };
        let topic = page.discussion().map(|found| found.topic.url.clone());
        let check = || page.checks().first().and_then(|check| check.url.clone());
        if let Some(url) = topic.or_else(check).filter(|url| url.starts_with("http")) {
            cx.open_url(&url);
        }
    }

    // Jobs

    fn pick_check(
        &mut self,
        title: &'static str,
        fits: impl Fn(&Check) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, &Check, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) {
        let Some(page) = self.page.as_ref().map(|page| page.read(cx)) else { return };
        let own = |check: &&Check| check.id.is_some() && fits(check);
        let mut checks: Vec<Check> = page.checks().iter().filter(own).cloned().collect();
        // Those that failed are what most people look for.
        checks.sort_by_key(|check| check.state != CheckState::Failed);
        match checks.as_slice() {
            [] => self.report("There is no job for that", cx),
            [only] => then(self, only, window, cx),
            several => {
                let choice = |check: &Check| {
                    let (check, then) = (check.clone(), then.clone());
                    let detail = check.state.label();
                    Choice::new(check.name.clone(), move |this: &mut Self, window, cx| {
                        then(this, &check, window, cx);
                    })
                    .detail(Some(detail))
                };
                let choices = several.iter().map(choice).collect();
                let picker = Picker::new(title, "Choose a job", window, cx).choices(choices);
                self.open_picker(picker, window, cx);
            }
        }
    }

    // Telling an agent

    /// Puts a prompt about something into the composer of an agent. The user
    /// reads it and sends it.
    fn brief(&mut self, about: About, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.page.as_ref().map(|page| page.read(cx)) else { return };
        let project = page.project.clone();
        // A log is opened from its merge request, so the current task has it.
        let task = page.topic().and_then(|id| self.task_about(&project, id)).or(self.task);
        let same = |task: &TaskId| self.overview.task(*task).is_some_and(|t| t.project == project);
        let Some(task) = task.filter(same) else {
            return self.report("Start a task about it first", cx);
        };
        self.pick_own_agent(task, "Tell", window, cx, move |this, session, _, cx| {
            let request = Request::Brief { project: project.clone(), about: about.clone() };
            let this_window = cx.weak_entity();
            this.link.ask(request, move |answer, window, cx| {
                let Response::Text(text) = answer else { return };
                let _ = this_window.update(cx, |this, cx| {
                    this.open_session(session, window, cx);
                    if let Some(pane) = this.current_pane(cx) {
                        pane.update(cx, |pane, cx| pane.add_prompt(text, window, cx));
                    }
                });
            });
        });
    }

    /// The only agent of a task, the one that is shown, or the one that the
    /// user chooses.
    pub fn pick_own_agent(
        &mut self,
        task: TaskId,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, SessionId, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) {
        let agents: Vec<_> = self.overview.sessions_of(task).filter(|s| is_agent(s)).collect();
        let shown = self.current().filter(|id| agents.iter().any(|agent| agent.id == *id));
        match (agents.as_slice(), shown) {
            ([], _) => self.report("Add an agent to this task first", cx),
            ([only], _) => then(self, only.id, window, cx),
            (_, Some(shown)) => then(self, shown, window, cx),
            (several, None) => {
                let choice = |agent: &&SessionInfo| {
                    let (session, then) = (agent.id, then.clone());
                    Choice::new(session_title(agent), move |this: &mut Self, window, cx| {
                        then(this, session, window, cx);
                    })
                    .detail(Some(state_text(agent.state)))
                };
                let choices = several.iter().map(choice).collect();
                let picker = Picker::new(title, "Choose an agent", window, cx);
                self.open_picker(picker.choices(choices), window, cx);
            }
        }
    }

    // The current task

    /// Its merge request, or a form for a new one.
    fn task_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.current_task() else { return };
        let (id, project) = (task.id, task.project.clone());
        if let Some(merge) = &task.merge {
            let subject = Subject::Topic(TopicId::merge(merge.number));
            return self.open_page(project, subject, window, cx);
        }
        let this = cx.weak_entity();
        self.link.ask(Request::Proposal { task: id }, move |answer, window, cx| {
            let subject = match answer {
                Response::Topic(found) => Subject::Topic(found),
                Response::Proposal(proposal) => Subject::NewMerge(id, proposal),
                _ => return,
            };
            let _ = this.update(cx, |this, cx| {
                if this.task == Some(id) {
                    this.open_page(project, subject, window, cx);
                }
            });
        });
    }

    fn push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.current_task() else { return };
        let request = Request::Push { task: task.id };
        if task.merge.is_some() {
            self.link.send(request);
            return;
        }
        let branch = task.worktree.as_ref().map(|tree| tree.branch.clone());
        let what = branch.unwrap_or_else(|| "the branch of the project's own folder".into());
        self.confirm_request(format!("Push {what} to the server?"), "Push it", request, window, cx);
    }

    fn send_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.current_task() else { return };
        let comments = task.review.comments.len();
        let Some(merge) = task.merge.as_ref().filter(|_| comments > 0) else {
            let text = match comments {
                0 => "There are no comments to send",
                _ => "This task has no merge request yet",
            };
            return self.report(text, cx);
        };
        let title = format!("Put {} on !{}?", count(comments, "comment"), merge.number);
        let request = Request::SendReview { task: task.id };
        self.confirm_request(title, "Send them", request, window, cx);
    }

    fn confirm_request(
        &mut self,
        title: String,
        yes: &'static str,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choices = vec![
            Choice::new("Not now", |_, _, _| {}),
            Choice::new(yes, move |this, _, _| {
                this.link.send(request.clone());
            }),
        ];
        let picker = Picker::new(title, "Are you sure?", window, cx).choices(choices);
        self.open_picker(picker, window, cx);
    }

    // The wiki

    fn pick_wiki(&mut self, project: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("Wiki of {}", Project { path: project.clone() }.name());
        let picker = Picker::new(title.clone(), "Loading…", window, cx);
        self.open_picker(picker, window, cx);
        let this = cx.weak_entity();
        self.link.ask(Request::Wiki { project: project.clone() }, move |answer, window, cx| {
            let Response::Wiki(wiki) = answer else { return };
            let _ = this.update(cx, |this, cx| {
                if this.picker.as_ref().is_none_or(|picker| picker.title != title) {
                    return;
                }
                let find =
                    move |query: &str, _: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                        wiki_choices(&wiki, &project, query)
                    };
                this.picker = this
                    .picker
                    .take()
                    .map(|picker| picker.hint("Type part of a page's name").find(find));
                this.update_picker(window, cx);
            });
        });
    }

    fn publish_wiki(&mut self, project: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = Project { path: project.clone() }.name();
        let title = format!("Put your changes on the wiki of {name}?");
        let request = Request::PublishWiki { project };
        self.confirm_request(title, "Publish them", request, window, cx);
    }

    fn edit_wiki(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.page.as_ref().map(|page| page.read(cx).subject.clone());
        if let Some(Subject::Wiki(file)) = page {
            self.open_side(Side::WikiFile(file), window, cx);
        }
    }

    /// Does what a command about a whole project asks for.
    fn run_in(
        &mut self,
        project: PathBuf,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            Command::Issues => {
                self.pick_topics(project, TopicKind::Issue, Search::default(), window, cx);
            }
            Command::MergeRequests => {
                self.pick_topics(project, TopicKind::Merge, Search::default(), window, cx);
            }
            Command::NewIssue => self.open_page(project, Subject::NewIssue, window, cx),
            Command::Pull => {
                self.link.send(Request::Pull { project });
            }
            Command::Pipeline => self.open_page(project, Subject::Pipeline, window, cx),
            Command::Wiki => self.pick_wiki(project, window, cx),
            Command::PublishWiki => self.publish_wiki(project, window, cx),
            _ => {}
        }
    }

    /// Does what a command of this module asks for.
    pub fn run_forge(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Issues
            | Command::MergeRequests
            | Command::NewIssue
            | Command::Pull
            | Command::Pipeline
            | Command::Wiki
            | Command::PublishWiki => {
                if let Some(project) = self.sure_project() {
                    self.run_in(project, command, window, cx);
                } else if !self.overview.projects.is_empty() {
                    // A guess could write to the wrong one, which may be public.
                    self.pick_project(label(command), window, cx, move |this, project, w, cx| {
                        this.run_in(project, command, w, cx);
                    });
                }
            }
            Command::TaskIssue => {
                let Some(task) = self.current_task() else { return };
                let Some(issue) = task.issue else {
                    return self.report("This task is not about an issue", cx);
                };
                let project = task.project.clone();
                self.open_page(project, Subject::Topic(TopicId::issue(issue)), window, cx);
            }
            Command::TaskMerge => self.task_merge(window, cx),
            Command::Push => self.push(window, cx),
            Command::SendReview => self.send_review(window, cx),
            Command::EditWiki => self.edit_wiki(window, cx),
            Command::StartTopic => self.start_topic(window, cx),
            Command::MergeTopic => self.merge_topic(window, cx),
            Command::Approve => self.approve(window, cx),
            Command::CloseTopic => self.close_or_reopen(window, cx),
            Command::Browse => self.browse(cx),
            Command::Ready => {
                if let Some(page) = &self.page {
                    page.update(cx, |page, cx| page.change(TopicChange::Ready, cx));
                }
            }
            Command::Refresh => {
                if let Some(page) = &self.page {
                    page.update(cx, |page, cx| page.refresh(cx));
                }
            }
            Command::WriteComment => {
                if let Some(page) = &self.page {
                    page.update(cx, |page, cx| page.write_comment(window, cx));
                }
            }
            Command::AnswerThread => {
                let fits = |thread: &Thread| thread.id.is_some();
                self.pick_thread("Answer in", fits, window, cx, |this, thread, window, cx| {
                    if let Some(page) = &this.page {
                        page.update(cx, |page, cx| page.write_answer(thread, window, cx));
                    }
                });
            }
            Command::ResolveThread => {
                let fits = |thread: &Thread| resolve_change(thread).is_some();
                let title = "Resolve, or open again";
                self.pick_thread(title, fits, window, cx, |this, thread, _, cx| {
                    if let (Some(page), Some(change)) = (&this.page, resolve_change(thread)) {
                        page.update(cx, |page, cx| page.change(change, cx));
                    }
                });
            }
            Command::ShowLog => {
                self.pick_check(
                    "Show the log of",
                    |_| true,
                    window,
                    cx,
                    |this, check, window, cx| {
                        let project = this.page.as_ref().map(|page| page.read(cx).project.clone());
                        if let Some(project) = project {
                            this.open_page(project, Subject::Log(check.clone()), window, cx);
                        }
                    },
                );
            }
            Command::RunCheck => {
                let ended = |check: &Check| check.state != CheckState::Running;
                let title = "Run again, or start";
                self.pick_check(title, ended, window, cx, |this, check, _, cx| {
                    if let (Some(page), Some(id)) = (&this.page, &check.id) {
                        let (page, check) = (page.clone(), id.clone());
                        page.update(cx, |page, cx| {
                            let project = page.project.clone();
                            page.then_refresh(Request::RunCheck { project, check }, cx);
                        });
                    }
                });
            }
            Command::BriefCheck => {
                let failed = |check: &Check| check.state == CheckState::Failed;
                self.pick_check("Tell an agent about", failed, window, cx, |this, check, w, cx| {
                    if let Some(id) = check.id.clone() {
                        this.brief(About::Check { id, name: check.name.clone() }, w, cx);
                    }
                });
            }
            Command::BriefThreads => {
                if let Some((_, TopicId { kind: TopicKind::Merge, number })) = self.open_topic(cx) {
                    self.brief(About::Threads(number), window, cx);
                }
            }
            _ => {}
        }
    }
}

fn wiki_choices(wiki: &Wiki, project: &Path, query: &str) -> Vec<Choice> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let choice = |name: &String| {
        let (file, project) = (wiki.folder.join(name), project.to_owned());
        let edited = wiki.edited.contains(name).then_some("edited here");
        Choice::new(page_name(Path::new(name)), move |this: &mut Workspace, window, cx| {
            this.open_page(project.clone(), Subject::Wiki(file.clone()), window, cx);
        })
        .detail(edited)
    };
    let fits = |name: &&String| {
        let name = page_name(Path::new(name)).to_lowercase();
        words.iter().all(|word| name.contains(word))
    };
    let mut choices: Vec<_> = wiki.pages.iter().filter(fits).map(choice).collect();
    if !wiki.edited.is_empty() && query.is_empty() {
        let label = format!("Publish {}", count(wiki.edited.len(), "edited page"));
        let project = project.to_owned();
        choices.push(Choice::new(label, move |this, window, cx| {
            this.publish_wiki(project.clone(), window, cx);
        }));
    }
    // One part of a path, whatever the user types.
    let name: String = query.trim().chars().filter(|c| !r#"/\:*?"<>|"#.contains(*c)).collect();
    let name = name.trim_start_matches('.').replace(' ', "-");
    if !name.is_empty() {
        let file = wiki.folder.join(format!("{name}.md"));
        if !file.exists() {
            let label = format!("New page “{}”", page_name(&file));
            choices.push(Choice::new(
                label,
                move |this, window, cx| match std::fs::File::create_new(&file) {
                    Ok(_) => this.open_side(Side::WikiFile(file.clone()), window, cx),
                    Err(error) => this.report(SharedString::from(error.to_string()), cx),
                },
            ));
        }
    }
    choices
}

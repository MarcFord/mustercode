//! GitLab, through its REST interface, which also older servers have.

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{
    Check, CheckState, Checks, Discussion, Merge, MergeWay, Place, Post, Search, Standing, Thread,
    Topic, TopicChange, TopicId, TopicKind,
};
use serde_json::{Value, json};

use super::{
    Api, LISTED, LineComment, NewMerge, Progress, all_together, is, list, number, some_text, text,
    text::{seconds, visible},
};

/// For one part of an address.
fn encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte.into());
            }
            _ => encoded += &format!("%{byte:02X}"),
        }
    }
    encoded
}

fn project(api: &Api, rest: &str) -> String {
    let separator = if rest.is_empty() { "" } else { "/" };
    format!("projects/{}{separator}{rest}", encode(&api.forge.path))
}

fn collection(kind: TopicKind) -> &'static str {
    match kind {
        TopicKind::Issue => "issues",
        TopicKind::Merge => "merge_requests",
    }
}

fn path_of(api: &Api, id: TopicId, rest: &str) -> String {
    project(api, &format!("{}/{}{rest}", collection(id.kind), id.number))
}

fn topic(kind: TopicKind, value: &Value) -> Topic {
    let standing = match text(value, "/state").as_str() {
        "opened" if is(value, "/draft") => Standing::Draft,
        "opened" => Standing::Open,
        "merged" => Standing::Merged,
        _ => Standing::Closed,
    };
    Topic {
        id: TopicId { kind, number: number(value, "/iid").unwrap_or_default() },
        title: text(value, "/title"),
        author: text(value, "/author/username"),
        standing,
        labels: list(value, "/labels").filter_map(Value::as_str).map(Into::into).collect(),
        url: text(value, "/web_url"),
    }
}

pub fn topics(api: &Api, kind: TopicKind, search: &Search) -> Result<Vec<Topic>> {
    let mut query = format!("?per_page={LISTED}&order_by=updated_at");
    if !search.closed {
        query += "&state=opened";
    }
    if search.mine {
        query += "&scope=assigned_to_me";
    }
    if !search.contains.trim().is_empty() {
        query += &format!("&search={}", encode(search.contains.trim()));
    }
    let answer = api.get(&project(api, &format!("{}{query}", collection(kind))))?;
    // Merged and closed ones cannot be asked for together.
    let all = list(&answer, "").map(|one| topic(kind, one));
    Ok(all.filter(|topic| topic.standing.is_open() != search.closed).collect())
}

fn thread(value: &Value) -> Option<Thread> {
    let posts: Vec<_> = list(value, "/notes")
        // Such as "added a label".
        .filter(|note| !is(note, "/system"))
        .map(|note| Post {
            author: text(note, "/author/username"),
            time: seconds(&text(note, "/created_at")),
            text: visible(&text(note, "/body")),
        })
        .collect();
    let first = value.pointer("/notes/0")?;
    let place = first.get("position").filter(|place| !place.is_null()).map(|place| Place {
        path: some_text(place, "/new_path").unwrap_or_else(|| text(place, "/old_path")),
        line: number(place, "/new_line")
            .or_else(|| number(place, "/old_line"))
            .and_then(|line| line.try_into().ok()),
    });
    Some(Thread {
        id: some_text(value, "/id").filter(|_| !is(value, "/individual_note")),
        place,
        resolved: is(first, "/resolvable").then(|| is(first, "/resolved")),
        posts,
    })
    .filter(|thread| !thread.posts.is_empty())
}

fn discussion(kind: TopicKind, value: &Value, discussions: &Value) -> Discussion {
    Discussion {
        topic: topic(kind, value),
        time: seconds(&text(value, "/created_at")),
        text: visible(&text(value, "/description")),
        threads: list(discussions, "").filter_map(thread).collect(),
        cut: list(discussions, "").count() >= 100,
        merge: None,
    }
}

/// Runs requests at the same time, because each takes a while.
fn both<A: Send, B: Send>(
    first: impl FnOnce() -> A + Send,
    second: impl FnOnce() -> B + Send,
) -> (A, B) {
    std::thread::scope(|scope| {
        let second = scope.spawn(second);
        let first = first();
        (first, second.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

const DISCUSSIONS: &str = "/discussions?per_page=100";

pub fn issue(api: &Api, number: u64) -> Result<Discussion> {
    let id = TopicId::issue(number);
    let (issue, discussions) =
        both(|| api.get(&path_of(api, id, "")), || api.get(&path_of(api, id, DISCUSSIONS)));
    Ok(discussion(TopicKind::Issue, &issue?, &discussions?))
}

pub fn merge(api: &Api, number: u64) -> Result<Discussion> {
    let id = TopicId::merge(number);
    let ((merge, discussions), (settings, approvals)) = both(
        || {
            both(
                || {
                    let merge = api.get(&path_of(api, id, ""))?;
                    let checks = checks_of(api, &merge["head_pipeline"]);
                    anyhow::Ok((merge, checks))
                },
                || api.get(&path_of(api, id, DISCUSSIONS)),
            )
        },
        || {
            both(
                || api.ask.extra(&project(api, "")),
                || api.ask.extra(&path_of(api, id, "/approvals")),
            )
        },
    );
    let (merge, checks) = merge?;
    // Not every server and not every user can have these.
    let (settings, approvals) = (settings.unwrap_or_default(), approvals.unwrap_or_default());
    let forked = merge["source_project_id"] != merge["target_project_id"];
    let topic = topic(TopicKind::Merge, &merge);
    let ways = match text(&settings, "/squash_option").as_str() {
        "always" => vec![MergeWay::Squash],
        "never" => vec![MergeWay::Merge],
        "default_on" => vec![MergeWay::Squash, MergeWay::Merge],
        _ => vec![MergeWay::Merge, MergeWay::Squash],
    };
    let may = merge.pointer("/user/can_merge").and_then(Value::as_bool).unwrap_or(true);
    let details = Merge {
        from: text(&merge, "/source_branch"),
        into: text(&merge, "/target_branch"),
        forked,
        commit: text(&merge, "/sha"),
        obstacle: obstacle(&merge).filter(|_| topic.standing.is_open()),
        approved: list(&approvals, "/approved_by").count() > 0 && is(&approvals, "/approved"),
        ways: if may { ways } else { vec![] },
        checks,
    };
    Ok(Discussion { merge: Some(details), ..discussion(TopicKind::Merge, &merge, &discussions?) })
}

fn obstacle(merge: &Value) -> Option<String> {
    let known = match text(merge, "/detailed_merge_status").as_str() {
        // It is still finding out, or the server is older.
        "" | "mergeable" | "checking" | "unchecked" | "preparing" | "approvals_syncing" => {
            return is(merge, "/has_conflicts").then(|| "it has conflicts".into());
        }
        "ci_must_pass" => "its pipeline must pass first",
        "ci_still_running" => "its pipeline is still running",
        "discussions_not_resolved" => "threads must be resolved first",
        "draft_status" => "it is a draft",
        "conflict" | "broken_status" => "it has conflicts",
        "need_rebase" => "it needs what is new in its base branch",
        "not_approved" => "it needs an approval",
        "requested_changes" => "a reviewer asked for changes",
        other => return Some(format!("GitLab says: {}", other.replace('_', " "))),
    };
    Some(known.into())
}

fn state(status: &str) -> CheckState {
    match status {
        "success" => CheckState::Passed,
        "failed" => CheckState::Failed,
        "canceled" | "canceling" => CheckState::Stopped,
        "skipped" => CheckState::Skipped,
        "manual" => CheckState::Manual,
        _ => CheckState::Running,
    }
}

/// The jobs of a pipeline, which can be in another copy of the project.
fn checks_of(api: &Api, pipeline: &Value) -> Checks {
    let Some(id) = number(pipeline, "/id") else { return Checks::default() };
    let whole = state(&text(pipeline, "/status"));
    let place = match number(pipeline, "/project_id") {
        Some(project) => format!("projects/{project}"),
        None => project(api, ""),
    };
    let jobs = |kind: &str| api.ask.extra(&format!("{place}/pipelines/{id}/{kind}?per_page=100"));
    let (jobs, bridges) = both(|| jobs("jobs"), || jobs("bridges"));
    let check = |job: &Value, own: bool| Check {
        id: number(job, "/id")
            .filter(|_| own)
            .map(|job| format!("{}/{job}", place.trim_start_matches("projects/"))),
        name: text(job, "/name"),
        group: some_text(job, "/stage"),
        state: state(&text(job, "/status")),
        // One that waits for a person holds nothing up, unless the whole waits.
        optional: is(job, "/allow_failure"),
        url: some_text(job, "/web_url"),
    };
    let unknown = jobs.is_none();
    let (jobs, bridges) = (jobs.unwrap_or_default(), bridges.unwrap_or_default());
    let mut list: Vec<_> =
        list(&jobs, "").map(|job| (number(job, "/id"), check(job, true))).collect();
    // These start another pipeline.
    list.extend(super::list(&bridges, "").map(|job| (number(job, "/id"), check(job, false))));
    // GitLab begins with the last stage.
    list.sort_by_key(|(id, _)| *id);
    let mut list: Vec<_> = list.into_iter().map(|(_, check)| check).collect();
    if unknown {
        list.push(Check {
            id: None,
            name: "The jobs could not be listed".into(),
            group: None,
            state: whole,
            optional: true,
            url: some_text(pipeline, "/web_url"),
        });
    }
    let state = if pipeline.get("status").is_some() { Some(whole) } else { all_together(&list) };
    Checks { state, list }
}

pub fn progress(api: &Api, number: u64) -> Result<Progress> {
    let merge = api.get(&path_of(api, TopicId::merge(number), ""))?;
    let commit = text(&merge, "/sha");
    let pipeline = &merge["head_pipeline"];
    // For a moment after a push, this is still the one of an older commit. One
    // that tests the merged result has a commit of its own.
    let current = text(pipeline, "/sha") == commit || text(pipeline, "/ref").ends_with("/merge");
    let checks = some_text(pipeline, "/status").filter(|_| current).map(|status| state(&status));
    Ok(Progress { standing: topic(TopicKind::Merge, &merge).standing, commit, checks })
}

fn made(kind: TopicKind, answer: &Value) -> Result<TopicId> {
    let number = number(answer, "/iid").context("GitLab did not say its number")?;
    Ok(TopicId { kind, number })
}

pub fn new_issue(api: &Api, title: &str, description: &str) -> Result<TopicId> {
    let body = json!({ "title": title, "description": description });
    made(TopicKind::Issue, &api.send("POST", &project(api, "issues"), &body)?)
}

pub fn new_merge(api: &Api, new: &NewMerge) -> Result<TopicId> {
    let title = &new.proposal.title;
    let title = if new.draft { format!("Draft: {title}") } else { title.clone() };
    let body = json!({
        "title": title,
        "description": new.proposal.text,
        "source_branch": new.from,
        "target_branch": new.into,
    });
    made(TopicKind::Merge, &api.send("POST", &project(api, "merge_requests"), &body)?)
}

pub fn merge_of(api: &Api, branch: &str) -> Result<Option<TopicId>> {
    let query = format!("merge_requests?state=opened&source_branch={}", encode(branch));
    let answer = api.get(&project(api, &query))?;
    let own = |merge: &&Value| merge["source_project_id"] == merge["target_project_id"];
    list(&answer, "").find(own).map(|merge| made(TopicKind::Merge, merge)).transpose()
}

fn is_thread(id: &str) -> Result<&str> {
    let fine = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric());
    fine.then_some(id).context("that is not a thread")
}

pub fn change(api: &Api, id: TopicId, change: &TopicChange) -> Result<()> {
    let send = |method: &str, rest: &str, body: Value| {
        api.send(method, &path_of(api, id, rest), &body).map(drop)
    };
    match change {
        TopicChange::Comment(text) => send("POST", "/notes", json!({ "body": text })),
        TopicChange::Reply { thread, text } => {
            let path = format!("/discussions/{}/notes", is_thread(thread)?);
            send("POST", &path, json!({ "body": text }))
        }
        TopicChange::Resolve { thread, resolved } => {
            let path = format!("/discussions/{}", is_thread(thread)?);
            send("PUT", &path, json!({ "resolved": resolved }))
        }
        TopicChange::Close => send("PUT", "", json!({ "state_event": "close" })),
        TopicChange::Reopen => send("PUT", "", json!({ "state_event": "reopen" })),
        TopicChange::Ready => {
            let title = text(&api.get(&path_of(api, id, ""))?, "/title");
            send("PUT", "", json!({ "title": without_draft(&title) }))
        }
        TopicChange::Approve { commit } => send("POST", "/approve", json!({ "sha": commit })),
        TopicChange::Merge { commit, way } => {
            let squash = *way == MergeWay::Squash;
            send("PUT", "/merge", json!({ "sha": commit, "squash": squash }))
        }
    }
}

fn without_draft(title: &str) -> &str {
    let mut title = title.trim();
    loop {
        let sign = ["draft:", "[draft]", "(draft)"].into_iter().find(|sign| {
            title.get(..sign.len()).is_some_and(|start| start.eq_ignore_ascii_case(sign))
        });
        match sign {
            Some(sign) => title = title[sign.len()..].trim_start(),
            None => return title,
        }
    }
}

/// Each is a thread of its own, so some can be there when one fails.
pub fn send_review(api: &Api, number: u64, comments: &[LineComment]) -> (usize, Result<()>) {
    let id = TopicId::merge(number);
    let merge = match api.get(&path_of(api, id, "")) {
        Ok(merge) => merge,
        Err(error) => return (0, Err(error)),
    };
    for (sent, comment) in comments.iter().enumerate() {
        let mut position = json!({
            "position_type": "text",
            "base_sha": merge["diff_refs"]["base_sha"],
            "start_sha": merge["diff_refs"]["start_sha"],
            "head_sha": merge["diff_refs"]["head_sha"],
            "old_path": comment.old_path,
            "new_path": comment.path,
        });
        if let Some(line) = comment.old_line {
            position["old_line"] = line.into();
        }
        if let Some(line) = comment.line {
            position["new_line"] = line.into();
        }
        let body = json!({ "body": comment.text, "position": position });
        if let Err(error) = api.send("POST", &path_of(api, id, "/discussions"), &body) {
            return (sent, Err(error));
        }
    }
    (comments.len(), Ok(()))
}

pub fn default_branch(api: &Api) -> Result<String> {
    let project = api.get(&project(api, ""))?;
    some_text(&project, "/default_branch").context("the repository is empty")
}

pub fn checks(api: &Api, branch: Option<&str>) -> Result<Checks> {
    let branch = match branch {
        Some(branch) => branch.to_owned(),
        None => default_branch(api)?,
    };
    let query = format!("pipelines?per_page=1&ref={}", encode(&branch));
    let pipelines = api.get(&project(api, &query))?;
    Ok(checks_of(api, pipelines.get(0).unwrap_or(&Value::Null)))
}

fn job(check: &str, action: &str) -> Result<String> {
    let (project, job) = check.rsplit_once('/').context("that is not a job")?;
    let job: u64 = job.parse().context("that is not a job")?;
    let usual = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '%');
    if project.is_empty() || !project.chars().all(usual) {
        bail!("that is not a job");
    }
    Ok(format!("projects/{project}/jobs/{job}/{action}"))
}

pub fn check_log(api: &Api, check: &str) -> Result<String> {
    api.ask.log(&job(check, "trace")?)
}

pub fn run_check(api: &Api, check: &str) -> Result<()> {
    let waits = text(&api.get(job(check, "")?.trim_end_matches('/'))?, "/status") == "manual";
    let action = if waits { "play" } else { "retry" };
    api.ask.ask("POST", &job(check, action)?, None).map(drop)
}

#[cfg(test)]
mod tests {
    use mustercode_protocol::ForgeKind;

    use super::{
        super::tests::{Canned, api, forge},
        *,
    };

    #[test]
    fn reads_a_merge_request() {
        let note = |who: &str, body: &str, system: bool| {
            json!({ "author": { "username": who }, "created_at": "1970-01-02T00:00:00Z",
                "body": body, "system": system, "resolvable": false })
        };
        let mut placed = note("bob", "why", false);
        placed["resolvable"] = true.into();
        placed["resolved"] = true.into();
        placed["position"] =
            json!({ "new_path": "b.rs", "old_path": "a.rs", "new_line": null, "old_line": 4 });
        let merge = json!({
            "iid": 5, "title": "T", "state": "opened", "draft": false, "labels": ["bug"],
            "author": { "username": "ann" }, "web_url": "u", "created_at": "1970-01-02T00:00:00Z",
            "description": null, "source_branch": "f", "target_branch": "main", "sha": "abc",
            "source_project_id": 8, "target_project_id": 9, "user": { "can_merge": true },
            "detailed_merge_status": "discussions_not_resolved",
            "head_pipeline": { "id": 70, "project_id": 8, "status": "failed", "sha": "abc" },
        });
        let job = |id: u64, name: &str, status: &str, allow: bool| json!({ "id": id, "name": name, "stage": "s", "status": status, "allow_failure": allow });
        let answers = vec![
            (
                "GET projects/a%2Fb/merge_requests/5/discussions",
                json!([
                    { "id": "d1", "individual_note": true, "notes": [note("x", "added a label", true)] },
                    { "id": "d2", "individual_note": true, "notes": [note("ann", "hi", false)] },
                    { "id": "d3", "individual_note": false, "notes": [placed] },
                ]),
            ),
            ("GET projects/a%2Fb/merge_requests/5", merge),
            (
                "GET projects/8/pipelines/70/jobs",
                json!([job(12, "deploy", "manual", true), job(11, "test", "failed", false)]),
            ),
        ];
        let canned = Canned { answers, ..Canned::default() };
        let forge = forge(ForgeKind::GitLab);
        let api = api(&forge, &canned);
        let found = super::merge(&api, 5).unwrap();
        let threads: Vec<_> = found.threads.iter().map(|t| (t.id.as_deref(), t.resolved)).collect();
        assert_eq!(threads, [(None, None), (Some("d3"), Some(true))]);
        assert_eq!(found.threads[1].place, Some(Place { path: "b.rs".into(), line: Some(4) }));
        let merge = found.merge.unwrap();
        assert!(merge.forked);
        assert_eq!(merge.obstacle.as_deref(), Some("threads must be resolved first"));
        let checks: Vec<_> =
            merge.checks.list.iter().map(|c| (c.name.as_str(), c.id.as_deref())).collect();
        assert_eq!(checks, [("test", Some("8/11")), ("deploy", Some("8/12"))]);
        let progress = progress(&api, 5).unwrap();
        assert_eq!((progress.checks, progress.commit), (Some(CheckState::Failed), "abc".into()));
    }

    #[test]
    fn a_pipeline_of_an_older_commit_does_not_count() {
        let progress = |sha: &str, reference: &str| {
            let merge = json!({ "sha": "new", "state": "opened", "head_pipeline":
                { "status": "success", "sha": sha, "ref": reference } });
            let answers = vec![("GET projects/a%2Fb/merge_requests/5", merge)];
            let canned = Canned { answers, ..Canned::default() };
            super::progress(&api(&forge(ForgeKind::GitLab), &canned), 5).unwrap().checks
        };
        assert_eq!(progress("old", "f"), None);
        assert_eq!(progress("new", "f"), Some(CheckState::Passed));
        assert_eq!(progress("other", "refs/merge-requests/5/merge"), Some(CheckState::Passed));
    }

    #[test]
    fn addresses_cannot_be_changed_by_what_is_put_in() {
        assert_eq!(encode("a b/:id&é"), "a%20b%2F%3Aid%26%C3%A9");
        assert_eq!(job("8/11", "trace").unwrap(), "projects/8/jobs/11/trace");
        for bad in ["11", "/11", "8/x", "8/../11", "../8/11"] {
            assert!(job(bad, "trace").is_err(), "{bad}");
        }
        assert!(is_thread("a/b").is_err());
        assert_eq!(without_draft("Draft: [draft] Fix: it"), "Fix: it");
    }

    #[test]
    fn a_review_says_what_was_sent() {
        let merge = json!({ "diff_refs": { "base_sha": "1", "start_sha": "2", "head_sha": "3" } });
        let answers = vec![
            ("GET projects/a%2Fb/merge_requests/5", merge),
            ("POST projects/a%2Fb/merge_requests/5/discussions", json!({})),
        ];
        let canned = Canned { answers, ..Canned::default() };
        let forge = forge(ForgeKind::GitLab);
        let comment = LineComment {
            old_path: "a".into(),
            path: "b".into(),
            old_line: None,
            line: Some(3),
            text: "x".into(),
        };
        let (sent, result) = send_review(&api(&forge, &canned), 5, &[comment]);
        assert!(sent == 1 && result.is_ok());
        let position = json!({ "position_type": "text", "base_sha": "1", "start_sha": "2",
            "head_sha": "3", "old_path": "a", "new_path": "b", "new_line": 3 });
        assert_eq!(canned.sent.lock().unwrap()[0].1, json!({ "body": "x", "position": position }));
    }
}

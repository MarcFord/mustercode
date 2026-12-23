//! GitHub, mostly through GraphQL: one request then brings everything that a
//! page shows.

use anyhow::{Context as _, Result, bail};
use mustercode_protocol::{
    Check, CheckState, Checks, Discussion, Merge, MergeWay, Place, Post, Search, Standing, Thread,
    Topic, TopicChange, TopicId, TopicKind,
};
use serde_json::{Value, json};

use super::{
    Api, LISTED, LineComment, NewMerge, Progress, is, list, number, some_text, text,
    text::{seconds, visible},
};

const TOPIC: &str = "number title url state author{login} labels(first:10){nodes{name}}";
const POSTS: &str = "totalCount nodes{author{login} createdAt body}";
const CHECKS: &str = "oid statusCheckRollup{state contexts(first:100){nodes{\
    ... on CheckRun{databaseId name status conclusion detailsUrl \
        checkSuite{app{slug} workflowRun{workflow{name}}}} \
    ... on StatusContext{context state targetUrl}}}}";

/// Asks about the repository. `variables` are declared in `declared`.
fn query(api: &Api, declared: &str, fields: &str, variables: Value) -> Result<Value> {
    let (owner, name) = api.forge.path.split_once('/').context("not a repository's path")?;
    let query = format!(
        "query($owner:String!,$name:String!{declared}){{\
         repository(owner:$owner,name:$name){{{fields}}}}}"
    );
    let mut variables = variables;
    variables["owner"] = owner.into();
    variables["name"] = name.into();
    let answer = api.send("POST", "graphql", &json!({ "query": query, "variables": variables }))?;
    let repository = answer.pointer("/data/repository").filter(|value| !value.is_null());
    repository.cloned().context("GitHub has no such repository")
}

fn mutate(api: &Api, name: &str, input: Value) -> Result<()> {
    let kind = format!("{}{}Input", name[..1].to_uppercase(), &name[1..]);
    let query = format!("mutation($input:{kind}!){{{name}(input:$input){{clientMutationId}}}}");
    let body = json!({ "query": query, "variables": { "input": input } });
    api.send("POST", "graphql", &body).map(drop)
}

fn repos(api: &Api, rest: &str) -> String {
    format!("repos/{}/{rest}", api.forge.path)
}

fn author(value: &Value) -> String {
    // Accounts that were removed have none.
    some_text(value, "/author/login").unwrap_or_else(|| "ghost".into())
}

fn topic(kind: TopicKind, value: &Value) -> Topic {
    let standing = match text(value, "/state").as_str() {
        "OPEN" if is(value, "/isDraft") => Standing::Draft,
        "OPEN" => Standing::Open,
        "MERGED" => Standing::Merged,
        _ => Standing::Closed,
    };
    Topic {
        id: TopicId { kind, number: number(value, "/number").unwrap_or_default() },
        title: text(value, "/title"),
        author: author(value),
        standing,
        labels: list(value, "/labels/nodes").map(|label| text(label, "/name")).collect(),
        url: text(value, "/url"),
    }
}

pub fn topics(api: &Api, kind: TopicKind, search: &Search) -> Result<Vec<Topic>> {
    let issue = kind == TopicKind::Issue;
    let fields = if issue { TOPIC.to_owned() } else { format!("{TOPIC} isDraft") };
    if search.contains.trim().is_empty() && !search.mine {
        // The search below can be some minutes behind.
        let (what, states) = match (issue, search.closed) {
            (true, false) => ("issues", "OPEN"),
            (true, true) => ("issues", "CLOSED"),
            (false, false) => ("pullRequests", "OPEN"),
            (false, true) => ("pullRequests", "CLOSED,MERGED"),
        };
        let order = "orderBy:{field:UPDATED_AT,direction:DESC}";
        let fields =
            format!("{what}(first:{LISTED},states:[{states}],{order}){{nodes{{{fields}}}}}");
        let answer = query(api, "", &fields, json!({}))?;
        return Ok(list(&answer, &format!("/{what}/nodes")).map(|one| topic(kind, one)).collect());
    }
    let what = if issue { "issue" } else { "pr" };
    let state = if search.closed { "closed" } else { "open" };
    let mine = if search.mine { " assignee:@me" } else { "" };
    let wanted = format!(
        "repo:{} is:{what} state:{state} sort:updated-desc{mine} {}",
        api.forge.path, search.contains
    );
    let of = if issue { "Issue" } else { "PullRequest" };
    let query = format!(
        "query($wanted:String!){{search(query:$wanted,type:ISSUE,first:{LISTED})\
         {{nodes{{... on {of}{{{fields}}}}}}}}}"
    );
    let body = json!({ "query": query, "variables": { "wanted": wanted } });
    let answer = api.send("POST", "graphql", &body)?;
    Ok(list(&answer, "/data/search/nodes").map(|one| topic(kind, one)).collect())
}

fn posts(value: &Value) -> Vec<Post> {
    let post = |post: &Value| Post {
        author: author(post),
        time: seconds(&text(post, "/createdAt")),
        text: visible(&text(post, "/body")),
    };
    list(value, "/nodes").map(post).collect()
}

fn single(post: Post) -> Thread {
    Thread { id: None, place: None, resolved: None, posts: vec![post] }
}

fn discussion(topic: Topic, value: &Value, mut threads: Vec<Thread>) -> Discussion {
    let empty = Value::Null;
    threads.extend(posts(value.pointer("/comments").unwrap_or(&empty)).into_iter().map(single));
    threads.sort_by_key(|thread| thread.posts.first().map(|post| post.time));
    let more =
        |place: &str| number(value, &format!("{place}/totalCount")).unwrap_or_default() > 100;
    Discussion {
        topic,
        time: seconds(&text(value, "/createdAt")),
        text: visible(&text(value, "/body")),
        threads,
        cut: more("/comments") || more("/reviews") || more("/reviewThreads"),
        merge: None,
    }
}

pub fn issue(api: &Api, number: u64) -> Result<Discussion> {
    let fields =
        format!("issue(number:$number){{{TOPIC} createdAt body comments(last:100){{{POSTS}}}}}");
    let answer = query(api, ",$number:Int!", &fields, json!({ "number": number }))?;
    let issue = &answer["issue"];
    Ok(discussion(topic(TopicKind::Issue, issue), issue, vec![]))
}

pub fn merge(api: &Api, number: u64) -> Result<Discussion> {
    let fields = format!(
        "viewerPermission mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed \
         pullRequest(number:$number){{{TOPIC} isDraft createdAt body headRefName baseRefName \
         headRefOid isCrossRepository mergeable mergeStateStatus reviewDecision \
         comments(last:100){{{POSTS}}} \
         reviews(last:100){{totalCount nodes{{author{{login}} createdAt body state}}}} \
         reviewThreads(last:100){{totalCount nodes{{id isResolved path line \
         comments(first:50){{{POSTS}}}}}}} \
         commits(last:1){{nodes{{commit{{{CHECKS}}}}}}}}}"
    );
    let answer = query(api, ",$number:Int!", &fields, json!({ "number": number }))?;
    let pull = &answer["pullRequest"];
    let mut threads: Vec<_> = list(pull, "/reviewThreads/nodes")
        .map(|thread| Thread {
            id: some_text(thread, "/id"),
            place: Some(Place {
                path: text(thread, "/path"),
                line: super::number(thread, "/line").and_then(|line| line.try_into().ok()),
            }),
            resolved: Some(is(thread, "/isResolved")),
            posts: posts(&thread["comments"]),
        })
        .collect();
    let reviews = list(pull, "/reviews/nodes").filter_map(|review| {
        let said = match text(review, "/state").as_str() {
            "APPROVED" => "**Approved this.**",
            "CHANGES_REQUESTED" => "**Asked for changes.**",
            _ => "",
        };
        let body = visible(&text(review, "/body"));
        let both = [said, body.as_str()].into_iter().filter(|part| !part.is_empty());
        let text = both.collect::<Vec<_>>().join("\n\n");
        let time = seconds(&super::text(review, "/createdAt"));
        (!text.is_empty()).then(|| single(Post { author: author(review), time, text }))
    });
    threads.extend(reviews);
    let topic = topic(TopicKind::Merge, pull);
    let approval = text(pull, "/reviewDecision");
    let obstacle = match (text(pull, "/mergeable").as_str(), text(pull, "/mergeStateStatus")) {
        _ if topic.standing == Standing::Draft => Some("it is a draft"),
        ("CONFLICTING", _) => Some("it has conflicts"),
        _ if approval == "REVIEW_REQUIRED" => Some("it needs an approval"),
        _ if approval == "CHANGES_REQUESTED" => Some("a reviewer asked for changes"),
        (_, state) if state == "BLOCKED" => Some("the project's rules do not allow it yet"),
        (_, state) if state == "BEHIND" => Some("it needs what is new in its base branch"),
        _ => None,
    };
    let ways = [
        ("/mergeCommitAllowed", MergeWay::Merge),
        ("/squashMergeAllowed", MergeWay::Squash),
        ("/rebaseMergeAllowed", MergeWay::Rebase),
    ];
    let writes =
        matches!(text(&answer, "/viewerPermission").as_str(), "ADMIN" | "MAINTAIN" | "WRITE");
    let allowed = ways.into_iter().filter(|(place, _)| writes && is(&answer, place));
    let details = Merge {
        from: text(pull, "/headRefName"),
        into: text(pull, "/baseRefName"),
        forked: is(pull, "/isCrossRepository"),
        commit: text(pull, "/headRefOid"),
        obstacle: obstacle.filter(|_| topic.standing.is_open()).map(Into::into),
        approved: approval == "APPROVED",
        ways: allowed.map(|(_, way)| way).collect(),
        checks: checks_of(pull.pointer("/commits/nodes/0/commit").unwrap_or(&Value::Null)),
    };
    Ok(Discussion { merge: Some(details), ..discussion(topic, pull, threads) })
}

fn state(value: &Value) -> CheckState {
    let status = text(value, "/status");
    if !status.is_empty() && status != "COMPLETED" {
        return if status == "WAITING" { CheckState::Manual } else { CheckState::Running };
    }
    let result = some_text(value, "/conclusion").unwrap_or_else(|| text(value, "/state"));
    match result.as_str() {
        "SUCCESS" => CheckState::Passed,
        "NEUTRAL" | "SKIPPED" => CheckState::Skipped,
        "CANCELLED" | "STALE" => CheckState::Stopped,
        "ACTION_REQUIRED" => CheckState::Manual,
        "PENDING" | "EXPECTED" => CheckState::Running,
        _ => CheckState::Failed,
    }
}

/// From a commit with the fields in [`CHECKS`].
fn checks_of(commit: &Value) -> Checks {
    let Some(rollup) = commit.get("statusCheckRollup").filter(|rollup| !rollup.is_null()) else {
        return Checks::default();
    };
    let check = |value: &Value| {
        let ours = text(value, "/checkSuite/app/slug") == "github-actions";
        let id = number(value, "/databaseId").filter(|_| ours);
        Check {
            id: id.map(|id| id.to_string()),
            name: some_text(value, "/name").unwrap_or_else(|| text(value, "/context")),
            group: some_text(value, "/checkSuite/workflowRun/workflow/name"),
            state: state(value),
            optional: false,
            url: some_text(value, "/detailsUrl").or_else(|| some_text(value, "/targetUrl")),
        }
    };
    Checks {
        state: Some(state(rollup)),
        list: list(rollup, "/contexts/nodes").map(check).collect(),
    }
}

pub fn progress(api: &Api, number: u64) -> Result<Progress> {
    let fields = "pullRequest(number:$number){state isDraft headRefOid \
        commits(last:1){nodes{commit{statusCheckRollup{state}}}}}";
    let answer = query(api, ",$number:Int!", fields, json!({ "number": number }))?;
    let pull = &answer["pullRequest"];
    let rollup = pull.pointer("/commits/nodes/0/commit/statusCheckRollup");
    Ok(Progress {
        standing: topic(TopicKind::Merge, pull).standing,
        commit: text(pull, "/headRefOid"),
        checks: rollup.filter(|rollup| !rollup.is_null()).map(state),
    })
}

fn made(kind: TopicKind, answer: &Value) -> Result<TopicId> {
    let number = number(answer, "/number").context("GitHub did not say its number")?;
    Ok(TopicId { kind, number })
}

pub fn new_issue(api: &Api, title: &str, body: &str) -> Result<TopicId> {
    let answer =
        api.send("POST", &repos(api, "issues"), &json!({ "title": title, "body": body }))?;
    made(TopicKind::Issue, &answer)
}

pub fn new_merge(api: &Api, new: &NewMerge) -> Result<TopicId> {
    let body = json!({
        "title": new.proposal.title,
        "body": new.proposal.text,
        "head": new.from,
        "base": new.into,
        "draft": new.draft,
    });
    made(TopicKind::Merge, &api.send("POST", &repos(api, "pulls"), &body)?)
}

pub fn merge_of(api: &Api, branch: &str) -> Result<Option<TopicId>> {
    let fields = "pullRequests(first:10,states:[OPEN],headRefName:$branch)\
        {nodes{number isCrossRepository}}";
    let answer = query(api, ",$branch:String!", fields, json!({ "branch": branch }))?;
    // A copy of the repository can have a branch of the same name.
    let own = list(&answer, "/pullRequests/nodes").find(|pull| !is(pull, "/isCrossRepository"));
    own.map(|pull| made(TopicKind::Merge, pull)).transpose()
}

pub fn change(api: &Api, id: TopicId, change: &TopicChange) -> Result<()> {
    let number = id.number;
    let state = |state: &str| {
        let what = if id.kind == TopicKind::Issue { "issues" } else { "pulls" };
        let path = repos(api, &format!("{what}/{number}"));
        api.send("PATCH", &path, &json!({ "state": state })).map(drop)
    };
    match change {
        TopicChange::Comment(text) => {
            let path = repos(api, &format!("issues/{number}/comments"));
            api.send("POST", &path, &json!({ "body": text })).map(drop)
        }
        TopicChange::Reply { thread, text } => {
            let input = json!({ "pullRequestReviewThreadId": thread, "body": text });
            mutate(api, "addPullRequestReviewThreadReply", input)
        }
        TopicChange::Resolve { thread, resolved } => {
            let name = if *resolved { "resolveReviewThread" } else { "unresolveReviewThread" };
            mutate(api, name, json!({ "threadId": thread }))
        }
        TopicChange::Close => state("closed"),
        TopicChange::Reopen => state("open"),
        TopicChange::Ready => {
            let fields = "pullRequest(number:$number){id}";
            let answer = query(api, ",$number:Int!", fields, json!({ "number": number }))?;
            let id = text(&answer, "/pullRequest/id");
            mutate(api, "markPullRequestReadyForReview", json!({ "pullRequestId": id }))
        }
        TopicChange::Approve { commit } => {
            let path = repos(api, &format!("pulls/{number}/reviews"));
            // GitHub would accept an older commit, and approve that one.
            if progress(api, number)?.commit != *commit {
                bail!("it has newer commits; look at those first");
            }
            api.send("POST", &path, &json!({ "event": "APPROVE", "commit_id": commit })).map(drop)
        }
        TopicChange::Merge { commit, way } => {
            let way = match way {
                MergeWay::Merge => "merge",
                MergeWay::Squash => "squash",
                MergeWay::Rebase => "rebase",
            };
            let path = repos(api, &format!("pulls/{number}/merge"));
            api.send("PUT", &path, &json!({ "sha": commit, "merge_method": way })).map(drop)
        }
    }
}

/// All in one review, or none.
pub fn send_review(api: &Api, number: u64, comments: &[LineComment]) -> (usize, Result<()>) {
    let comment = |comment: &LineComment| {
        let (side, line) = match comment.line {
            Some(line) => ("RIGHT", line),
            None => ("LEFT", comment.old_line.unwrap_or_default()),
        };
        json!({ "path": comment.path, "side": side, "line": line, "body": comment.text })
    };
    let comments: Vec<_> = comments.iter().map(comment).collect();
    let body = json!({ "event": "COMMENT", "comments": comments });
    match api.send("POST", &repos(api, &format!("pulls/{number}/reviews")), &body) {
        Ok(_) => (comments.len(), Ok(())),
        Err(error) => (0, Err(error)),
    }
}

pub fn default_branch(api: &Api) -> Result<String> {
    let answer = query(api, "", "defaultBranchRef{name}", json!({}))?;
    some_text(&answer, "/defaultBranchRef/name").context("the repository is empty")
}

pub fn checks(api: &Api, branch: Option<&str>) -> Result<Checks> {
    let fields = format!("target{{... on Commit{{{CHECKS}}}}}");
    let answer = match branch {
        Some(branch) => {
            let name = format!("refs/heads/{branch}");
            let fields = format!("ref(qualifiedName:$ref){{{fields}}}");
            query(api, ",$ref:String!", &fields, json!({ "ref": name }))?["ref"].take()
        }
        None => {
            query(api, "", &format!("defaultBranchRef{{{fields}}}"), json!({}))?["defaultBranchRef"]
                .take()
        }
    };
    if answer.is_null() {
        bail!("that branch is not on the server");
    }
    Ok(checks_of(&answer["target"]))
}

fn job(api: &Api, check: &str, action: &str) -> Result<String> {
    let id: u64 = check.parse().context("that is not a job")?;
    Ok(repos(api, &format!("actions/jobs/{id}/{action}")))
}

pub fn check_log(api: &Api, check: &str) -> Result<String> {
    api.ask.log(&job(api, check, "logs")?)
}

pub fn run_check(api: &Api, check: &str) -> Result<()> {
    api.ask.ask("POST", &job(api, check, "rerun")?, None).map(drop)
}

#[cfg(test)]
mod tests {
    use mustercode_protocol::ForgeKind;

    use super::{
        super::tests::{Canned, api, forge},
        *,
    };

    fn canned(answer: Value) -> Canned {
        Canned { answers: vec![("POST graphql", answer)], ..Canned::default() }
    }

    #[test]
    fn reads_a_pull_request() {
        let post = |who: &str, day: u8, body: &str| {
            let time = format!("1970-01-0{day}T00:00:00Z");
            json!({ "author": { "login": who }, "createdAt": time, "body": body })
        };
        let mut review = post("eve", 3, "");
        review["state"] = "APPROVED".into();
        let mut silent = post("eve", 3, "");
        silent["state"] = "COMMENTED".into();
        let run = |name: &str, status: &str, conclusion: Value, app: &str| {
            json!({ "databaseId": 7, "name": name, "status": status, "conclusion": conclusion,
                "checkSuite": { "app": { "slug": app },
                                "workflowRun": { "workflow": { "name": "CI" } } } })
        };
        let pull = json!({
            "number": 12, "title": "T", "url": "u", "state": "OPEN", "isDraft": false,
            "author": null, "labels": { "nodes": [{ "name": "bug" }] },
            "createdAt": "1970-01-02T00:00:00Z", "body": "text",
            "headRefName": "f", "baseRefName": "main", "headRefOid": "abc",
            "isCrossRepository": true, "mergeable": "CONFLICTING", "mergeStateStatus": "DIRTY",
            "reviewDecision": "APPROVED",
            "comments": { "totalCount": 101, "nodes": [post("ann", 4, "last")] },
            "reviews": { "totalCount": 2, "nodes": [review, silent] },
            "reviewThreads": { "totalCount": 1, "nodes": [{ "id": "t1", "isResolved": false,
                "path": "a.rs", "line": null, "comments": { "nodes": [post("bob", 2, "why")] } }] },
            "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "PENDING",
                "contexts": { "nodes": [
                    run("test", "IN_PROGRESS", Value::Null, "github-actions"),
                    run("scan", "COMPLETED", "FAILURE".into(), "other"),
                    { "context": "old", "state": "SUCCESS", "targetUrl": "w" }] } } } }] },
        });
        let answer = json!({ "data": { "repository": {
            "viewerPermission": "WRITE", "mergeCommitAllowed": false,
            "squashMergeAllowed": true, "rebaseMergeAllowed": true, "pullRequest": pull } } });
        let (forge, canned) = (forge(ForgeKind::GitHub), canned(answer));
        let found = merge(&api(&forge, &canned), 12).unwrap();
        assert_eq!((found.topic.author.as_str(), found.topic.labels.len()), ("ghost", 1));
        assert!(found.cut);
        let texts: Vec<_> = found.threads.iter().map(|t| t.posts[0].text.as_str()).collect();
        assert_eq!(texts, ["why", "**Approved this.**", "last"]);
        assert_eq!(found.threads[0].place, Some(Place { path: "a.rs".into(), line: None }));
        let merge = found.merge.unwrap();
        assert_eq!(merge.obstacle.as_deref(), Some("it has conflicts"));
        assert_eq!(merge.ways, [MergeWay::Squash, MergeWay::Rebase]);
        assert!(merge.forked && merge.approved);
        assert_eq!(merge.checks.state, Some(CheckState::Running));
        let checks: Vec<_> =
            merge.checks.list.iter().map(|c| (c.name.as_str(), c.state, c.id.as_deref())).collect();
        let expected = [
            ("test", CheckState::Running, Some("7")),
            ("scan", CheckState::Failed, None),
            ("old", CheckState::Passed, None),
        ];
        assert_eq!(checks, expected);
    }

    #[test]
    fn approves_only_the_commit_that_was_seen() {
        let answer = json!({ "data": { "repository": { "pullRequest": {
            "state": "OPEN", "headRefOid": "new" } } } });
        let forge = forge(ForgeKind::GitHub);
        let mut canned = canned(answer);
        canned.answers.push(("POST repos/a/b/pulls/3/reviews", json!({})));
        let approve = |commit: &str| TopicChange::Approve { commit: commit.into() };
        let api = api(&forge, &canned);
        assert!(change(&api, TopicId::merge(3), &approve("old")).is_err());
        change(&api, TopicId::merge(3), &approve("new")).unwrap();
        let sent = canned.sent.lock().unwrap();
        let (call, body) = sent.last().unwrap();
        assert_eq!(call, "POST repos/a/b/pulls/3/reviews");
        assert_eq!(*body, json!({ "event": "APPROVE", "commit_id": "new" }));
    }

    #[test]
    fn a_check_is_only_a_number() {
        let (forge, canned) = (forge(ForgeKind::GitHub), canned(json!({})));
        let api = api(&forge, &canned);
        assert!(job(&api, "1/../../x", "logs").is_err());
        assert_eq!(job(&api, "15", "logs").unwrap(), "repos/a/b/actions/jobs/15/logs");
    }
}

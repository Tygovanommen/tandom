//! Pull requests on Bitbucket Cloud, through its REST API ([`crate::forge::bitbucket`]).
//! Bitbucket has no assignees, labels or auto-merge, and a declined request can not be reopened.

use serde_json::{json, Value};

use super::{bool_at, list_at, parse_time, str_at, together, Check, Comment, JobRef, MergeMethod, Merging, OpenPull, Person, PickKind, Place, PullAction, PullDetails, Reviewer, ReviewerState, Side, Thread};
use crate::forge::bitbucket::{parse_pull, repo_path, Client};
use crate::http::encode;
use crate::pulls::{Checks, Remote};

fn base(remote: &Remote) -> String {
    format!("/repositories/{}", repo_path(&remote.path))
}

// ----- reading -------------------------------------------------------------------------------------

pub(super) fn details(remote: &Remote, number: u64) -> Result<PullDetails, String> {
    let client = Client::new()?;
    let one = format!("{}/pullrequests/{number}", base(remote));
    let request = client.call("GET", &one, None)?;
    // a repository access token has no user of its own
    let me = client.call("GET", "/user", None).unwrap_or_default();
    let comments = client.all_pages(&format!("{one}/comments?pagelen=100"))?;
    let statuses = client.all_pages(&format!("{one}/statuses?pagelen=100")).unwrap_or_default();
    // the request itself names the branch, but not how it may be merged into
    let branch = client.call("GET", &format!("{}/refs/branches/{}", base(remote), encode(str_at(&request, "/destination/branch/name"))), None).unwrap_or_default();
    Ok(parse(remote, &me, &request, &comments, &statuses, &branch))
}

fn person(user: &Value) -> Person {
    let name = [str_at(user, "/nickname"), str_at(user, "/display_name")].into_iter().find(|n| !n.is_empty()).unwrap_or("someone");
    Person { id: str_at(user, "/uuid").to_string(), name: name.to_string() }
}

fn parse(remote: &Remote, me: &Value, pr: &Value, comments: &[Value], statuses: &[Value], branch: &Value) -> PullDetails {
    let mut pull = parse_pull(pr);
    let checks: Vec<Check> = statuses.iter().map(parse_status).collect();
    pull.checks = together(&checks);
    let (me, author) = (person(me), pr.get("author").map(person).unwrap_or_default());
    let known = |p: &Person| !p.id.is_empty() && *p == me;
    let reviewers: Vec<Reviewer> = list_at(pr, "/participants")
        .iter()
        .filter_map(|p| {
            let state = match str_at(p, "/state") {
                "approved" => ReviewerState::Approved,
                "changes_requested" => ReviewerState::ChangesRequested,
                _ if bool_at(p, "/approved") => ReviewerState::Approved,
                _ if str_at(p, "/role") == "REVIEWER" => ReviewerState::Waiting,
                _ => return None, // took part in the talk only
            };
            Some(Reviewer { person: person(p.get("user")?), state })
        })
        .collect();
    let blocked = pull.state == crate::pulls::PrState::Draft;
    PullDetails {
        mine: known(&author),
        approved_by_me: reviewers.iter().any(|r| known(&r.person) && r.state == ReviewerState::Approved),
        merging: Merging {
            methods: methods(branch),
            blocked: blocked.then(|| "It is a draft.".into()),
            can_auto: false,
            auto_on: false,
            deletes_branch: bool_at(pr, "/close_source_branch"),
        },
        remote: remote.clone(),
        author: author.name,
        body: [str_at(pr, "/summary/raw"), str_at(pr, "/description")].into_iter().find(|b| !b.is_empty()).unwrap_or_default().to_string(),
        source_branch: str_at(pr, "/source/branch/name").to_string(),
        fork: is_fork(pr),
        reviewers,
        assignees: Vec::new(),
        labels: Vec::new(),
        checks,
        threads: parse_threads(comments),
        head_sha: str_at(pr, "/source/commit/hash").to_string(),
        base_sha: str_at(pr, "/destination/commit/hash").to_string(),
        start_sha: String::new(),
        node_id: String::new(),
        pull,
    }
}

fn is_fork(pr: &Value) -> bool {
    str_at(pr, "/source/repository/full_name") != str_at(pr, "/destination/repository/full_name")
}

fn methods(branch: &Value) -> Vec<MergeMethod> {
    let read = |name: &str| match name {
        "merge_commit" => Some(MergeMethod::Merge),
        "squash" => Some(MergeMethod::Squash),
        "fast_forward" => Some(MergeMethod::FastForward),
        _ => None,
    };
    let mut methods: Vec<MergeMethod> = list_at(branch, "/merge_strategies").iter().filter_map(|s| read(s.as_str()?)).collect();
    if methods.is_empty() {
        methods.push(MergeMethod::Merge);
    }
    let default = read(str_at(branch, "/default_merge_strategy"));
    methods.sort_by_key(|m| Some(*m) != default);
    methods
}

fn parse_status(item: &Value) -> Check {
    let state = match str_at(item, "/state") {
        "SUCCESSFUL" => Checks::Passing,
        "INPROGRESS" => Checks::Pending,
        _ => Checks::Failing,
    };
    let url = str_at(item, "/url").to_string();
    let name = [str_at(item, "/name"), str_at(item, "/key")].into_iter().find(|n| !n.is_empty()).unwrap_or("build").to_string();
    Check { name, state, job: pipeline(&url).filter(|_| state != Checks::Pending), url }
}

/// `https://bitbucket.org/acme/shop/pipelines/results/12` (older: `/addon/pipelines/home#!/results/12`):
/// a build of Bitbucket Pipelines, whose log can be read.
fn pipeline(url: &str) -> Option<JobRef> {
    let rest = url.strip_prefix("https://bitbucket.org/")?;
    let (project, results) = rest.split_once("/pipelines/").or(rest.split_once("/addon/pipelines/"))?;
    let (_, number) = results.split_once("results/")?;
    let id: String = number.chars().take_while(char::is_ascii_digit).collect();
    (!id.is_empty() && project.split('/').count() == 2).then(|| JobRef { project: project.to_string(), id })
}

/// Bitbucket gives one flat list: replies name the comment they answer.
fn parse_threads(comments: &[Value]) -> Vec<Thread> {
    let id_of = |c: &Value| c.get("id").and_then(Value::as_u64).unwrap_or(0);
    let parent_of = |c: &Value| c.pointer("/parent/id").and_then(Value::as_u64);
    let root_of = |c: &Value| {
        let mut at = id_of(c);
        let mut parent = parent_of(c);
        // a reply to a reply; the count stops a loop in bad data
        for _ in 0..comments.len() {
            let Some(up) = parent else { break };
            at = up;
            parent = comments.iter().find(|c| id_of(c) == up).and_then(parent_of);
        }
        at
    };
    let mut threads: Vec<(u64, Thread)> = Vec::new();
    let mut sorted: Vec<&Value> = comments.iter().collect();
    sorted.sort_by_key(|c| id_of(c));
    for item in sorted {
        let root = root_of(item);
        if !threads.iter().any(|(id, _)| *id == root) {
            let place = item.get("inline").filter(|i| !i.is_null()).map(|inline| {
                let line = |key: &str| inline.get(key).and_then(Value::as_u64).map(|l| l as usize);
                let (side, line) = match (line("to"), line("from")) {
                    (Some(to), _) => (Side::New, Some(to)),
                    (None, from) => (if from.is_some() { Side::Old } else { Side::New }, from),
                };
                let outdated = bool_at(inline, "/outdated");
                Place { path: str_at(inline, "/path").to_string(), side, line: line.filter(|_| !outdated), outdated }
            });
            let resolved = item.get("resolution").is_some_and(|r| !r.is_null());
            let thread = Thread { id: root.to_string(), reply_to: Some(root.to_string()), resolvable: place.is_some(), place, resolved, comments: Vec::new() };
            threads.push((root, thread));
        }
        if bool_at(item, "/deleted") {
            continue;
        }
        if let Some((_, thread)) = threads.iter_mut().find(|(id, _)| *id == root) {
            thread.comments.push(Comment {
                id: id_of(item).to_string(),
                author: item.get("user").map(person).unwrap_or_default().name,
                body: str_at(item, "/content/raw").to_string(),
                time: parse_time(str_at(item, "/created_on")),
            });
        }
    }
    threads.into_iter().map(|(_, thread)| thread).filter(|t| !t.comments.is_empty()).collect()
}

pub(super) fn list_open(remote: &Remote) -> Result<Vec<OpenPull>, String> {
    let client = Client::new()?;
    let me = client.call("GET", "/user", None).map(|v| person(&v)).unwrap_or_default();
    // reviewers are not in a list unless asked for
    let found = client.call("GET", &format!("{}/pullrequests?state=OPEN&sort=-updated_on&pagelen=50&fields=%2Bvalues.reviewers,%2Bvalues.participants", base(remote)), None)?;
    Ok(parse_open(&me, &found))
}

fn parse_open(me: &Person, found: &Value) -> Vec<OpenPull> {
    let is_me = |user: &Value| !me.id.is_empty() && str_at(user, "/uuid") == me.id;
    list_at(found, "/values")
        .iter()
        .map(|pr| OpenPull {
            pull: parse_pull(pr),
            author: pr.get("author").map(person).unwrap_or_default().name,
            mine: pr.get("author").is_some_and(is_me),
            waits_for_me: list_at(pr, "/reviewers").iter().any(is_me)
                && !list_at(pr, "/participants").iter().any(|p| p.get("user").is_some_and(is_me) && !str_at(p, "/state").is_empty()),
            source_branch: str_at(pr, "/source/branch/name").to_string(),
            fork: is_fork(pr),
        })
        .collect()
}

pub(super) fn candidates(remote: &Remote, kind: PickKind) -> Result<Vec<Person>, String> {
    if kind != PickKind::Reviewers {
        return Err("Bitbucket has no assignees or labels.".into());
    }
    let workspace = remote.path.split('/').next().unwrap_or_default();
    let members = Client::new()?.all_pages(&format!("/workspaces/{}/members?pagelen=100", encode(workspace)))?;
    Ok(members.iter().filter_map(|m| m.get("user")).map(person).collect())
}

/// The logs of the steps that failed (all of them when none did).
pub(super) fn job_log(job: &JobRef) -> Result<String, String> {
    let client = Client::new()?;
    let build = format!("/repositories/{}/pipelines/{}", repo_path(&job.project), job.id);
    let steps = client.all_pages(&format!("{build}/steps/?pagelen=100"))?;
    let failed = |step: &&Value| matches!(str_at(step, "/state/result/name"), "FAILED" | "ERROR");
    let mut wanted: Vec<&Value> = steps.iter().filter(failed).collect();
    if wanted.is_empty() {
        wanted = steps.iter().collect();
    }
    let mut out = String::new();
    for step in wanted {
        let answer = client.answer("GET", &format!("{build}/steps/{}/log", encode(str_at(step, "/uuid"))), None);
        out.push_str(&format!("=== {} ===\n", str_at(step, "/name")));
        out.push_str(&answer.unwrap_or_else(|e| e));
        out.push('\n');
    }
    Ok(out)
}

// ----- doing ---------------------------------------------------------------------------------------

/// The request of `action`: method, path below the pull request and body.
fn rest(of: &PullDetails, action: &PullAction) -> Result<(&'static str, String, Option<Value>), String> {
    let said = |text: &str| json!({ "raw": text });
    // Bitbucket takes what is left out of a PUT as emptied: always the whole of it.
    let whole = |title: &str, body: &str, reviewers: Vec<&str>, draft: bool| {
        let reviewers: Vec<Value> = reviewers.into_iter().map(|uuid| json!({ "uuid": uuid })).collect();
        json!({ "title": title.trim(), "description": body, "reviewers": reviewers, "draft": draft, "close_source_branch": of.merging.deletes_branch,
                "destination": { "branch": { "name": of.pull.base } } })
    };
    let now: Vec<&str> = of.reviewers.iter().map(|r| r.person.id.as_str()).collect();
    let draft = of.pull.state == crate::pulls::PrState::Draft;
    Ok(match action {
        PullAction::Comment(text) => ("POST", "/comments".into(), Some(json!({ "content": said(text) }))),
        PullAction::Reply { to, text } => {
            let to: u64 = to.parse().map_err(|_| "This comment can not be replied to.")?;
            ("POST", "/comments".into(), Some(json!({ "content": said(text), "parent": { "id": to } })))
        }
        PullAction::CommentOnLine(c) => {
            let (key, path) = match c.side {
                Side::Old => ("from", c.old_path.as_deref().unwrap_or(&c.path)),
                Side::New => ("to", c.path.as_str()),
            };
            ("POST", "/comments".into(), Some(json!({ "content": said(&c.text), "inline": { "path": path, key: c.line } })))
        }
        PullAction::Resolve { thread, resolved: true } => ("POST", format!("/comments/{thread}/resolve"), Some(json!({}))),
        PullAction::Resolve { thread, resolved: false } => ("DELETE", format!("/comments/{thread}/resolve"), None),
        PullAction::Approve => ("POST", "/approve".into(), Some(json!({}))),
        PullAction::Unapprove => ("DELETE", "/approve".into(), None),
        PullAction::RequestChanges(_) => ("POST", "/request-changes".into(), Some(json!({}))),
        PullAction::SetDraft(on) => ("PUT", String::new(), Some(whole(&of.pull.title, &of.body, now, *on))),
        PullAction::Edit { title, body } => ("PUT", String::new(), Some(whole(title, body, now, draft))),
        PullAction::Pick { chosen, .. } => ("PUT", String::new(), Some(whole(&of.pull.title, &of.body, chosen.iter().map(|p| p.id.as_str()).collect(), draft))),
        PullAction::Close => ("POST", "/decline".into(), Some(json!({}))),
        PullAction::Merge { method, delete_branch, auto: false } => {
            let strategy = match method {
                MergeMethod::Squash => "squash",
                MergeMethod::FastForward => "fast_forward",
                MergeMethod::Merge | MergeMethod::Rebase => "merge_commit",
            };
            ("POST", "/merge".into(), Some(json!({ "type": "pullrequest_merge_parameters", "merge_strategy": strategy, "close_source_branch": delete_branch })))
        }
        PullAction::Reopen => return Err("A declined pull request on Bitbucket can not be opened again.".into()),
        PullAction::Merge { .. } | PullAction::CancelAutoMerge => return Err("Bitbucket does not merge by itself.".into()),
    })
}

pub(super) fn act(of: &PullDetails, action: &PullAction) -> Result<String, String> {
    let client = Client::new()?;
    let one = format!("{}/pullrequests/{}", base(&of.remote), of.pull.number);
    // Bitbucket merges whatever is there now, so look whether that is what the user saw.
    if matches!(action, PullAction::Merge { .. } | PullAction::Approve) {
        let now = client.call("GET", &format!("{one}?fields=source.commit.hash"), None)?;
        if str_at(&now, "/source/commit/hash") != of.head_sha {
            return Err("It has new commits since you opened it. Refresh and look at them first.".into());
        }
    }
    if let PullAction::RequestChanges(text) = action {
        client.call("POST", &format!("{one}/comments"), Some(&json!({ "content": { "raw": text } })))?;
    }
    let (method, path, body) = rest(of, action)?;
    client.call(method, &format!("{one}{path}"), body.as_ref())?;
    Ok(match action {
        PullAction::Comment(_) | PullAction::Reply { .. } | PullAction::CommentOnLine(_) => "Sent.",
        PullAction::Resolve { resolved: true, .. } => "Resolved.",
        PullAction::Resolve { .. } => "Open again.",
        PullAction::Approve => "Approved.",
        PullAction::Unapprove => "Approval taken back.",
        PullAction::RequestChanges(_) => "Changes requested.",
        PullAction::SetDraft(true) => "It is a draft now.",
        PullAction::SetDraft(false) => "Ready for review.",
        PullAction::Close => "Declined.",
        PullAction::Merge { .. } => "Merged.",
        _ => "Saved.",
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::Forge;

    fn sample() -> PullDetails {
        let remote = Remote { forge: Forge::Bitbucket, host: "bitbucket.org".into(), path: "acme/shop".into() };
        let user = |id: &str| json!({ "uuid": format!("{{{id}}}"), "nickname": id });
        let repo = json!({ "full_name": "acme/shop" });
        let pr = json!({
            "id": 3, "title": "Login", "state": "OPEN", "summary": { "raw": "Text" }, "author": user("ann"),
            "source": { "branch": { "name": "feature/login" }, "commit": { "hash": "h" }, "repository": repo },
            "destination": { "branch": { "name": "main" }, "commit": { "hash": "b" }, "repository": repo },
            "participants": [{ "user": user("me"), "role": "REVIEWER", "approved": true, "state": "approved" }, { "user": user("bob"), "role": "REVIEWER", "approved": false, "state": null }, { "user": user("eve"), "role": "PARTICIPANT", "approved": false }]
        });
        let comments = vec![
            json!({ "id": 12, "parent": { "id": 11 }, "content": { "raw": "again" }, "user": user("bob") }),
            json!({ "id": 10, "content": { "raw": "Why?" }, "user": user("bob"), "created_on": "2026-12-22T10:00:00.123456+00:00", "inline": { "path": "a.php", "to": 7, "from": null } }),
            json!({ "id": 11, "parent": { "id": 10 }, "content": { "raw": "Because" }, "user": user("ann") }),
            json!({ "id": 13, "deleted": true, "content": { "raw": "" }, "user": user("bob") }),
        ];
        let statuses = vec![json!({ "name": "Build", "state": "FAILED", "url": "https://bitbucket.org/acme/shop/pipelines/results/12" }), json!({ "key": "ext", "state": "SUCCESSFUL", "url": "https://ci.example.com/1" })];
        let branch = json!({ "merge_strategies": ["merge_commit", "squash", "rebase_merge"], "default_merge_strategy": "squash" });
        parse(&remote, &user("me"), &pr, &comments, &statuses, &branch)
    }

    #[test]
    fn a_request_is_read() {
        let pr = sample();
        assert!(pr.approved_by_me && !pr.mine && !pr.fork);
        assert_eq!(pr.reviewers.len(), 2, "who only commented is no reviewer");
        assert_eq!(pr.threads.len(), 1);
        let said: Vec<_> = pr.threads[0].comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(said, ["Why?", "Because", "again"], "a reply to a reply is in the same thread");
        assert_eq!(pr.pull.checks, Checks::Failing);
        assert_eq!(pr.checks[0].job, Some(JobRef { project: "acme/shop".into(), id: "12".into() }));
        assert_eq!(pr.checks[1].job, None);
        assert_eq!(pr.merging.methods, [MergeMethod::Squash, MergeMethod::Merge]);
    }

    #[test]
    fn an_edit_keeps_the_reviewers() {
        let (method, _, body) = rest(&sample(), &PullAction::Edit { title: "New".into(), body: "B".into() }).unwrap();
        let body = body.unwrap();
        assert_eq!(method, "PUT");
        assert_eq!(body["reviewers"], json!([{ "uuid": "{me}" }, { "uuid": "{bob}" }]));
        assert_eq!((&body["title"], &body["draft"]), (&json!("New"), &json!(false)));
    }
}

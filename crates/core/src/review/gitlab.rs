//! Merge requests on GitLab, through `glab api` (REST; "request changes" and draft only exist in
//! GraphQL).

use serde_json::{json, Value};

use super::{bool_at, list_at, parse_time, str_at, together, Check, Comment, JobRef, Lines, MergeMethod, Merging, OpenPull, Person, PickKind, Place, PullAction, PullDetails, Reviewer, ReviewerState, Side, Thread};
use crate::forge::{run_cli_input, Forge};
use crate::http::encode;
use crate::pulls::{cli, cli_error, gitlab_approved, parse_gitlab, Checks, Remote, Review};

/// At most this many pages of 100.
const MAX_PAGES: usize = 10;

fn raw(remote: &Remote, method: &str, endpoint: &str, body: Option<&Value>) -> Result<String, String> {
    let cli = cli(Forge::GitLab)?;
    let mut args = vec!["api", "--method", method, endpoint];
    if body.is_some() {
        args.extend(["--input", "-", "-H", "Content-Type: application/json"]);
    }
    let (ok, out, err) = run_cli_input(&cli, &args, Some(&remote.host), body.map(|b| b.to_string().into_bytes()));
    if ok {
        Ok(out)
    } else {
        Err(cli_error(Forge::GitLab, &out, &err))
    }
}

fn call(remote: &Remote, method: &str, endpoint: &str, body: Option<&Value>) -> Result<Value, String> {
    let out = raw(remote, method, endpoint, body)?;
    if out.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&out).map_err(|e| format!("Unexpected answer from glab: {e}"))
}

/// Every item of a paged list.
fn all(remote: &Remote, endpoint: &str) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    let mark = if endpoint.contains('?') { '&' } else { '?' };
    for page in 1..=MAX_PAGES {
        let answer = call(remote, "GET", &format!("{endpoint}{mark}per_page=100&page={page}"), None)?;
        let count = list_at(&answer, "").len();
        items.extend(list_at(&answer, "").iter().cloned());
        if count < 100 {
            break;
        }
    }
    Ok(items)
}

fn project(remote: &Remote) -> String {
    format!("projects/{}", encode(&remote.path))
}

// ----- reading -------------------------------------------------------------------------------------

/// What [`details`] asks for, at the same time.
struct Answers {
    me: Value,
    request: Value,
    approvals: Value,
    reviewers: Value,
    repo: Value,
    threads: Vec<Value>,
}

pub(super) fn details(remote: &Remote, number: u64) -> Result<PullDetails, String> {
    let project = project(remote);
    let one = format!("{project}/merge_requests/{number}");
    let get = |endpoint: String| move || call(remote, "GET", &endpoint, None);
    let answers = std::thread::scope(|scope| {
        let me = scope.spawn(get("user".into()));
        let request = scope.spawn(get(one.clone()));
        let approvals = scope.spawn(get(format!("{one}/approvals")));
        let reviewers = scope.spawn(get(format!("{one}/reviewers")));
        let repo = scope.spawn(get(project.clone()));
        let threads = scope.spawn(|| all(remote, &format!("{one}/discussions")));
        fn done<T>(handle: std::thread::ScopedJoinHandle<'_, Result<T, String>>) -> Result<T, String> {
            handle.join().unwrap_or_else(|_| Err("The request to GitLab broke off.".into()))
        }
        Ok::<_, String>(Answers {
            request: done(request)?,
            me: done(me)?,
            repo: done(repo)?,
            threads: done(threads)?,
            // only extra: an older GitLab may not have them
            approvals: done(approvals).unwrap_or_default(),
            reviewers: done(reviewers).unwrap_or_default(),
        })
    })?;
    // The pipeline runs in the fork for a request from one.
    let pipeline = answers.request.get("head_pipeline").filter(|p| !p.is_null());
    let jobs = match pipeline.and_then(|p| Some((p.get("project_id")?.as_u64()?, p.get("id")?.as_u64()?))) {
        Some((project, id)) => all(remote, &format!("projects/{project}/pipelines/{id}/jobs"))
            .unwrap_or_default()
            .iter()
            .map(|job| parse_job(project, job))
            .collect(),
        None => Vec::new(),
    };
    Ok(parse(remote, &answers, jobs))
}

fn person(user: &Value) -> Person {
    Person { id: user.get("id").and_then(Value::as_u64).unwrap_or(0).to_string(), name: str_at(user, "/username").to_string() }
}

fn parse(remote: &Remote, answers: &Answers, checks: Vec<Check>) -> PullDetails {
    let mr = &answers.request;
    let me = str_at(&answers.me, "/username");
    let mut pull = parse_gitlab(mr);
    // manual jobs and jobs that may fail are the pipeline's business; without jobs its own state
    if pull.checks == Checks::None {
        pull.checks = together(&checks);
    }
    if pull.review.is_none() && gitlab_approved(&answers.approvals) {
        pull.review = Some(Review::Approved);
    }
    let approved: Vec<Person> = list_at(&answers.approvals, "/approved_by").iter().filter_map(|a| a.get("user")).map(person).collect();
    let mut reviewers: Vec<Reviewer> = list_at(mr, "/reviewers")
        .iter()
        .map(|user| {
            let person = person(user);
            let said = list_at(&answers.reviewers, "").iter().find(|r| r.pointer("/user/id") == user.get("id")).map(|r| str_at(r, "/state"));
            let state = match said {
                _ if approved.contains(&person) => ReviewerState::Approved,
                Some("approved") => ReviewerState::Approved,
                Some("requested_changes") => ReviewerState::ChangesRequested,
                Some("reviewed") => ReviewerState::Commented,
                _ => ReviewerState::Waiting,
            };
            Reviewer { person, state }
        })
        .collect();
    // anyone may approve, asked or not
    for person in &approved {
        if !reviewers.iter().any(|r| r.person == *person) {
            reviewers.push(Reviewer { person: person.clone(), state: ReviewerState::Approved });
        }
    }
    let author = str_at(mr, "/author/username").to_string();
    PullDetails {
        mine: author == me && !me.is_empty(),
        approved_by_me: approved.iter().any(|p| p.name == me),
        merging: merging(&answers.repo, mr, pull.checks),
        remote: remote.clone(),
        author,
        body: str_at(mr, "/description").to_string(),
        source_branch: str_at(mr, "/source_branch").to_string(),
        fork: mr.get("source_project_id") != mr.get("target_project_id"),
        reviewers,
        assignees: list_at(mr, "/assignees").iter().map(person).collect(),
        labels: list_at(mr, "/labels").iter().filter_map(Value::as_str).map(str::to_string).collect(),
        checks,
        threads: answers.threads.iter().filter_map(parse_thread).collect(),
        head_sha: [str_at(mr, "/diff_refs/head_sha"), str_at(mr, "/sha")].into_iter().find(|s| !s.is_empty()).unwrap_or_default().to_string(),
        base_sha: str_at(mr, "/diff_refs/base_sha").to_string(),
        start_sha: str_at(mr, "/diff_refs/start_sha").to_string(),
        node_id: String::new(),
        pull,
    }
}

fn parse_job(project: u64, job: &Value) -> Check {
    let state = match str_at(job, "/status") {
        "success" => Checks::Passing,
        // may fail without failing the pipeline
        "failed" if bool_at(job, "/allow_failure") => Checks::None,
        "failed" | "canceled" => Checks::Failing,
        "manual" | "skipped" => Checks::None,
        _ => Checks::Pending,
    };
    let (stage, name) = (str_at(job, "/stage"), str_at(job, "/name"));
    let ran = matches!(str_at(job, "/status"), "success" | "failed" | "running" | "canceled");
    let id = job.get("id").and_then(Value::as_u64).filter(|_| ran);
    Check {
        name: if stage.is_empty() || stage == name { name.to_string() } else { format!("{stage} / {name}") },
        state,
        url: str_at(job, "/web_url").to_string(),
        job: id.map(|id| JobRef { project: project.to_string(), id: id.to_string() }),
    }
}

/// A discussion; `None` for what GitLab writes itself ("added 2 commits").
fn parse_thread(item: &Value) -> Option<Thread> {
    let notes: Vec<&Value> = list_at(item, "/notes").iter().filter(|n| !bool_at(n, "/system")).collect();
    let first = notes.first()?;
    let place = first.get("position").filter(|p| !p.is_null()).map(|position| {
        let line = |key: &str| position.get(key).and_then(Value::as_u64).map(|l| l as usize);
        let (side, line) = match (line("new_line"), line("old_line")) {
            (Some(new), _) => (Side::New, Some(new)),
            (None, old) => (Side::Old, old),
        };
        let path = str_at(position, if side == Side::Old { "/old_path" } else { "/new_path" });
        Place { path: path.to_string(), side, line, outdated: false }
    });
    let resolvable = notes.iter().any(|n| bool_at(n, "/resolvable"));
    let id = str_at(item, "/id").to_string();
    Some(Thread {
        reply_to: Some(id.clone()),
        id,
        place,
        resolvable,
        resolved: resolvable && notes.iter().filter(|n| bool_at(n, "/resolvable")).all(|n| bool_at(n, "/resolved")),
        comments: notes
            .iter()
            .map(|note| Comment {
                id: note.get("id").and_then(Value::as_u64).unwrap_or(0).to_string(),
                author: str_at(note, "/author/username").to_string(),
                body: str_at(note, "/body").to_string(),
                time: parse_time(str_at(note, "/created_at")),
            })
            .collect(),
    })
}

fn merging(repo: &Value, mr: &Value, checks: Checks) -> Merging {
    let methods = match str_at(repo, "/squash_option") {
        "never" => vec![MergeMethod::Merge],
        "always" => vec![MergeMethod::Squash],
        "default_on" => vec![MergeMethod::Squash, MergeMethod::Merge],
        _ if bool_at(mr, "/squash") => vec![MergeMethod::Squash, MergeMethod::Merge],
        _ => vec![MergeMethod::Merge, MergeMethod::Squash],
    };
    let base = str_at(mr, "/target_branch");
    let may = bool_at(mr, "/user/can_merge");
    let status = str_at(mr, "/detailed_merge_status");
    let blocked = match status {
        _ if !may => Some("You may not merge into this branch.".to_string()),
        // it is still finding out, or an older GitLab without this field
        "mergeable" | "" | "checking" | "unchecked" | "preparing" | "approvals_syncing" => None,
        "conflict" | "broken_status" => Some(format!("It has conflicts with {base}.")),
        "ci_must_pass" => Some("Its pipeline must pass first.".into()),
        "ci_still_running" => Some("Its pipeline is still running.".into()),
        "discussions_not_resolved" => Some("There are open threads: resolve them first.".into()),
        "draft_status" => Some("It is a draft.".into()),
        "need_rebase" => Some(format!("It is behind {base}: rebase it first.")),
        "not_approved" => Some("It needs an approval.".into()),
        "requested_changes" => Some("Changes were requested.".into()),
        "not_open" => Some("It is not open.".into()),
        other => Some(format!("GitLab says: {}.", other.replace('_', " "))),
    };
    Merging {
        methods,
        blocked,
        can_auto: may && checks == Checks::Pending && matches!(status, "ci_still_running" | "ci_must_pass" | "mergeable"),
        auto_on: bool_at(mr, "/merge_when_pipeline_succeeds"),
        deletes_branch: bool_at(mr, "/force_remove_source_branch") || bool_at(mr, "/should_remove_source_branch"),
    }
}

pub(super) fn list_open(remote: &Remote) -> Result<Vec<OpenPull>, String> {
    let me = call(remote, "GET", "user", None)?;
    let found = call(remote, "GET", &format!("{}/merge_requests?state=opened&order_by=updated_at&per_page=100", project(remote)), None)?;
    Ok(parse_open(str_at(&me, "/username"), &found))
}

fn parse_open(me: &str, found: &Value) -> Vec<OpenPull> {
    list_at(found, "")
        .iter()
        .map(|mr| {
            let author = str_at(mr, "/author/username").to_string();
            OpenPull {
                pull: parse_gitlab(mr),
                mine: author == me && !me.is_empty(),
                waits_for_me: list_at(mr, "/reviewers").iter().any(|r| str_at(r, "/username") == me && !me.is_empty()),
                author,
                source_branch: str_at(mr, "/source_branch").to_string(),
                fork: mr.get("source_project_id") != mr.get("target_project_id"),
            }
        })
        .collect()
}

pub(super) fn candidates(remote: &Remote, kind: PickKind) -> Result<Vec<Person>, String> {
    let project = project(remote);
    if kind == PickKind::Labels {
        let label = |l: &Value| Person { id: str_at(l, "/name").to_string(), name: str_at(l, "/name").to_string() };
        return Ok(all(remote, &format!("{project}/labels"))?.iter().map(label).collect());
    }
    Ok(all(remote, &format!("{project}/members/all"))?.iter().filter(|m| str_at(m, "/state") == "active").map(person).collect())
}

pub(super) fn job_log(remote: &Remote, job: &JobRef) -> Result<String, String> {
    raw(remote, "GET", &format!("projects/{}/jobs/{}/trace", job.project, job.id), None)
}

// ----- doing ---------------------------------------------------------------------------------------

/// The REST request of `action`: method, path below the merge request and body.
fn rest(of: &PullDetails, action: &PullAction, lines: Option<Lines>) -> Option<(&'static str, String, Value)> {
    let ids = |chosen: &[Person]| -> Vec<u64> { chosen.iter().filter_map(|p| p.id.parse().ok()).collect() };
    Some(match action {
        PullAction::Comment(text) => ("POST", "/notes".into(), json!({ "body": text })),
        // what should change is a comment; the state itself is set after it
        PullAction::RequestChanges(text) => ("POST", "/notes".into(), json!({ "body": text })),
        PullAction::Reply { to, text } => ("POST", format!("/discussions/{to}/notes"), json!({ "body": text })),
        PullAction::CommentOnLine(c) => {
            let (old, new) = lines.unwrap_or(if c.side == Side::Old { (Some(c.line), None) } else { (None, Some(c.line)) });
            let mut position = json!({
                "position_type": "text", "base_sha": of.base_sha, "start_sha": of.start_sha, "head_sha": of.head_sha,
                "new_path": c.path, "old_path": c.old_path.as_deref().unwrap_or(&c.path),
            });
            if let Some(old) = old {
                position["old_line"] = json!(old);
            }
            if let Some(new) = new {
                position["new_line"] = json!(new);
            }
            ("POST", "/discussions".into(), json!({ "body": c.text, "position": position }))
        }
        PullAction::Resolve { thread, resolved } => ("PUT", format!("/discussions/{thread}"), json!({ "resolved": resolved })),
        PullAction::Approve => ("POST", "/approve".into(), json!({ "sha": of.head_sha })),
        PullAction::Unapprove => ("POST", "/unapprove".into(), json!({})),
        PullAction::Edit { title, body } => ("PUT", String::new(), json!({ "title": title.trim(), "description": body })),
        PullAction::Close => ("PUT", String::new(), json!({ "state_event": "close" })),
        PullAction::Reopen => ("PUT", String::new(), json!({ "state_event": "reopen" })),
        PullAction::Pick { kind, chosen } => {
            let body = match kind {
                PickKind::Reviewers => json!({ "reviewer_ids": ids(chosen) }),
                PickKind::Assignees => json!({ "assignee_ids": ids(chosen) }),
                PickKind::Labels => json!({ "labels": chosen.iter().map(|p| p.id.as_str()).collect::<Vec<_>>().join(",") }),
            };
            ("PUT", String::new(), body)
        }
        PullAction::Merge { method, delete_branch, auto } => {
            let mut body = json!({ "sha": of.head_sha, "squash": *method == MergeMethod::Squash, "should_remove_source_branch": delete_branch });
            if *auto {
                // the new name, and the one GitLab before 17.11 knows
                body["auto_merge"] = json!(true);
                body["merge_when_pipeline_succeeds"] = json!(true);
            }
            ("PUT", "/merge".into(), body)
        }
        PullAction::CancelAutoMerge => ("POST", "/cancel_merge_when_pipeline_succeeds".into(), json!({})),
        PullAction::SetDraft(_) => return None,
    })
}

/// A GraphQL mutation on the merge request; what it refuses is in `errors` of its own answer.
fn mutate(of: &PullDetails, name: &str, input: &str, extra: Value) -> Result<(), String> {
    let mut fields = json!({ "projectPath": of.remote.path, "iid": of.pull.number.to_string() });
    if let (Some(fields), Some(extra)) = (fields.as_object_mut(), extra.as_object()) {
        fields.extend(extra.clone());
    }
    let query = format!("mutation($input: {input}!) {{ {name}(input: $input) {{ errors }} }}");
    let answer = call(&of.remote, "POST", "graphql", Some(&json!({ "query": query, "variables": { "input": fields } })))?;
    let refused = list_at(&answer, &format!("/data/{name}/errors")).iter().filter_map(Value::as_str);
    let wrong = list_at(&answer, "/errors").iter().map(|e| str_at(e, "/message"));
    match refused.chain(wrong).next() {
        Some(why) => Err(why.to_string()),
        None => Ok(()),
    }
}

pub(super) fn act(of: &PullDetails, action: &PullAction, lines: Option<Lines>) -> Result<String, String> {
    if let Some((method, path, body)) = rest(of, action, lines) {
        let endpoint = format!("{}/merge_requests/{}{path}", project(&of.remote), of.pull.number);
        call(&of.remote, method, &endpoint, Some(&body))?;
    }
    Ok(match action {
        PullAction::SetDraft(draft) => {
            mutate(of, "mergeRequestSetDraft", "MergeRequestSetDraftInput", json!({ "draft": draft }))?;
            if *draft { "It is a draft now." } else { "Ready for review." }
        }
        PullAction::RequestChanges(_) => {
            mutate(of, "mergeRequestRequestChanges", "MergeRequestRequestChangesInput", json!({}))
                .map_err(|e| format!("Your comment was sent, but GitLab did not mark it as changes requested: {e}"))?;
            "Changes requested."
        }
        PullAction::Resolve { resolved: true, .. } => "Resolved.",
        PullAction::Resolve { .. } | PullAction::Reopen => "Open again.",
        PullAction::Approve => "Approved.",
        PullAction::Unapprove => "Approval taken back.",
        PullAction::Close => "Closed.",
        PullAction::Merge { auto: true, .. } => "GitLab merges it once its pipeline passes.",
        PullAction::Merge { .. } => "Merged.",
        PullAction::CancelAutoMerge => "It is not merged by itself any more.",
        PullAction::Edit { .. } | PullAction::Pick { .. } => "Saved.",
        PullAction::Comment(_) | PullAction::Reply { .. } | PullAction::CommentOnLine(_) => "Sent.",
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::NewLineComment;

    fn sample() -> PullDetails {
        let remote = Remote { forge: Forge::GitLab, host: "gitlab.com".into(), path: "acme/web/shop".into() };
        let user = |id: u64, name: &str| json!({ "id": id, "username": name });
        let answers = Answers {
            me: user(1, "me"),
            request: json!({
                "iid": 7, "title": "Login", "state": "opened", "draft": false, "web_url": "https://gitlab.com/x", "target_branch": "main", "source_branch": "feature/login",
                "description": "Text", "author": user(2, "ann"), "reviewers": [user(1, "me"), user(3, "bob")], "assignees": [], "labels": ["bug"],
                "source_project_id": 5, "target_project_id": 5, "sha": "h", "diff_refs": { "base_sha": "b", "start_sha": "s", "head_sha": "h" },
                "detailed_merge_status": "discussions_not_resolved", "user": { "can_merge": true }, "force_remove_source_branch": true,
                "head_pipeline": { "id": 1, "project_id": 5, "status": "success" }
            }),
            approvals: json!({ "approved": true, "approved_by": [{ "user": user(1, "me") }] }),
            reviewers: json!([{ "user": user(3, "bob"), "state": "requested_changes" }]),
            repo: json!({ "squash_option": "default_on" }),
            threads: vec![
                json!({ "id": "sys", "notes": [{ "id": 1, "system": true, "body": "added 1 commit" }] }),
                json!({ "id": "d1", "notes": [
                    { "id": 2, "body": "Why?", "author": user(3, "bob"), "created_at": "2026-12-22T10:00:00.000Z", "resolvable": true, "resolved": false, "position": { "new_path": "a.php", "old_path": "a.php", "new_line": 7, "old_line": null } },
                    { "id": 3, "body": "Because", "author": user(2, "ann"), "resolvable": true, "resolved": false }] }),
                json!({ "id": "d2", "notes": [{ "id": 4, "body": "gone", "author": user(3, "bob"), "resolvable": true, "resolved": true, "position": { "new_path": "b.php", "old_path": "old.php", "new_line": null, "old_line": 3 } }] }),
            ],
        };
        let jobs = vec![parse_job(5, &json!({ "id": 9, "name": "test", "stage": "check", "status": "success", "web_url": "u" }))];
        parse(&remote, &answers, jobs)
    }

    #[test]
    fn a_request_is_read() {
        let mr = sample();
        assert!(!mr.mine && mr.approved_by_me && !mr.fork);
        assert_eq!(mr.pull.review, Some(Review::Approved));
        let states: Vec<_> = mr.reviewers.iter().map(|r| r.state).collect();
        assert_eq!(states, [ReviewerState::Approved, ReviewerState::ChangesRequested]);
        assert_eq!(mr.threads.len(), 2, "GitLab's own notes are no comments");
        assert_eq!((mr.threads[0].comments.len(), mr.unresolved()), (2, 1));
        let old = mr.threads[1].place.as_ref().unwrap();
        assert_eq!((old.path.as_str(), old.side, old.line), ("old.php", Side::Old, Some(3)));
        assert_eq!(mr.merging.methods, [MergeMethod::Squash, MergeMethod::Merge]);
        assert!(mr.merging.blocked.as_deref().unwrap().contains("open threads"));
        assert_eq!(mr.checks[0].name, "check / test");
    }

    #[test]
    fn jobs_that_may_fail_do_not_fail_the_request() {
        let job = |status: &str, allowed: bool| parse_job(1, &json!({ "id": 1, "name": "x", "status": status, "allow_failure": allowed }));
        assert_eq!(job("failed", true).state, Checks::None);
        assert_eq!(job("failed", false).state, Checks::Failing);
        assert!(job("failed", false).job.is_some() && job("manual", false).job.is_none());
    }

    #[test]
    fn a_line_comment_has_the_whole_position() {
        let mr = sample();
        let comment = NewLineComment { path: "a.php".into(), old_path: Some("old.php".into()), side: Side::New, line: 7, start_line: None, text: "x".into() };
        let (_, path, body) = rest(&mr, &PullAction::CommentOnLine(comment.clone()), Some((Some(6), Some(7)))).unwrap();
        assert_eq!(path, "/discussions");
        assert_eq!(
            body["position"],
            json!({ "position_type": "text", "base_sha": "b", "start_sha": "s", "head_sha": "h", "new_path": "a.php", "old_path": "old.php", "old_line": 6, "new_line": 7 })
        );
        let (_, _, body) = rest(&mr, &PullAction::CommentOnLine(comment), Some((None, Some(7)))).unwrap();
        assert!(body["position"].get("old_line").is_none());
    }

    #[test]
    fn picks_and_merges_are_one_request() {
        let mr = sample();
        let chosen = vec![Person { id: "3".into(), name: "bob".into() }];
        let (_, _, body) = rest(&mr, &PullAction::Pick { kind: PickKind::Reviewers, chosen }, None).unwrap();
        assert_eq!(body, json!({ "reviewer_ids": [3] }));
        let (method, path, body) = rest(&mr, &PullAction::Merge { method: MergeMethod::Squash, delete_branch: true, auto: false }, None).unwrap();
        assert_eq!((method, path.as_str()), ("PUT", "/merge"));
        assert_eq!(body, json!({ "sha": "h", "squash": true, "should_remove_source_branch": true }));
    }
}

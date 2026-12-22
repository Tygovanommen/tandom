//! Pull requests on GitHub, through `gh api`: one GraphQL query reads a request with its threads
//! and checks; changes go through REST where it has them (a comment made with GraphQL can end up
//! in a pending review that nobody sees).

use serde_json::{json, Value};

use super::{bool_at, difference, list_at, parse_time, str_at, together, Check, Comment, JobRef, MergeMethod, Merging, OpenPull, Person, PickKind, Place, PullAction, PullDetails, Reviewer, ReviewerState, Side, Thread};
use crate::forge::{run_cli_input, Forge};
use crate::http::encode;
use crate::pulls::{cli, cli_error, github_checks, parse_github, Checks, Remote};

/// At most this many pages of 100 threads.
const MAX_PAGES: usize = 10;

const PULL: &str = "id number title url state isDraft reviewDecision baseRefName headRefName baseRefOid headRefOid body isCrossRepository";

fn raw(remote: &Remote, method: &str, endpoint: &str, body: Option<&Value>) -> Result<String, String> {
    let cli = cli(Forge::GitHub)?;
    let mut args = vec!["api", "--hostname", &remote.host, "--method", method, endpoint];
    if body.is_some() {
        args.extend(["--input", "-"]);
    }
    let (ok, out, err) = run_cli_input(&cli, &args, None, body.map(|b| b.to_string().into_bytes()));
    if ok {
        Ok(out)
    } else {
        Err(cli_error(Forge::GitHub, &out, &err))
    }
}

fn call(remote: &Remote, method: &str, endpoint: &str, body: Option<&Value>) -> Result<Value, String> {
    let out = raw(remote, method, endpoint, body)?;
    if out.trim().is_empty() {
        return Ok(Value::Null); // 204
    }
    serde_json::from_str(&out).map_err(|e| format!("Unexpected answer from gh: {e}"))
}

fn graphql(remote: &Remote, query: &str, variables: Value) -> Result<Value, String> {
    let answer = call(remote, "POST", "graphql", Some(&json!({ "query": query, "variables": variables })))?;
    Ok(answer.get("data").cloned().unwrap_or_default())
}

fn owner_and_name(remote: &Remote) -> (&str, &str) {
    remote.path.split_once('/').unwrap_or((&remote.path, ""))
}

// ----- reading -------------------------------------------------------------------------------------

pub(super) fn details(remote: &Remote, number: u64) -> Result<PullDetails, String> {
    let query = format!(
        "query($owner: String!, $name: String!, $number: Int!, $after: String) {{
          viewer {{ login }}
          repository(owner: $owner, name: $name) {{
            mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed viewerDefaultMergeMethod deleteBranchOnMerge viewerPermission
            pullRequest(number: $number) {{
              {PULL} mergeable mergeStateStatus viewerCanEnableAutoMerge
              author {{ login }}
              autoMergeRequest {{ enabledAt }}
              assignees(first: 50) {{ nodes {{ login }} }}
              labels(first: 50) {{ nodes {{ name }} }}
              reviewRequests(first: 50) {{ nodes {{ requestedReviewer {{ __typename ... on User {{ login }} ... on Team {{ name }} ... on Bot {{ login }} ... on Mannequin {{ login }} }} }} }}
              latestReviews(first: 50) {{ nodes {{ state author {{ login }} }} }}
              reviews(last: 100) {{ nodes {{ id body state submittedAt author {{ login }} }} }}
              comments(last: 100) {{ nodes {{ id body createdAt author {{ login }} }} }}
              commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ contexts(first: 100) {{ nodes {{ __typename
                ... on CheckRun {{ name status conclusion detailsUrl databaseId checkSuite {{ app {{ slug }} workflowRun {{ workflow {{ name }} }} }} }}
                ... on StatusContext {{ context state targetUrl }} }} }} }} }} }} }}
              reviewThreads(first: 100, after: $after) {{ pageInfo {{ hasNextPage endCursor }} nodes {{
                id isResolved isOutdated line path diffSide subjectType viewerCanReply viewerCanResolve viewerCanUnresolve
                comments(first: 100) {{ nodes {{ id databaseId body createdAt author {{ login }} }} }} }} }}
            }}
          }}
        }}"
    );
    let (owner, name) = owner_and_name(remote);
    let page = |after: Option<&str>| graphql(remote, &query, json!({ "owner": owner, "name": name, "number": number, "after": after }));
    let data = page(None)?;
    let mut details = parse(remote, &data).ok_or_else(|| format!("There is no pull request #{number} in {}.", remote.path))?;
    let mut info = data;
    for _ in 1..MAX_PAGES {
        let threads = "/repository/pullRequest/reviewThreads";
        if !bool_at(&info, &format!("{threads}/pageInfo/hasNextPage")) {
            break;
        }
        let after = str_at(&info, &format!("{threads}/pageInfo/endCursor")).to_string();
        info = page(Some(&after))?;
        details.threads.extend(list_at(&info, &format!("{threads}/nodes")).iter().map(parse_thread));
    }
    Ok(details)
}

fn parse(remote: &Remote, data: &Value) -> Option<PullDetails> {
    let repo = data.get("repository")?;
    let pr = repo.get("pullRequest").filter(|pr| !pr.is_null())?;
    let me = str_at(data, "/viewer/login");
    let contexts = list_at(pr, "/commits/nodes/0/commit/statusCheckRollup/contexts/nodes");
    // as `gh pr list` gives it, so both are read by the same code
    let mut flat = pr.clone();
    flat["statusCheckRollup"] = Value::Array(contexts.to_vec());
    let mut pull = parse_github(&flat);
    let checks: Vec<Check> = contexts.iter().map(parse_check).collect();
    pull.checks = together(&checks);

    let login = |v: &Value| str_at(v, "/author/login").to_string();
    let mut reviewers: Vec<Reviewer> = list_at(pr, "/reviewRequests/nodes")
        .iter()
        .filter_map(|r| {
            let who = r.get("requestedReviewer")?;
            let name = [str_at(who, "/login"), str_at(who, "/name")].into_iter().find(|n| !n.is_empty())?.to_string();
            // a team is asked under another name and can not be picked here: its id says so
            let id = if str_at(who, "/__typename") == "Team" { format!("team:{name}") } else { name.clone() };
            Some(Reviewer { person: Person { id, name }, state: ReviewerState::Waiting })
        })
        .collect();
    let author = login(pr);
    for review in list_at(pr, "/latestReviews/nodes") {
        let name = login(review);
        let state = match str_at(review, "/state") {
            "APPROVED" => ReviewerState::Approved,
            "CHANGES_REQUESTED" => ReviewerState::ChangesRequested,
            "COMMENTED" => ReviewerState::Commented,
            _ => continue,
        };
        // asked again: that is what counts now
        if name != author && !name.is_empty() && !reviewers.iter().any(|r| r.person.id == name) {
            reviewers.push(Reviewer { person: Person { id: name.clone(), name }, state });
        }
    }

    let mut threads: Vec<Thread> = list_at(pr, "/comments/nodes").iter().map(|c| general(c, "/createdAt", None)).collect();
    // a review's own text ("Looks good, but ...")
    threads.extend(list_at(pr, "/reviews/nodes").iter().filter(|r| !str_at(r, "/body").trim().is_empty() && str_at(r, "/state") != "PENDING").map(|r| {
        let said = match str_at(r, "/state") {
            "APPROVED" => Some("Approved"),
            "CHANGES_REQUESTED" => Some("Requested changes"),
            _ => None,
        };
        general(r, "/submittedAt", said)
    }));
    threads.sort_by_key(|t| t.comments[0].time);
    threads.extend(list_at(pr, "/reviewThreads/nodes").iter().map(parse_thread));

    Some(PullDetails {
        mine: author == me && !me.is_empty(),
        approved_by_me: reviewers.iter().any(|r| r.person.id == me && r.state == ReviewerState::Approved),
        merging: merging(repo, pr, &pull.checks),
        remote: remote.clone(),
        author,
        body: str_at(pr, "/body").to_string(),
        source_branch: str_at(pr, "/headRefName").to_string(),
        fork: bool_at(pr, "/isCrossRepository"),
        reviewers,
        assignees: list_at(pr, "/assignees/nodes").iter().map(|a| person(str_at(a, "/login"))).collect(),
        labels: list_at(pr, "/labels/nodes").iter().map(|l| str_at(l, "/name").to_string()).collect(),
        checks,
        threads,
        head_sha: str_at(pr, "/headRefOid").to_string(),
        base_sha: str_at(pr, "/baseRefOid").to_string(),
        start_sha: String::new(),
        node_id: str_at(pr, "/id").to_string(),
        pull,
    })
}

fn person(login: &str) -> Person {
    Person { id: login.to_string(), name: login.to_string() }
}

fn comment(item: &Value, time: &str) -> Comment {
    // a deleted account has no author
    let author = Some(str_at(item, "/author/login")).filter(|a| !a.is_empty()).unwrap_or("ghost").to_string();
    Comment { id: str_at(item, "/id").to_string(), author, body: str_at(item, "/body").to_string(), time: parse_time(str_at(item, time)) }
}

fn general(item: &Value, time: &str, said: Option<&str>) -> Thread {
    let mut comment = comment(item, time);
    if let Some(said) = said {
        comment.body = format!("**{said}**\n\n{}", comment.body);
    }
    Thread { id: comment.id.clone(), reply_to: None, place: None, resolvable: false, resolved: false, comments: vec![comment] }
}

fn parse_thread(item: &Value) -> Thread {
    let resolved = bool_at(item, "/isResolved");
    let comments = list_at(item, "/comments/nodes");
    let first = comments.first().and_then(|c| c.get("databaseId")).and_then(Value::as_u64);
    Thread {
        id: str_at(item, "/id").to_string(),
        reply_to: first.filter(|_| bool_at(item, "/viewerCanReply")).map(|id| id.to_string()),
        place: Some(Place {
            path: str_at(item, "/path").to_string(),
            side: if str_at(item, "/diffSide") == "LEFT" { Side::Old } else { Side::New },
            line: item.get("line").and_then(Value::as_u64).map(|l| l as usize).filter(|_| str_at(item, "/subjectType") != "FILE"),
            outdated: bool_at(item, "/isOutdated"),
        }),
        resolvable: bool_at(item, if resolved { "/viewerCanUnresolve" } else { "/viewerCanResolve" }),
        resolved,
        comments: comments.iter().map(|c| comment(c, "/createdAt")).collect(),
    }
}

fn parse_check(item: &Value) -> Check {
    if str_at(item, "/__typename") == "StatusContext" {
        let state = github_checks(Some(&json!([item])));
        return Check { name: str_at(item, "/context").into(), state, url: str_at(item, "/targetUrl").into(), job: None };
    }
    let name = str_at(item, "/name");
    let workflow = str_at(item, "/checkSuite/workflowRun/workflow/name");
    let state = match str_at(item, "/conclusion") {
        "SKIPPED" | "NEUTRAL" | "STALE" => Checks::None,
        _ => github_checks(Some(&json!([item]))),
    };
    // of GitHub Actions a check run is a job
    let actions = str_at(item, "/checkSuite/app/slug") == "github-actions";
    let job = item.get("databaseId").and_then(Value::as_u64).filter(|_| actions && matches!(state, Checks::Passing | Checks::Failing));
    Check {
        name: if workflow.is_empty() { name.to_string() } else { format!("{workflow} / {name}") },
        state,
        url: str_at(item, "/detailsUrl").into(),
        job: job.map(|id| JobRef { project: String::new(), id: id.to_string() }),
    }
}

fn merging(repo: &Value, pr: &Value, checks: &Checks) -> Merging {
    let allowed = [("mergeCommitAllowed", MergeMethod::Merge), ("squashMergeAllowed", MergeMethod::Squash), ("rebaseMergeAllowed", MergeMethod::Rebase)];
    let mut methods: Vec<MergeMethod> = allowed.iter().filter(|(key, _)| bool_at(repo, &format!("/{key}"))).map(|(_, m)| *m).collect();
    let default = match str_at(repo, "/viewerDefaultMergeMethod") {
        "SQUASH" => MergeMethod::Squash,
        "REBASE" => MergeMethod::Rebase,
        _ => MergeMethod::Merge,
    };
    methods.sort_by_key(|m| *m != default);
    let base = str_at(pr, "/baseRefName");
    let blocked = if !matches!(str_at(repo, "/viewerPermission"), "WRITE" | "MAINTAIN" | "ADMIN") {
        Some("You may not merge in this repo.".to_string())
    } else if bool_at(pr, "/isDraft") {
        Some("It is a draft.".into())
    } else {
        match (str_at(pr, "/mergeStateStatus"), str_at(pr, "/mergeable")) {
            ("DIRTY", _) | (_, "CONFLICTING") => Some(format!("It has conflicts with {base}.")),
            ("BEHIND", _) => Some(format!("It is behind {base}: update the branch first.")),
            ("BLOCKED", _) => Some(match (str_at(pr, "/reviewDecision"), checks) {
                ("CHANGES_REQUESTED", _) => "Changes were requested.".into(),
                ("REVIEW_REQUIRED", _) => "It needs an approval.".into(),
                (_, Checks::Failing) => "A required check fails.".into(),
                (_, Checks::Pending) => "Its checks are still running.".into(),
                _ => format!("The rules of {base} are not met yet (an open thread, or a check that did not run)."),
            }),
            _ => None,
        }
    };
    Merging {
        methods,
        blocked,
        can_auto: bool_at(pr, "/viewerCanEnableAutoMerge"),
        auto_on: pr.get("autoMergeRequest").is_some_and(|a| !a.is_null()),
        deletes_branch: bool_at(repo, "/deleteBranchOnMerge"),
    }
}

pub(super) fn list_open(remote: &Remote) -> Result<Vec<OpenPull>, String> {
    let query = format!(
        "query($owner: String!, $name: String!, $asked: String!) {{
          viewer {{ login }}
          repository(owner: $owner, name: $name) {{ pullRequests(states: OPEN, first: 100, orderBy: {{ field: UPDATED_AT, direction: DESC }}) {{ nodes {{
            {PULL} author {{ login }}
            commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ state }} }} }} }} }} }} }}
          asked: search(type: ISSUE, query: $asked, first: 100) {{ nodes {{ ... on PullRequest {{ number }} }} }}
        }}"
    );
    let (owner, name) = owner_and_name(remote);
    let asked = format!("repo:{} is:pr is:open review-requested:@me", remote.path);
    let data = graphql(remote, &query, json!({ "owner": owner, "name": name, "asked": asked }))?;
    Ok(parse_open(&data))
}

fn parse_open(data: &Value) -> Vec<OpenPull> {
    let me = str_at(data, "/viewer/login");
    let asked: Vec<u64> = list_at(data, "/asked/nodes").iter().filter_map(|n| n.get("number")?.as_u64()).collect();
    list_at(data, "/repository/pullRequests/nodes")
        .iter()
        .map(|pr| {
            let mut pull = parse_github(pr);
            pull.checks = match str_at(pr, "/commits/nodes/0/commit/statusCheckRollup/state") {
                "SUCCESS" => Checks::Passing,
                "FAILURE" | "ERROR" => Checks::Failing,
                "PENDING" | "EXPECTED" => Checks::Pending,
                _ => Checks::None,
            };
            let author = str_at(pr, "/author/login").to_string();
            OpenPull {
                waits_for_me: asked.contains(&pull.number),
                mine: author == me && !me.is_empty(),
                author,
                source_branch: str_at(pr, "/headRefName").to_string(),
                fork: bool_at(pr, "/isCrossRepository"),
                pull,
            }
        })
        .collect()
}

pub(super) fn candidates(remote: &Remote, kind: PickKind) -> Result<Vec<Person>, String> {
    let endpoint = match kind {
        PickKind::Labels => "labels",
        PickKind::Reviewers | PickKind::Assignees => "assignees",
    };
    let found = call(remote, "GET", &format!("repos/{}/{endpoint}?per_page=100", remote.path), None)?;
    let key = if kind == PickKind::Labels { "/name" } else { "/login" };
    Ok(list_at(&found, "").iter().map(|v| person(str_at(v, key))).collect())
}

pub(super) fn job_log(remote: &Remote, job: &JobRef) -> Result<String, String> {
    let endpoint = format!("repos/{}/actions/jobs/{}/logs", remote.path, job.id);
    match raw(remote, "GET", &endpoint, None) {
        // a newer gh wants to be told that colours are fine (an older one does not know the flag)
        Err(e) if e.contains("escape sequences") => {
            let (ok, out, err) = run_cli_input(&cli(Forge::GitHub)?, &["api", "--hostname", &remote.host, "--allow-escape-sequences", &endpoint], None, None);
            if ok { Ok(out) } else { Err(cli_error(Forge::GitHub, &out, &err)) }
        }
        answer => answer,
    }
}

// ----- doing ---------------------------------------------------------------------------------------

fn method_name(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
        MergeMethod::Merge | MergeMethod::FastForward => "merge",
    }
}

/// The one REST request of `action`: method, path below the repo and body. `None` for what needs
/// GraphQL or more than one.
fn rest(of: &PullDetails, action: &PullAction) -> Option<(&'static str, String, Value)> {
    let n = of.pull.number;
    Some(match action {
        PullAction::Comment(text) => ("POST", format!("issues/{n}/comments"), json!({ "body": text })),
        PullAction::Reply { to, text } => ("POST", format!("pulls/{n}/comments/{to}/replies"), json!({ "body": text })),
        PullAction::CommentOnLine(c) => {
            let side = if c.side == Side::Old { "LEFT" } else { "RIGHT" };
            let mut body = json!({ "body": c.text, "commit_id": of.head_sha, "path": c.path, "side": side, "line": c.line });
            if let Some(start) = c.start_line.filter(|start| *start < c.line) {
                body["start_line"] = json!(start);
                body["start_side"] = json!(side);
            }
            ("POST", format!("pulls/{n}/comments"), body)
        }
        PullAction::Approve => ("POST", format!("pulls/{n}/reviews"), json!({ "event": "APPROVE", "commit_id": of.head_sha })),
        PullAction::RequestChanges(text) => ("POST", format!("pulls/{n}/reviews"), json!({ "event": "REQUEST_CHANGES", "body": text, "commit_id": of.head_sha })),
        PullAction::Edit { title, body } => ("PATCH", format!("pulls/{n}"), json!({ "title": title.trim(), "body": body })),
        PullAction::Close => ("PATCH", format!("pulls/{n}"), json!({ "state": "closed" })),
        PullAction::Reopen => ("PATCH", format!("pulls/{n}"), json!({ "state": "open" })),
        PullAction::Merge { method, auto: false, .. } => ("PUT", format!("pulls/{n}/merge"), json!({ "merge_method": method_name(*method), "sha": of.head_sha })),
        _ => return None,
    })
}

pub(super) fn act(of: &PullDetails, action: &PullAction) -> Result<String, String> {
    let remote = &of.remote;
    let repo = |path: &str| format!("repos/{}/{path}", remote.path);
    if let Some((method, path, body)) = rest(of, action) {
        call(remote, method, &repo(&path), Some(&body))?;
    }
    let mutate = |name: &str, extra: &str| graphql(remote, &format!("mutation($id: ID!) {{ {name}(input: {{ pullRequestId: $id{extra} }}) {{ clientMutationId }} }}"), json!({ "id": of.node_id }));
    Ok(match action {
        PullAction::Resolve { thread, resolved } => {
            let name = if *resolved { "resolveReviewThread" } else { "unresolveReviewThread" };
            graphql(remote, &format!("mutation($id: ID!) {{ {name}(input: {{ threadId: $id }}) {{ clientMutationId }} }}"), json!({ "id": thread }))?;
            if *resolved { "Resolved." } else { "Open again." }.into()
        }
        PullAction::SetDraft(draft) => {
            mutate(if *draft { "convertPullRequestToDraft" } else { "markPullRequestReadyForReview" }, "")?;
            if *draft { "It is a draft now." } else { "Ready for review." }.into()
        }
        PullAction::Merge { method, auto: true, .. } => {
            mutate("enablePullRequestAutoMerge", &format!(", mergeMethod: {}", method_name(*method).to_uppercase()))?;
            "GitHub merges it once its requirements are met.".into()
        }
        PullAction::CancelAutoMerge => {
            mutate("disablePullRequestAutoMerge", "")?;
            "It is not merged by itself any more.".into()
        }
        PullAction::Merge { delete_branch, .. } => {
            if *delete_branch && !of.merging.deletes_branch && !of.fork {
                let branch = of.source_branch.split('/').map(encode).collect::<Vec<_>>().join("/");
                if let Err(e) = call(remote, "DELETE", &repo(&format!("git/refs/heads/{branch}")), None) {
                    return Ok(format!("Merged, but its branch was not deleted: {e}"));
                }
            }
            "Merged.".into()
        }
        PullAction::Pick { kind, chosen } => {
            let n = of.pull.number;
            let (now, path, key): (Vec<String>, _, _) = match kind {
                PickKind::Reviewers => (asked(of), format!("pulls/{n}/requested_reviewers"), "reviewers"),
                PickKind::Assignees => (of.assignees.iter().map(|p| p.id.clone()).collect(), format!("issues/{n}/assignees"), "assignees"),
                PickKind::Labels => (of.labels.clone(), format!("issues/{n}/labels"), "labels"),
            };
            let (add, remove) = difference(&now, chosen);
            if !add.is_empty() {
                call(remote, "POST", &repo(&path), Some(&json!({ key: add })))?;
            }
            if *kind == PickKind::Labels {
                for label in remove {
                    call(remote, "DELETE", &repo(&format!("{path}/{}", encode(&label))), None)?;
                }
            } else if !remove.is_empty() {
                call(remote, "DELETE", &repo(&path), Some(&json!({ key: remove })))?;
            }
            "Saved.".into()
        }
        PullAction::Unapprove => return Err("GitHub does not let you take an approval back; request changes instead.".into()),
        PullAction::Approve => "Approved.".into(),
        PullAction::RequestChanges(_) => "Changes requested.".into(),
        PullAction::Close => "Closed.".into(),
        PullAction::Reopen => "Open again.".into(),
        PullAction::Edit { .. } => "Saved.".into(),
        PullAction::Comment(_) | PullAction::Reply { .. } | PullAction::CommentOnLine(_) => "Sent.".into(),
    })
}

/// Who is asked and has not answered: only those can be taken off the list. A team stays.
fn asked(of: &PullDetails) -> Vec<String> {
    of.reviewers.iter().filter(|r| r.state == ReviewerState::Waiting && !r.person.id.starts_with("team:")).map(|r| r.person.id.clone()).collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::review::NewLineComment;

    const DATA: &str = r#"{"viewer":{"login":"me"},"repository":{"mergeCommitAllowed":true,"squashMergeAllowed":true,"rebaseMergeAllowed":false,"viewerDefaultMergeMethod":"SQUASH","deleteBranchOnMerge":false,"viewerPermission":"WRITE",
      "pullRequest":{"id":"PR_1","number":12,"title":"Login","url":"https://github.com/acme/shop/pull/12","state":"OPEN","isDraft":false,"reviewDecision":"CHANGES_REQUESTED","baseRefName":"main","headRefName":"feature/login","baseRefOid":"b","headRefOid":"h","body":"Text","isCrossRepository":false,"mergeable":"MERGEABLE","mergeStateStatus":"BLOCKED","viewerCanEnableAutoMerge":true,
        "author":{"login":"me"},"autoMergeRequest":null,"assignees":{"nodes":[{"login":"me"}]},"labels":{"nodes":[{"name":"bug"}]},
        "reviewRequests":{"nodes":[{"requestedReviewer":{"__typename":"User","login":"ann"}},{"requestedReviewer":{"__typename":"Team","name":"core"}}]},
        "latestReviews":{"nodes":[{"state":"CHANGES_REQUESTED","author":{"login":"bob"}},{"state":"COMMENTED","author":{"login":"ann"}}]},
        "reviews":{"nodes":[{"id":"R1","body":"Nearly","state":"CHANGES_REQUESTED","submittedAt":"2026-12-22T10:00:00Z","author":{"login":"bob"}},{"id":"R2","body":"","state":"COMMENTED","submittedAt":"2026-12-22T10:00:00Z","author":{"login":"ann"}}]},
        "comments":{"nodes":[{"id":"C1","body":"Hi","createdAt":"2026-12-22T09:00:00Z","author":null}]},
        "commits":{"nodes":[{"commit":{"statusCheckRollup":{"contexts":{"nodes":[
          {"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://x","databaseId":99,"checkSuite":{"app":{"slug":"github-actions"},"workflowRun":{"workflow":{"name":"CI"}}}},
          {"__typename":"CheckRun","name":"deploy","status":"COMPLETED","conclusion":"SKIPPED","detailsUrl":"https://x","databaseId":98,"checkSuite":{"app":{"slug":"github-actions"},"workflowRun":null}},
          {"__typename":"StatusContext","context":"sonar","state":"PENDING","targetUrl":"https://s"}]}}}}]},
        "reviewThreads":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
          {"id":"T1","isResolved":false,"isOutdated":false,"line":7,"path":"a.php","diffSide":"RIGHT","subjectType":"LINE","viewerCanReply":true,"viewerCanResolve":true,"viewerCanUnresolve":false,"comments":{"nodes":[{"id":"c","databaseId":5,"body":"Why?","createdAt":"2026-12-22T10:00:00Z","author":{"login":"bob"}}]}},
          {"id":"T2","isResolved":true,"isOutdated":true,"line":null,"path":"b.php","diffSide":"LEFT","subjectType":"LINE","viewerCanReply":true,"viewerCanResolve":false,"viewerCanUnresolve":true,"comments":{"nodes":[]}}]}}}}"#;

    pub(in crate::review) fn sample() -> PullDetails {
        let remote = Remote { forge: Forge::GitHub, host: "github.com".into(), path: "acme/shop".into() };
        parse(&remote, &serde_json::from_str(DATA).unwrap()).unwrap()
    }

    #[test]
    fn a_request_is_read() {
        let pr = sample();
        assert!(pr.mine && !pr.approved_by_me);
        assert_eq!(pr.pull.checks, Checks::Failing);
        let people: Vec<_> = pr.reviewers.iter().map(|r| (r.person.name.as_str(), r.state)).collect();
        assert_eq!(people, [("ann", ReviewerState::Waiting), ("core", ReviewerState::Waiting), ("bob", ReviewerState::ChangesRequested)]);
        assert_eq!(asked(&pr), ["ann"]);
        assert_eq!(pr.checks[0].name, "CI / test");
        assert!(pr.checks[0].job.is_some() && pr.checks[1].job.is_none());
        assert_eq!((pr.checks[1].state, pr.checks[2].state), (Checks::None, Checks::Pending));
        assert_eq!(pr.threads.len(), 4);
        assert_eq!(pr.threads[0].comments[0].author, "ghost");
        assert!(pr.threads[1].comments[0].body.starts_with("**Requested changes**"));
        assert_eq!((pr.threads[2].reply_to.as_deref(), pr.unresolved()), (Some("5"), 1));
        let old = pr.threads[3].place.as_ref().unwrap();
        assert!(old.outdated && old.line.is_none() && old.side == Side::Old);
        assert_eq!(pr.merging.methods, [MergeMethod::Squash, MergeMethod::Merge]);
        assert_eq!(pr.merging.blocked.as_deref(), Some("Changes were requested."));
    }

    #[test]
    fn a_missing_request_is_none() {
        let remote = sample().remote;
        assert!(parse(&remote, &json!({ "viewer": { "login": "me" }, "repository": { "pullRequest": null } })).is_none());
    }

    #[test]
    fn requests_name_the_commit_that_was_looked_at() {
        let pr = sample();
        let (method, path, body) = rest(&pr, &PullAction::Merge { method: MergeMethod::Squash, delete_branch: true, auto: false }).unwrap();
        assert_eq!((method, path.as_str()), ("PUT", "pulls/12/merge"));
        assert_eq!(body, json!({ "merge_method": "squash", "sha": "h" }));
        let on_line = NewLineComment { path: "a.php".into(), old_path: None, side: Side::Old, line: 9, start_line: Some(7), text: "x".into() };
        let (_, path, body) = rest(&pr, &PullAction::CommentOnLine(on_line)).unwrap();
        assert_eq!(path, "pulls/12/comments");
        assert_eq!(body, json!({ "body": "x", "commit_id": "h", "path": "a.php", "side": "LEFT", "line": 9, "start_line": 7, "start_side": "LEFT" }));
    }

    #[test]
    fn open_requests_say_who_they_wait_for() {
        let data = json!({ "viewer": { "login": "me" }, "asked": { "nodes": [{ "number": 2 }] }, "repository": { "pullRequests": { "nodes": [
            { "number": 1, "state": "OPEN", "author": { "login": "me" }, "headRefName": "a" },
            { "number": 2, "state": "OPEN", "author": { "login": "ann" }, "headRefName": "b", "isCrossRepository": true, "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "FAILURE" } } }] } }
        ] } } });
        let open = parse_open(&data);
        assert!(open[0].mine && !open[0].waits_for_me);
        assert!(open[1].waits_for_me && open[1].fork && open[1].pull.checks == Checks::Failing);
    }
}

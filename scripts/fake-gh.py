#!/usr/bin/env python3
"""A stand-in for GitHub's `gh`, for driving the pull request screens by script. It keeps the pull
requests of repos acme/backend and acme/frontend in $FAKE_GH_STATE (JSON) and changes them as
GitHub would; every call is logged in $FAKE_GH_STATE.log. Nothing goes over the network.

Set up by scripts/pulls-demo.sh, which puts it on the PATH as `gh`.
"""
import fcntl, json, os, re, subprocess, sys

STATE = os.environ["FAKE_GH_STATE"]
lock = open(STATE + ".lock", "w")  # until this exits: the app asks several things at once
fcntl.flock(lock, fcntl.LOCK_EX)
state = json.load(open(STATE))
args = sys.argv[1:]
body = json.loads(sys.stdin.read() or "{}") if "--input" in args else {}
with open(STATE + ".log", "a") as log:
    log.write(json.dumps({"args": args, "body": body if "query" not in body else {"query": body["query"][:60], "variables": body["variables"]}}) + "\n")


def done(value=None, raw=None):
    json.dump(state, open(STATE, "w"), indent=1)
    print(raw if raw is not None else "" if value is None else json.dumps(value))
    sys.exit(0)


def fail(message):
    print(json.dumps({"message": message}))
    print(f"gh: {message} (HTTP 422)", file=sys.stderr)
    sys.exit(1)


def refresh(pr):
    """What GitHub works out itself."""
    states = [r["state"] for r in pr["latestReviews"]["nodes"]]
    pr["reviewDecision"] = "CHANGES_REQUESTED" if "CHANGES_REQUESTED" in states else "APPROVED" if "APPROVED" in states else "REVIEW_REQUIRED"
    pr["mergeStateStatus"] = "BLOCKED" if pr["reviewDecision"] == "CHANGES_REQUESTED" else "CLEAN"
    pr["viewerCanEnableAutoMerge"] = pr["mergeStateStatus"] == "BLOCKED"


def by_id(pid):
    return next(pr for prs in state["repos"].values() for pr in prs if pr["id"] == pid)


def comment(text):
    state["next"] += 1
    return {"id": f"c{state['next']}", "databaseId": state["next"], "body": text, "createdAt": "2026-12-22T09:00:00Z", "submittedAt": "2026-12-22T09:00:00Z", "author": {"login": state["me"]}}


def git(repo, *args):
    """git in the bare repo that stands in for github.com/acme/<repo> (see pulls-demo.sh)."""
    remote = os.path.join(os.path.dirname(os.path.abspath(STATE)), "projects", ".remotes", repo.split("/")[1] + ".git")
    out = subprocess.run(["git", "-C", remote, *args], capture_output=True, text=True)
    return out.stdout.strip() if out.returncode == 0 else ""


def follow_pushes(repo):
    """An open pull request has what was pushed to its branch since."""
    for pr in state["repos"].get(repo, []):
        head = git(repo, "rev-parse", "--verify", "-q", "refs/heads/" + pr["headRefName"]) if pr["state"] == "OPEN" else ""
        if head and head != pr["headRefOid"]:
            pr["headRefOid"] = head
            git(repo, "update-ref", f"refs/pull/{pr['number']}/head", head)


def open_pull(repo, new):
    prs, head, base = state["repos"][repo], new["head"], new["base"]
    oid, base_oid = (git(repo, "rev-parse", "--verify", "-q", "refs/heads/" + b) for b in (head, base))
    if not oid or not base_oid:
        fail(f"Validation Failed: {'base' if oid else 'head'} invalid")
    if any(p["state"] == "OPEN" and p["headRefName"] == head for p in prs):
        fail(f"Validation Failed: A pull request already exists for {repo.split('/')[0]}:{head}.")
    if git(repo, "rev-list", "--count", f"{base_oid}..{oid}") == "0":
        fail(f"Validation Failed: No commits between {base} and {head}")
    number = max([p["number"] for p in prs], default=0) + 1
    name = repo.split("/")[1]
    check = {"__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": f"https://github.com/{repo}/actions/job/{number + 800}", "databaseId": number + 800, "checkSuite": {"app": {"slug": "github-actions"}, "workflowRun": {"workflow": {"name": "CI"}}}}
    pr = {"id": f"PR_{name}_{number}", "number": number, "title": new["title"], "url": f"https://github.com/{repo}/pull/{number}", "state": "OPEN", "isDraft": new.get("draft") == "true",
        "baseRefName": base, "headRefName": head, "baseRefOid": base_oid, "headRefOid": oid, "body": new.get("body", ""), "isCrossRepository": False, "mergeable": "MERGEABLE",
        "author": {"login": state["me"]}, "autoMergeRequest": None, **{k: {"nodes": []} for k in ("assignees", "labels", "reviewRequests", "latestReviews", "reviews", "comments")},
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS", "contexts": {"nodes": [check]}}}}]},
        "reviewThreads": {"pageInfo": {"hasNextPage": False, "endCursor": None}, "nodes": []}}
    refresh(pr)
    git(repo, "update-ref", f"refs/pull/{number}/head", oid)
    prs.append(pr)
    done({"number": number, "title": pr["title"], "html_url": pr["url"], "base": {"ref": base}, "draft": pr["isDraft"]})


if args[:2] == ["auth", "status"]:
    print(f"github.com\n  ✓ Logged in to github.com account {state['me']} (keyring)\n  - Active account: true")
    sys.exit(0)

if args[:2] == ["pr", "list"]:
    repo, branch = args[args.index("-R") + 1].split("/", 1)[1], args[args.index("--head") + 1]
    done([{**pr, "statusCheckRollup": pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"]} for pr in state["repos"].get(repo, []) if pr["headRefName"] == branch])

if args[:1] != ["api"]:
    fail(f"fake gh does not know {args}")

if "graphql" in args:
    query, var = body["query"], body["variables"]
    if query.startswith("mutation"):
        name = re.search(r"\{ (\w+)\(", query).group(1)
        if name in ("resolveReviewThread", "unresolveReviewThread"):
            for prs in state["repos"].values():
                for pr in prs:
                    for thread in pr["reviewThreads"]["nodes"]:
                        if thread["id"] == var["id"]:
                            on = name == "resolveReviewThread"
                            thread.update(isResolved=on, viewerCanResolve=not on, viewerCanUnresolve=on)
        elif name in ("markPullRequestReadyForReview", "convertPullRequestToDraft"):
            by_id(var["id"])["isDraft"] = name.startswith("convert")
        elif name == "enablePullRequestAutoMerge":
            by_id(var["id"])["autoMergeRequest"] = {"enabledAt": "now"}
        elif name == "disablePullRequestAutoMerge":
            by_id(var["id"])["autoMergeRequest"] = None
        done({"data": {name: {"clientMutationId": None}}})
    follow_pushes(f"{var['owner']}/{var['name']}")
    prs = state["repos"][f"{var['owner']}/{var['name']}"]
    data = {"viewer": {"login": state["me"]}}
    if "asked" in var:
        asked = [{"number": p["number"]} for p in prs if any(r["requestedReviewer"]["login"] == state["me"] for r in p["reviewRequests"]["nodes"])]
        data.update(asked={"nodes": asked}, repository={"pullRequests": {"nodes": [p for p in prs if p["state"] == "OPEN"]}})
    else:
        pr = next((p for p in prs if p["number"] == var["number"]), None)
        data["repository"] = {**state["settings"], "pullRequest": pr}
    done({"data": data})

method = args[args.index("--method") + 1] if "--method" in args else "GET"
endpoint = next(a for a in args if a.startswith("repos/"))
repo, path = re.match(r"repos/([^/]+/[^/]+)/(.*)", endpoint).groups()
if path.startswith("assignees"):
    done([{"login": login} for login in state["people"]])
if path.startswith("labels"):
    done([{"name": name} for name in ("backend", "bug", "needs docs", "ready")])
if re.match(r"actions/jobs/\d+/logs", path):
    if "--allow-escape-sequences" not in args:
        print("the response contains terminal escape sequences; pass --allow-escape-sequences to output it anyway", file=sys.stderr)
        sys.exit(1)
    lines = [f"2026-12-22T09:00:{n % 60:02}.0000000Z \x1b[32mPASS\x1b[0m  Tests\\Feature\\Case{n}Test" for n in range(300)]
    lines += ["2026-12-22T09:05:00.0000000Z \x1b[31mFAIL\x1b[0m  Tests\\Feature\\LoginTest", "2026-12-22T09:05:00.0000000Z   Expected status 422, got 500.", "2026-12-22T09:05:00.0000000Z ##[error]Process completed with exit code 1."]
    done(raw="\n".join(lines))
if path.startswith("git/refs/heads/"):
    done()
if path == "pulls" and method == "POST":
    open_pull(repo, dict(args[i + 1].split("=", 1) for i, a in enumerate(args) if a in ("-f", "-F")))
follow_pushes(repo)
kind, number, rest = re.match(r"(pulls|issues)/(\d+)/?(.*)", path).groups()
pr = next(p for p in state["repos"][repo] if p["number"] == int(number))
if rest == "":
    pr.update({k: v for k, v in body.items() if k in ("title", "body")})
    if "state" in body:
        pr["state"] = {"closed": "CLOSED", "open": "OPEN"}[body["state"]]
elif rest == "merge":
    if body["sha"] != pr["headRefOid"]:
        fail("Head branch was modified. Review and try the merge again.")
    if pr["mergeStateStatus"] == "BLOCKED":
        fail("At least 1 approving review is required.")
    pr["state"] = "MERGED"
elif rest == "comments" and kind == "issues":
    pr["comments"]["nodes"].append(comment(body["body"]))
elif rest == "comments":
    if "off the diff" in body["body"]:
        fail("pull_request_review_thread.line must be part of the diff")
    first = comment(body["body"])
    pr["reviewThreads"]["nodes"].append({"id": "T" + first["id"], "isResolved": False, "isOutdated": False, "line": body["line"], "path": body["path"], "diffSide": body["side"], "subjectType": "LINE", "viewerCanReply": True, "viewerCanResolve": True, "viewerCanUnresolve": False, "comments": {"nodes": [first]}})
elif reply := re.match(r"comments/(\d+)/replies", rest):
    thread = next(t for t in pr["reviewThreads"]["nodes"] if t["comments"]["nodes"][0]["databaseId"] == int(reply.group(1)))
    thread["comments"]["nodes"].append(comment(body["body"]))
elif rest == "reviews":
    said = {"APPROVE": "APPROVED", "REQUEST_CHANGES": "CHANGES_REQUESTED"}[body["event"]]
    review = {**comment(body.get("body", "")), "state": said}
    pr["reviews"]["nodes"].append(review)
    pr["latestReviews"]["nodes"] = [r for r in pr["latestReviews"]["nodes"] if r["author"]["login"] != state["me"]] + [review]
    pr["reviewRequests"]["nodes"] = [r for r in pr["reviewRequests"]["nodes"] if r["requestedReviewer"]["login"] != state["me"]]
elif rest == "requested_reviewers":
    now = [r["requestedReviewer"]["login"] for r in pr["reviewRequests"]["nodes"]]
    now = [n for n in now if n not in body["reviewers"]] + (body["reviewers"] if method == "POST" else [])
    pr["reviewRequests"]["nodes"] = [{"requestedReviewer": {"__typename": "User", "login": n}} for n in now]
elif rest == "assignees":
    now = [a["login"] for a in pr["assignees"]["nodes"] if a["login"] not in body["assignees"]]
    pr["assignees"]["nodes"] = [{"login": n} for n in now + (body["assignees"] if method == "POST" else [])]
elif rest == "labels":
    pr["labels"]["nodes"] += [{"name": n} for n in body["labels"]]
elif rest.startswith("labels/"):
    gone = rest[7:].replace("%20", " ")
    pr["labels"]["nodes"] = [l for l in pr["labels"]["nodes"] if l["name"] != gone]
else:
    fail(f"fake gh does not know {method} {endpoint}")
refresh(pr)
done({"number": pr["number"]})

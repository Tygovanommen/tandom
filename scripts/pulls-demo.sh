#!/usr/bin/env bash
# The projects of make-fixture.sh with pull requests on a pretend GitHub (scripts/fake-gh.py), for
# trying the pull request screens or driving them by script. Nothing leaves this machine.
#
#   acme/LOGIN-42   one of yours in backend (#12: an open thread, a failing check) and one in
#                   frontend (#7: ready to merge)
#   acme/main       #15 of a colleague in backend, waiting for your review
#   acme/PROFILE-7  commits in both repos, not pushed and without a pull request: for
#                   Create pull request…
#
# Usage: scripts/pulls-demo.sh [dir]   (default /tmp/ws-pulls; it is replaced), then run what it prints.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
dir="${1:-/tmp/ws-pulls}"
rm -rf "$dir"
mkdir -p "$dir/home/.config" "$dir/bin"
"$here/scripts/make-fixture.sh" "$dir/projects" >/dev/null
projects="$dir/projects"
g() { git -c user.name=ann -c user.email=ann@example.com "$@"; }

# "ssh" that finds github.com:acme/backend.git in the fixture's bare repos
cat > "$dir/bin/fake-ssh" <<SH
#!/usr/bin/env bash
for last; do :; done
repo="\$(printf '%s' "\$last" | sed -E "s/.*acme\/(backend|frontend).*/\1/")"
exec "\${last%% *}" "$projects/.remotes/\$repo.git"
SH
chmod +x "$dir/bin/fake-ssh"
ls "$projects/.remotes" | grep -q '^backend.git$' || {
  for repo in backend frontend; do
    ln -s "$(git -C "$projects/acme/main/$repo" remote get-url origin)" "$projects/.remotes/$repo.git"
  done
}
for repo in backend frontend; do
  clone="$projects/acme/main/$repo"
  # a colleague's branch, only on the remote
  if [ "$repo" = backend ]; then
    g clone -q "$projects/.remotes/$repo.git" "$dir/ann"
    g -C "$dir/ann" checkout -q -b feature/RATE-9
    printf '<?php\n\nreturn [\n    "login" => 5,\n    "api" => 60,\n];\n' > "$dir/ann/config/rate.php"
    g -C "$dir/ann" add -A
    g -C "$dir/ann" commit -q -m "RATE-9 Rate limits"
    g -C "$dir/ann" push -q origin feature/RATE-9
  fi
  git -C "$projects/acme/LOGIN-42/$repo" push -q origin HEAD:refs/heads/feature/LOGIN-42
  git -C "$clone" config core.sshCommand "$dir/bin/fake-ssh"
  git -C "$clone" remote set-url origin "git@github.com:acme/$repo.git"
done

# a worktree that is ready for its pull requests
t="$projects/acme/PROFILE-7"
mkdir -p "$t"
for repo in backend frontend; do
  g -C "$projects/acme/main/$repo" worktree add -q -b feature/PROFILE-7 "$t/$repo" main
done
cp "$projects/acme/main/backend/.env" "$t/backend/.env"
printf "\nRoute::get('/profile', fn () => auth()->user())->middleware('auth:sanctum');\n" >> "$t/backend/routes/api.php"
g -C "$t/backend" commit -q -am "Add the profile endpoint"
printf '<script setup lang="ts">\nconst { user } = useAuth()\n</script>\n\n<template>\n  <h1>{{ user?.name }}</h1>\n</template>\n' > "$t/frontend/pages/profile.vue"
g -C "$t/frontend" add pages/profile.vue
g -C "$t/frontend" commit -q -m "Add the profile page"

ln -s "$here/scripts/fake-gh.py" "$dir/bin/gh"
# the app asks a login shell for its PATH; the pretend gh has to come before a real one there too
echo "export PATH=\"$dir/bin:\$PATH\"" > "$dir/home/.zshrc"
cp "$dir/home/.zshrc" "$dir/home/.bash_profile"
python3 -I - "$projects" "$dir/state.json" <<'PY'
import json, subprocess, sys
projects, target = sys.argv[1:]
def git(repo, *args):
    return subprocess.run(["git", "-C", f"{projects}/.remotes/{repo}.git", *args], capture_output=True, text=True, check=True).stdout.strip()
def person(name): return {"requestedReviewer": {"__typename": "User", "login": name}}
def check(name, conclusion, job): return {"__typename": "CheckRun", "name": name, "status": "COMPLETED", "conclusion": conclusion, "detailsUrl": f"https://github.com/acme/x/actions/job/{job}", "databaseId": job, "checkSuite": {"app": {"slug": "github-actions"}, "workflowRun": {"workflow": {"name": "CI"}}}}
def pull(repo, number, title, author, branch, body, checks, threads=(), asked=(), reviews=()):
    failing = any(c["conclusion"] == "FAILURE" for c in checks)
    return {"id": f"PR_{repo}_{number}", "number": number, "title": title, "url": f"https://github.com/acme/{repo}/pull/{number}", "state": "OPEN", "isDraft": False,
        "reviewDecision": "REVIEW_REQUIRED", "baseRefName": "main", "headRefName": branch, "baseRefOid": git(repo, "rev-parse", "main"), "headRefOid": git(repo, "rev-parse", branch),
        "body": body, "isCrossRepository": False, "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "viewerCanEnableAutoMerge": False, "author": {"login": author}, "autoMergeRequest": None,
        "assignees": {"nodes": []}, "labels": {"nodes": [{"name": "backend"}] if repo == "backend" else []}, "reviewRequests": {"nodes": [person(p) for p in asked]},
        "latestReviews": {"nodes": list(reviews)}, "reviews": {"nodes": list(reviews)}, "comments": {"nodes": []},
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "FAILURE" if failing else "SUCCESS", "contexts": {"nodes": checks}}}}]},
        "reviewThreads": {"pageInfo": {"hasNextPage": False, "endCursor": None}, "nodes": list(threads)}}
def thread(n, path, line, side, text, author, resolved=False):
    return {"id": f"T{n}", "isResolved": resolved, "isOutdated": False, "line": line, "path": path, "diffSide": side, "subjectType": "LINE", "viewerCanReply": True, "viewerCanResolve": not resolved, "viewerCanUnresolve": resolved,
        "comments": {"nodes": [{"id": f"m{n}", "databaseId": n, "body": text, "createdAt": "2026-12-21T15:00:00Z", "author": {"login": author}}]}}
changed = [f for f in git("backend", "diff", "--name-only", "--diff-filter=AM", "main...feature/LOGIN-42").splitlines()]
first = changed[0]
hunk = next(l for l in git("backend", "diff", "-U0", "main...feature/LOGIN-42", "--", first).splitlines() if l.startswith("@@"))
line = int(hunk.split("+")[1].split(" ")[0].split(",")[0])
said = {"id": "R1", "body": "Close! One thing about the validation, see the code.", "state": "COMMENTED", "submittedAt": "2026-12-21T15:01:00Z", "author": {"login": "bob"}}
state = {"me": "tygo-demo", "next": 1000, "people": ["ann", "bob", "carol", "tygo-demo"],
    "settings": {"mergeCommitAllowed": True, "squashMergeAllowed": True, "rebaseMergeAllowed": False, "viewerDefaultMergeMethod": "SQUASH", "deleteBranchOnMerge": False, "viewerPermission": "WRITE"},
    "repos": {
        "acme/backend": [
            pull("backend", 12, "LOGIN-42 Validate the login form", "tygo-demo", "feature/LOGIN-42", "The login endpoint now **validates** its input.\n\n- 422 with a message per field\n- `LoginRequest` holds the rules\n", [check("lint", "SUCCESS", 501), check("test", "FAILURE", 502), check("deploy", "SKIPPED", 503)],
                 [thread(901, first, line, "RIGHT", "Should this return `422` when the *password* is missing?", "bob"), thread(902, first, line, "RIGHT", "Typo here.", "bob", True)], ["ann"], [said]),
            pull("backend", 15, "RATE-9 Rate limits per route", "ann", "feature/RATE-9", "Limits for login and api.", [check("test", "SUCCESS", 601)], [], ["tygo-demo"])],
        "acme/frontend": [pull("frontend", 7, "LOGIN-42 Show the errors of the login form", "tygo-demo", "feature/LOGIN-42", "Goes with backend #12.", [check("test", "SUCCESS", 701)])]}}
for repo, pulls in state["repos"].items():
    for pr in pulls:  # GitHub keeps the commits of each pull request under this name
        git(repo.split("/")[1], "update-ref", f"refs/pull/{pr['number']}/head", pr["headRefOid"])
json.dump(state, open(target, "w"), indent=1)
PY
cat <<TXT
cargo build -p tandom --features driver
HOME=$dir/home XDG_CONFIG_HOME=$dir/home/.config TANDOM_PROJECTS_DIR=$projects FAKE_GH_STATE=$dir/state.json PATH=$dir/bin:\$PATH \\
  WS_CLAUDE_CLI=$here/scripts/fake-claude.sh FAKE_CLAUDE_LOG=$dir/claude GPUI_KIT_DRIVER=socket:$dir/ws.sock GPUI_KIT_DRIVER_SIZE=1440x900 target/debug/tandom
TXT

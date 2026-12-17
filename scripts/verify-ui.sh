#!/usr/bin/env bash
# End-to-end check of the shell in the Linux container: builds a fresh fixture, runs the app
# under Xvfb with its own HOME, drives it through the real UI and checks the results on disk.
# Screenshots go to docs/shots/. Prints PASS/FAIL per check and exits 1 when one failed.
# Usage: scripts/verify-ui.sh
set -uo pipefail
cd "$(dirname "$0")/.."
export DISPLAY="${DISPLAY:-:99}"
work=/tmp/ws-verify
projects="$work/projects"
home="$work/home"
shots="$PWD/docs/shots"
sock=/tmp/ws.sock
failed=0
# Round 2: the app reads Claude panel events to inject from this file (Ctrl+Alt+Shift+F9), and a
# stand-in notify-send on the PATH records what a native notification would have shown.
export WS_DEBUG_INJECT="$work/inject.txt"
export PATH="$work/bin:$PATH"
# The Claude panel talks to the stand-in CLI (for the background tasks dropdown).
export WS_CLAUDE_CLI="$PWD/scripts/fake-claude.sh" FAKE_CLAUDE_LOG="$work/fake-claude" FAKE_CLAUDE_AGENT_SECONDS=30

d() { scripts/drive.py "$sock" "$@" >>"$work/drive.log" 2>&1 || { echo "  (driver command failed: $*)"; failed=1; }; }
check() { # check "<what>" <command...>
  local what="$1"; shift
  if "$@" >/dev/null 2>&1; then echo "PASS  $what"; else echo "FAIL  $what"; failed=1; fi
}
start() {
  scripts/run-xvfb.sh "$projects" "$home" >>"$work/run.log" 2>&1
  d 'wait 3000'
  # Without a window manager nothing gives the window focus; the git poll only runs with focus.
  xdotool search --name Workspaces 2>/dev/null | head -1 | xargs -r xdotool windowfocus 2>/dev/null || true
}
stop() { scripts/drive.py "$sock" quit >/dev/null 2>&1; sleep 1; }
running() { pgrep -x workspaces >/dev/null; }
refocus() { # focus away and back: the app looks for workspaces again when its window becomes active
  local win root
  win="$(xdotool search --name Workspaces 2>/dev/null | head -1)"
  root="$(xwininfo -root | awk '/Window id/ {print $4}')"
  xdotool windowfocus "$root" 2>/dev/null; sleep 0.7; xdotool windowfocus "$win" 2>/dev/null; sleep 0.7
}
open_by_search() { d 'key ctrl-shift-o' "type $1" 'wait 1200' 'key enter' 'wait 900'; }
has() { scripts/drive.py "$sock" "find $1" 2>/dev/null | grep -q '"count":[1-9]'; } # an element with this selector is on screen
state_is() { python3 -I -c "import json,sys; s=json.load(open(sys.argv[1])); sys.exit(0 if ($1) else 1)" "$state"; } # a Python test on the state file (s)
unfocus() { xdotool windowfocus "$(xwininfo -root | awk '/Window id/ {print $4}')" 2>/dev/null; sleep 0.7; }
focus() { xdotool search --name Workspaces 2>/dev/null | head -1 | xargs -r xdotool windowfocus 2>/dev/null; sleep 0.7; }
other() { git -c user.name=other -c user.email=other@example.com "$@"; } # git as a colleague, in another clone
main_fingerprint() {
  (cd "$projects/acme/main" && for r in backend frontend; do git -C $r rev-parse HEAD; git -C $r status -s; git -C $r stash list; done
   find . -path ./backend/.git -prune -o -path ./frontend/.git -prune -o -type f -print | sort | xargs md5sum) | md5sum
}

stop
rm -rf "$work"; mkdir -p "$work/bin" "$home" "$shots"
scripts/make-fixture.sh "$projects" >/dev/null 2>&1
# The app commits as the user: git needs an identity in the temp HOME.
printf '[user]\n\tname = Verify User\n\temail = verify@example.com\n' > "$home/.gitconfig"
printf '#!/bin/sh\nprintf "%%s\\n" "$*" >> "%s"\n' "$work/notify.log" > "$work/bin/notify-send"; chmod +x "$work/bin/notify-send"
state="$home/.config/workspaces-app/state.json"
ui="$home/.config/workspaces-app/ui-state.txt"
t="$projects/acme/LOGIN-42"

# ---- start, ticket menu, switch ticket ------------------------------------------------------
start
check "state file is written in the temp HOME" test -f "$state"
check "first run opens acme/main" grep -q "$projects/acme/main" "$state"
d 'click id:ticket-switcher' 'wait 900' "shot $shots/ticket-menu.png" 'click id:ticket-item-1' 'wait 1500'
check "ticket menu switches to LOGIN-42 (saved as active tab)" grep -q '"activeTab": 1' "$state"

# ---- open files from both repos, search, jump to a text hit ---------------------------------
open_by_search 'api.php'
open_by_search 'login.vue'
d 'key ctrl-shift-o' 'type login' 'wait 1500' "shot $shots/search.png"
# 5 file hits, then the text hits: the 6th "down" is line 10 of LoginController.php
d 'key down' 'key down' 'key down' 'key down' 'key down' 'key down' 'wait 200' 'key enter' 'wait 1000'
d 'key ctrl-shift-o' 'key escape' 'wait 1200' 'click id:editor-tab-2' 'wait 600' "shot $shots/main.png"
check "open files of both repos are remembered" bash -c "grep -q 'file.$t/backend/routes/api.php' '$ui' && grep -q 'file.$t/frontend/pages/login.vue' '$ui'"
check "text hit opened LoginController.php as the active tab" grep -q "active.$t/backend/app/Http/Controllers/LoginController.php" "$ui"

# ---- edit and save ---------------------------------------------------------------------------
d 'key end' 'type // edited by verify-ui' 'wait 300' 'key ctrl-s' 'wait 1200'
check "Ctrl+S wrote the edit to disk on the line of the text hit" bash -c "sed -n 10p '$t/backend/app/Http/Controllers/LoginController.php' | grep -q 'edited by verify-ui'"

# ---- a file that changed on disk is not overwritten without asking ---------------------------
lc="$t/backend/app/Http/Controllers/LoginController.php"
d 'type //mine-unsaved' 'wait 400'
echo '// theirs, written by another program' >> "$lc"
d 'key ctrl-s' 'wait 1200' "shot $shots/save-conflict.png"
check "Ctrl+S does not overwrite a file that changed on disk" bash -c "grep -q 'theirs, written' '$lc' && ! grep -q 'mine-unsaved' '$lc'"
d 'click id:save-conflict-cancel' 'wait 500'
check "Cancel leaves the other program's version on disk" bash -c "grep -q 'theirs, written' '$lc' && ! grep -q 'mine-unsaved' '$lc'"
d 'key ctrl-s' 'wait 1200' 'click id:save-conflict-overwrite' 'wait 1200'
check "Overwrite writes the tab's text" bash -c "grep -q 'mine-unsaved' '$lc' && ! grep -q 'theirs, written' '$lc'"

# ---- quitting with unsaved files asks first --------------------------------------------------
d 'type //quit-unsaved' 'wait 400' 'key ctrl-q' 'wait 1000' "shot $shots/quit-unsaved.png"
check "Ctrl+Q with an unsaved file does not quit" bash -c "pgrep -x workspaces >/dev/null && ! grep -q 'quit-unsaved' '$lc'"
d 'click id:quit-cancel' 'wait 500'
python3 -I scripts/x11-close.py "$(xdotool search --name Workspaces | head -1)"
d 'wait 1000'
check "the window's close button does not close it either" running
d 'click id:quit-cancel' 'wait 500' 'key ctrl-s' 'wait 1200'
check "after Cancel the edit is still there and can be saved" grep -q 'quit-unsaved' "$lc"

# ---- unsaved edits survive a workspace switch -----------------------------------------------
d 'click id:editor-tab-1' 'wait 500' 'key ctrl-end' 'type <!-- kept across the switch -->' 'wait 300'
check "unsaved edit is not on disk yet" bash -c "! grep -q 'kept across the switch' '$t/frontend/pages/login.vue'"
# (round 2: the rail only has the workspaces that were opened, so chat comes from All workspaces)
check "the fixture has at least 12 workspaces" test "$(ls -d "$projects"/*/.workspace.json | wc -l)" -ge 12
check "the rail shows only the opened workspace" bash -c "$(declare -f has); sock=$sock; has id:rail-workspace-0 && ! has id:rail-workspace-1"
d 'click id:workspace-switcher' 'wait 300' 'click id:workspace-all' 'wait 700' "shot $shots/r2-all-workspaces.png" 'type chat' 'wait 500' "shot $shots/r2-all-workspaces-search.png" 'key enter' 'wait 1500'
d 'click id:tree-row-3' 'wait 800' "shot $shots/workspace-chat.png"
check "All workspaces opened chat by search and put it on top of the rail" state_is "s['rail'] == ['$projects/chat', '$projects/acme']"
check "second workspace opened (chat/main is the active tab)" bash -c "grep -A1 '\"activeTab\"' '$state' >/dev/null && tail -c 2000 '$state' | grep -q '\"activeTab\": 2' && grep -q '$projects/chat/main' '$state'"
d 'click id:rail-workspace-1' 'wait 1200' "shot $shots/back-in-acme.png" 'key ctrl-s' 'wait 1200'
check "back in acme the unsaved edit was still in the editor (saved now)" grep -q 'kept across the switch' "$t/frontend/pages/login.vue"

# ---- repo menu, close a modified tab ---------------------------------------------------------
d 'click id:tree-row-0 right' 'wait 500' "shot $shots/repo-menu.png" 'click id:open-in-zed' 'wait 800'
d 'click id:editor-tab-0' 'wait 400' 'type x' 'wait 200' 'key ctrl-w' 'wait 700' "shot $shots/close-modified.png" 'click id:close-discard' 'wait 600'
check "closing a modified tab with Discard leaves the file alone" bash -c "! head -1 '$t/backend/routes/api.php' | grep -q '^x'"
check "the closed tab is no longer remembered" bash -c "sleep 1; ! grep -q 'file.$t/backend/routes/api.php' '$ui'"

# ---- new ticket ------------------------------------------------------------------------------
before="$(main_fingerprint)"
d 'click id:ticket-switcher' 'wait 500' 'click id:new-ticket' 'wait 800' 'type TEST-1' 'wait 400' "shot $shots/new-ticket.png"
d 'click id:new-ticket-create' 'wait 5000'
check "New ticket created worktrees for both repos" bash -c "test -f '$projects/acme/TEST-1/backend/.git' && test -f '$projects/acme/TEST-1/frontend/.git'"
check "the worktrees are on feature/TEST-1" bash -c "test \"\$(git -C '$projects/acme/TEST-1/backend' branch --show-current)\" = feature/TEST-1 && test \"\$(git -C '$projects/acme/TEST-1/frontend' branch --show-current)\" = feature/TEST-1"
check "the configured file (.env) was copied and the ticket is in .workspace.json" bash -c "test -f '$projects/acme/TEST-1/backend/.env' && grep -q TEST-1 '$projects/acme/.workspace.json'"
check "the new ticket was opened" grep -q "$projects/acme/TEST-1" "$state"

# ---- finish: refused, second confirmation, discard ------------------------------------------
echo scratch > "$projects/acme/TEST-1/backend/scratch.txt"
d 'click id:ticket-switcher' 'wait 600' 'click id:finish-ticket' 'wait 1500' "shot $shots/finish.png"
d 'click id:finish-confirm' 'wait 2000' "shot $shots/finish-refused.png"
check "Finish without force refuses while there are uncommitted changes" test -f "$projects/acme/TEST-1/backend/scratch.txt"
d 'click id:finish-discard' 'wait 500' "shot $shots/finish-confirm-discard.png" 'click id:finish-cancel' 'wait 600'
check "backing out of the second confirmation keeps the ticket" test -f "$projects/acme/TEST-1/backend/scratch.txt"
d 'click id:ticket-switcher' 'wait 600' 'click id:finish-ticket' 'wait 1500' 'click id:finish-confirm' 'wait 2000' \
  'click id:finish-discard' 'wait 500' 'click id:finish-discard-confirm' 'wait 3500' "shot $shots/finish-done.png" 'click id:finish-close' 'wait 600'
check "after the second confirmation the ticket folder is gone" bash -c "! test -e '$projects/acme/TEST-1'"
check "its worktrees and links are gone too" bash -c "! git -C '$projects/acme/main/backend' worktree list | grep -q TEST-1 && ! test -e '$projects/acme-test-1-backend' && ! grep -q TEST-1 '$projects/acme/.workspace.json'"
check "main is untouched by create + finish" test "$before" = "$(main_fingerprint)"
check "the finished ticket's tab is closed" bash -c "! grep -q '$projects/acme/TEST-1' '$state'"

# ---- finish a clean ticket without force -----------------------------------------------------
d 'click id:ticket-switcher' 'wait 500' 'click id:new-ticket' 'wait 800' 'type TEST-2' 'click id:new-ticket-repo-1' 'wait 300' 'click id:new-ticket-create' 'wait 5000'
check "a ticket with one repo ticked has only that worktree" bash -c "test -f '$projects/acme/TEST-2/backend/.git' && ! test -e '$projects/acme/TEST-2/frontend'"
d 'click id:ticket-switcher' 'wait 600' 'click id:finish-ticket' 'wait 1500' 'click id:finish-confirm' 'wait 3500' 'click id:finish-close' 'wait 600'
check "a clean ticket is finished by the first Finish" bash -c "! test -e '$projects/acme/TEST-2'"
check "main is still untouched" test "$before" = "$(main_fingerprint)"

# ---- a ticket folder that disappears: its unsaved tabs are rescued ---------------------------
d 'click id:ticket-switcher' 'wait 500' 'click id:new-ticket' 'wait 800' 'type TEST-3' 'click id:new-ticket-repo-1' 'wait 300' 'click id:new-ticket-create' 'wait 5000'
open_by_search 'api.php'
d 'key ctrl-end' 'type //rescue-me' 'wait 500'
mv "$projects/acme/TEST-3" "$work/TEST-3-away"
refocus
d 'wait 2500' "shot $shots/rescued.png"
check "the unsaved text of a ticket that vanished is written to the recovery folder" grep -rqs 'rescue-me' "$home/.config/workspaces-app/recovered"
mv "$work/TEST-3-away" "$projects/acme/TEST-3"
check "the ticket's own files were not written" bash -c "! grep -rqs 'rescue-me' '$projects/acme/TEST-3' '$projects/acme/main'"
refocus
d 'wait 2000' 'click id:ticket-switcher' 'wait 600' 'click id:ticket-item-2' 'wait 1500' \
  'click id:ticket-switcher' 'wait 600' 'click id:finish-ticket' 'wait 1500' 'click id:finish-confirm' 'wait 3500' 'click id:finish-close' 'wait 600'
check "the ticket that came back can be finished" bash -c "! test -e '$projects/acme/TEST-3'"

# ---- restart ---------------------------------------------------------------------------------
d 'click id:ticket-switcher' 'wait 500' 'click id:ticket-item-1' 'wait 1500'
stop
start
d "shot $shots/after-restart.png"
check "after a restart LOGIN-42 is the active tab again" bash -c "python3 -I -c \"import json,sys; s=json.load(open('$state')); sys.exit(0 if s['openTabs'][s['activeTab']]=='$t' else 1)\""
check "its editor tabs are still remembered" bash -c "grep -q 'file.$t/frontend/pages/login.vue' '$ui' && grep -q 'active.$t' '$ui'"
d 'key ctrl-s' 'wait 500'

# ==== round 2 =================================================================================
be="$t/backend"; fe="$t/frontend"
origin_be="$projects/.remotes/acme-backend.git"; origin_fe="$projects/.remotes/acme-frontend.git"
rev() { git -C "$1" rev-parse "${2:-HEAD}"; }

# ---- rail: only opened workspaces, All workspaces, title bar double click ---------------------
check "after the restart the rail still has exactly chat and acme" bash -c "$(declare -f has); sock=$sock; has id:rail-workspace-1 && ! has id:rail-workspace-2"
d 'click id:workspace-switcher' 'wait 300' 'click id:workspace-all' 'wait 600' 'type kas' 'wait 500' 'key enter' 'wait 1500'
check "All workspaces: typing 'kas' and Enter opens kassa and adds it to the rail" state_is "s['rail'][0] == '$projects/kassa' and s['openTabs'][s['activeTab']] == '$projects/kassa/main'"
d 'click id:ticket-switcher' 'wait 500' 'click id:ticket-item-1' 'wait 1200' # kassa/PAY-7 was shown once
d 'click id:rail-workspace-2' 'wait 1500'
check "the rail badge goes back to acme and its last ticket" state_is "s['openTabs'][s['activeTab']] == '$t'"
d 'click id:title-bar-centre count=2' 'wait 600'
check "double-clicking the title bar does not upset the app (no window manager here to maximise)" running

# ---- git menu: push, fetch, pull -------------------------------------------------------------
d 'click id:git-repo-0' 'wait 700' "shot $shots/r2-git-menu.png" 'click id:git-push' 'wait 3000' "shot $shots/r2-git-result-card.png"
check "Push sent backend's branch to origin and set its upstream" bash -c "test \"\$(git -C '$origin_be' rev-parse feature/LOGIN-42)\" = \"\$(git -C '$be' rev-parse HEAD)\" && test \"\$(git -C '$be' rev-parse --abbrev-ref '@{u}')\" = origin/feature/LOGIN-42"
other clone -q "$origin_be" "$work/other-be" 2>/dev/null
other -C "$work/other-be" checkout -q feature/LOGIN-42
echo "notes from a colleague" > "$work/other-be/NOTES.md"
other -C "$work/other-be" add NOTES.md; other -C "$work/other-be" commit -qm "Colleague's notes"; other -C "$work/other-be" push -q
local_before="$(rev "$be")"; remote_head="$(rev "$work/other-be")"
d 'click id:git-repo-0' 'wait 500' 'click id:git-fetch' 'wait 3000'
check "Fetch updated origin's branch and left the local branch alone" bash -c "test \"\$(git -C '$be' rev-parse origin/feature/LOGIN-42)\" = '$remote_head' && test \"\$(git -C '$be' rev-parse HEAD)\" = '$local_before' && ! test -e '$be/NOTES.md'"
open_by_search 'LogoutController'
d 'key ctrl-shift-o' 'key escape' 'wait 600' 'key ctrl-t' 'wait 3000'
check "Ctrl+T pulled (fast-forward) the repo of the active file and kept the local changes" bash -c "test \"\$(git -C '$be' rev-parse HEAD)\" = '$remote_head' && test -f '$be/NOTES.md' && git -C '$be' status --porcelain | grep -q 'routes/api.php'"

# ---- branches: refused switch, new branch, switch back ---------------------------------------
d 'click id:git-repo-0' 'wait 500' 'click id:git-switch-branch' 'wait 1200' 'type release' 'wait 500' 'key enter' 'wait 1800' "shot $shots/r2-branch-refused.png"
check "Switch branch is refused while local changes are in the way, with git's reason shown" bash -c "$(declare -f has); sock=$sock; has id:branch-error && test \"\$(git -C '$be' branch --show-current)\" = feature/LOGIN-42"
check "the local changes are untouched by the refused switch" grep -q "Route::post('/login'" "$be/routes/api.php"
d 'click id:branch-cancel' 'wait 500'
d 'click id:git-repo-0' 'wait 500' 'click id:git-new-branch' 'wait 900' 'type feature/LOGIN-42-b' 'wait 300' 'key enter' 'wait 1800'
check "New branch creates the branch, switches to it and carries the changes along" bash -c "test \"\$(git -C '$be' branch --show-current)\" = feature/LOGIN-42-b && grep -q \"Route::post('/login'\" '$be/routes/api.php'"
d 'click id:git-repo-0' 'wait 500' 'click id:git-switch-branch' 'wait 1200' 'type LOGIN-42' 'wait 500' 'key enter' 'wait 1800'
check "Switch branch goes back when nothing is in the way" test "$(git -C "$be" branch --show-current)" = feature/LOGIN-42

# ---- commit: the Commit view (Ctrl+K), a subset, commit and push, Ctrl+Shift+K -----------------
# Rows: 0 backend, 1 routes/api.php, 2 frontend, 3 assets/css/main.css, 4 pages/login.vue. Tracked
# changes start ticked, the new login.vue does not (as in PhpStorm).
d 'key ctrl-k' 'wait 1500' "shot $shots/r3-commit-view.png"
check "Ctrl+K opens the Commit view of the left panel" has id:commit-panel-commit
d 'click id:commit-repo-tick-0' 'click id:commit-tick-3' 'click id:commit-tick-4' 'click id:commit-message' 'type Add the login page' 'wait 300' 'click id:commit-panel-commit' 'wait 2500'
check "Commit took exactly the ticked file" bash -c "test \"\$(git -C '$fe' show --name-only --format= HEAD)\" = pages/login.vue && test \"\$(git -C '$fe' log -1 --format=%s)\" = 'Add the login page'"
check "the file that was not ticked is still modified and not staged" bash -c "test \"\$(git -C '$fe' status --porcelain)\" = ' M assets/css/main.css'"
d 'click id:commit-tick-3' 'click id:commit-message' 'type Style the login form' 'wait 300' 'click id:commit-panel-push' 'wait 4000'
check "Commit and push committed the rest and pushed frontend's branch to origin" bash -c "test -z \"\$(git -C '$fe' status --porcelain)\" && test \"\$(git -C '$origin_fe' rev-parse feature/LOGIN-42)\" = \"\$(git -C '$fe' rev-parse HEAD)\""
d 'click id:commit-repo-tick-0' 'click id:commit-message' 'type Login route and controller notes' 'wait 300' 'click id:commit-panel-commit' 'wait 2500'
check "Commit with everything ticked leaves backend clean" bash -c "test -z \"\$(git -C '$be' status --porcelain)\" && test \"\$(git -C '$be' rev-list --count origin/feature/LOGIN-42..HEAD)\" = 1"
d 'key ctrl-shift-k' 'wait 2000' "shot $shots/r3-push-dialog.png" 'click id:push-confirm' 'wait 3000'
check "Ctrl+Shift+K opens Push and pushes backend" bash -c "test \"\$(git -C '$origin_be' rev-parse feature/LOGIN-42)\" = \"\$(git -C '$be' rev-parse HEAD)\""

# ---- pull that can not fast-forward: nothing changes, rebase is a separate button -------------
other -C "$work/other-be" pull -q
echo "more notes" >> "$work/other-be/NOTES.md"
other -C "$work/other-be" commit -qam "More notes"; other -C "$work/other-be" push -q
echo "local only" > "$be/LOCAL.md"
other -C "$be" add LOCAL.md; other -C "$be" commit -qm "Local only"
diverged="$(rev "$be")"
d 'wait 6500' 'click id:git-repo-0' 'wait 500' 'click id:git-pull' 'wait 3000' "shot $shots/r2-pull-refused.png"
check "Pull that can not fast-forward changes nothing and offers Pull with rebase" bash -c "$(declare -f has); sock=$sock; has id:card-action-0 && test \"\$(git -C '$be' rev-parse HEAD)\" = '$diverged' && test -z \"\$(git -C '$be' status --porcelain)\""
d 'click id:card-action-0' 'wait 3500'
check "Pull with rebase puts the local commit on top of origin's, without a merge commit" bash -c "test \"\$(git -C '$be' rev-parse HEAD~1)\" = \"\$(git -C '$work/other-be' rev-parse HEAD)\" && test \"\$(git -C '$be' rev-list --merges --count HEAD)\" = 0 && test -f '$be/LOCAL.md'"
d 'click id:git-repo-0' 'wait 500' 'click id:git-push-all' 'wait 4000'
check "Push all repos pushed the rebased commit" bash -c "test \"\$(git -C '$origin_be' rev-parse feature/LOGIN-42)\" = \"\$(git -C '$be' rev-parse HEAD)\""
d 'click id:git-repo-0' 'wait 500' 'click id:git-pull-all' 'wait 4000'
check "Pull all repos leaves both repos where they were (up to date)" bash -c "test \"\$(git -C '$origin_be' rev-parse feature/LOGIN-42)\" = \"\$(git -C '$be' rev-parse HEAD)\" && test \"\$(git -C '$origin_fe' rev-parse feature/LOGIN-42)\" = \"\$(git -C '$fe' rev-parse HEAD)\""
check "nothing in the git menu rewrote origin (no force): the colleague's commits are all still there" bash -c "git -C '$origin_be' merge-base --is-ancestor '$remote_head' feature/LOGIN-42"

# ---- show changes ------------------------------------------------------------------------------
echo "/* changed for show changes */" >> "$fe/assets/css/main.css"
d 'click id:git-repo-1' 'wait 1500' 'click id:git-show-changes' 'wait 700' "shot $shots/r2-show-changes.png" 'click id:change-item-0' 'wait 1500'
check "Show changes lists the changed file and a click opens its diff" has id:diff-view

# ---- settings ----------------------------------------------------------------------------------
d 'click id:settings' 'wait 900' 'click id:settings-page-appearance' 'wait 200' 'click id:settings-font-plus' 'wait 200' 'click id:settings-font-plus' 'wait 200' 'click id:settings-reduce-motion' 'wait 200' 'click id:settings-page-notifications' 'wait 200' 'click id:settings-notify-in-app' 'wait 1200' "shot $shots/r2-settings.png"
check "Settings are saved: font size 15, reduce motion on, in-app notifications off" state_is "s['ui']['editorFontSize'] == 15 and s['ui']['reduceMotion'] is True and s['ui']['notifyInApp'] is False and s['ui']['notifyNative'] is True"
d 'click id:settings-notify-in-app' 'wait 200' 'click id:settings-page-appearance' 'wait 200' 'click id:settings-reduce-motion' 'wait 200' 'click id:settings-font-minus' 'wait 1200'
check "and changed back: font size 14, reduce motion off, in-app notifications on" state_is "s['ui']['editorFontSize'] == 14 and s['ui']['reduceMotion'] is False and s['ui']['notifyInApp'] is True"
mkdir -p "$work/projects2/solo/main"; echo "# solo" > "$work/projects2/solo/main/README.md"
other -C "$work/projects2/solo/main" init -q -b main; other -C "$work/projects2/solo/main" add -A; other -C "$work/projects2/solo/main" commit -qm init
printf '{\n  "name": "solo",\n  "repos": { "solo": {} }\n}\n' > "$work/projects2/solo/.workspace.json"
d 'click id:settings-page-workspaces' 'wait 200' 'click id:settings-dir' 'wait 200' 'key ctrl-a' "type $work/nope" 'key enter' 'wait 900'
check "a projects folder that does not exist is not saved" state_is "s['projectsDir'] != '$work/nope'"
d 'key ctrl-a' "type $work/projects2" 'key enter' 'wait 2500' "shot $shots/r2-settings-projects.png" 'click id:settings-close' 'wait 600'
check "another projects folder is saved" state_is "s['projectsDir'] == '$work/projects2'"
d 'click id:workspace-switcher' 'wait 300' 'click id:workspace-all' 'wait 700'
check "and its workspaces are found again (one, not the fourteen of before)" bash -c "$(declare -f has); sock=$sock; has id:all-ws-item-0 && ! has id:all-ws-item-1"
d 'key enter' 'wait 1500'
check "the workspace of the new folder opens" state_is "s['openTabs'][s['activeTab']] == '$work/projects2/solo/main'"
d 'click id:settings' 'wait 900' 'click id:settings-page-workspaces' 'wait 200' 'click id:settings-dir' 'wait 200' 'key ctrl-a' "type $projects" 'key enter' 'wait 3000' 'click id:settings-close' 'wait 600'
check "back in the first folder the rail and the open tickets are as before" bash -c "$(declare -f has state_is); sock=$sock; state='$state'; has id:rail-workspace-2 && state_is \"s['projectsDir'] == '$projects' and '$projects/kassa' in s['rail'] and '$t' in s['openTabs']\""
d 'click id:workspace-switcher' 'wait 500' "shot $shots/r2-workspace-menu.png" 'key escape' 'wait 300'
# the rail is now solo (not shown: other folder), kassa, chat, acme
d 'click id:rail-workspace-2' 'wait 1500' 'click id:ticket-switcher' 'wait 500' 'click id:ticket-item-1' 'wait 1500'
check "LOGIN-42 has its editor tabs again" grep -q "file.$fe/pages/login.vue" "$ui"

# ---- notifications: card, rail dot, hover card, Show, native ----------------------------------
printf 'finished\t%s\tFix failing tests\tok\n' "$projects/kassa/PAY-7" > "$WS_DEBUG_INJECT"
d 'wait 6500' 'key ctrl-alt-shift-f9' 'wait 900' "shot $shots/r2-notification.png"
check "an injected TurnFinished for another ticket shows a notification card" has id:card-0
check "and a dot on that workspace's rail badge" has id:rail-dot-0
d 'move id:rail-workspace-0' 'wait 1200' "shot $shots/r2-rail-hover.png"
check "hovering a rail badge shows its card" has id:rail-card
d 'move 700 500' 'wait 400' 'click id:card-action-0' 'wait 1500'
check "Show on the card switches to that workspace and ticket" state_is "s['openTabs'][s['activeTab']] == '$projects/kassa/PAY-7'"
check "visiting clears the dot" bash -c "$(declare -f has); sock=$sock; ! has id:rail-dot-0"
printf 'finished\t%s\tStopped by hand\tstopped\n' "$t" > "$WS_DEBUG_INJECT"
d 'key ctrl-alt-shift-f9' 'wait 900'
check "a turn the user stopped gives no card and no dot" bash -c "$(declare -f has); sock=$sock; ! has id:card-0 && ! has id:rail-dot-2"
printf 'finished\t%s\tLogin "endpoint"\tok\n' "$t" > "$WS_DEBUG_INJECT"
unfocus
d 'key ctrl-alt-shift-f9' 'wait 1500'
check "with the window not active a native notification is sent (stand-in notify-send)" grep -q 'Claude finished acme · LOGIN-42 · Login "endpoint"' "$work/notify.log"
focus
printf 'attention\t%s\tLogin endpoint\tBash needs permission\n' "$t" > "$WS_DEBUG_INJECT"
d 'wait 1500' 'key ctrl-alt-shift-f9' 'wait 7000' "shot $shots/r2-needs-attention.png"
check "NeedsAttention gives a card that stays (still there after 7 s)" has id:card-0

# ---- close a workspace from the rail, with the unsaved check ---------------------------------
open_by_search 'index.php'
d 'key ctrl-shift-o' 'key escape' 'wait 600' 'click id:editor-tab-0' 'wait 400' 'key ctrl-end' 'type //unsaved-close' 'wait 400'
d 'click id:rail-workspace-0 right' 'wait 600' "shot $shots/r2-rail-menu.png" 'click id:rail-close' 'wait 900' "shot $shots/r2-close-unsaved.png"
check "Close on a badge asks first when files are unsaved" has id:close-ws-discard
d 'click id:close-ws-cancel' 'wait 600'
check "Cancel keeps the workspace on the rail" state_is "'$projects/kassa' in s['rail']"
d 'click id:rail-workspace-0 right' 'wait 600' 'click id:rail-close' 'wait 900' 'click id:close-ws-discard' 'wait 1500'
check "Discard and close takes it off the rail and closes its tickets' tabs" state_is "'$projects/kassa' not in s['rail'] and not any(tab.startswith('$projects/kassa/') for tab in s['openTabs'])"
check "nothing was written to its files" bash -c "! grep -rqs 'unsaved-close' '$projects/kassa'"
check "the next workspace on the rail took over" state_is "s['openTabs'][s['activeTab']].startswith('$projects/chat/')"
d 'click id:rail-workspace-1' 'wait 1500'
check "a rail click goes to the ticket where Claude finished (LOGIN-42) and clears its dot" bash -c "$(declare -f has state_is); sock=$sock; state='$state'; state_is \"s['openTabs'][s['activeTab']] == '$t'\" && ! has id:rail-dot-1"
d 'click id:card-close-0' 'wait 400'

# ---- tree: icons, and the repo name has priority over the branch in a narrow panel -------------
d 'click id:editor-tab-0' 'wait 600' "shot $shots/r2-tree-icons.png"
d 'drag 325 500 to 205 500' 'wait 700' "shot $shots/r2-tree-narrow.png" 'drag 235 500 to 325 500' 'wait 600'

# ---- a full rail scrolls, with a fade at the bottom and, once scrolled, at the top -------------
for name in crm dienst eind fact groot help intra kas leden maga plan ware; do
  d 'click id:workspace-switcher' 'wait 300' 'click id:workspace-all' 'wait 400' "type $name" 'wait 300' 'key enter' 'wait 1000'
done
check "every workspace that was opened is on the rail (14)" state_is "len([r for r in s['rail'] if r.startswith('$projects/')]) == 14"
d 'resize 1440 600' 'wait 900' "shot $shots/r2-rail-fade.png" 'scroll 26 300 0 -90' 'wait 600' "shot $shots/r2-rail-fade-scrolled.png" 'move 700 300' 'resize 1440 900' 'wait 900'
d 'click id:workspace-switcher' 'wait 300' 'click id:workspace-all' 'wait 400' 'type acme' 'wait 300' 'key enter' 'wait 1500'
check "back in acme / LOGIN-42 for the last checks" state_is "s['openTabs'][s['activeTab']] == '$t'"

# ==== Mac changes: centred title bar, collapsible panels, background tasks ========================
d 'click id:editor-tab-0' 'wait 500' "shot $shots/merge-main.png"
check "the title bar has both panel toggles next to the switchers" bash -c "$(declare -f has); sock=$sock; has id:toggle-files-panel && has id:toggle-claude-panel && has id:workspace-switcher && has id:ticket-switcher"
d 'click id:toggle-files-panel' 'wait 700' "shot $shots/merge-files-collapsed.png"
check "the Files toggle hides the Files panel and saves it" bash -c "$(declare -f has state_is); sock=$sock; state='$state'; ! has id:tree-row-0 && state_is \"s['filesCollapsed'] is True and s['claudeCollapsed'] is False\""
d 'click id:toggle-claude-panel' 'wait 700' "shot $shots/merge-collapsed.png"
check "the Claude toggle hides the Claude panel and saves it" bash -c "$(declare -f has state_is); sock=$sock; state='$state'; ! has id:claude-model && state_is \"s['filesCollapsed'] is True and s['claudeCollapsed'] is True\""
d 'click id:toggle-files-panel' 'wait 500' 'click id:toggle-claude-panel' 'wait 700'
check "both toggles bring the panels back" bash -c "$(declare -f has state_is); sock=$sock; state='$state'; has id:tree-row-0 && has id:claude-model && state_is \"s['filesCollapsed'] is False and s['claudeCollapsed'] is False\""
check "no background tasks chip while no subagent runs" bash -c "$(declare -f has); sock=$sock; ! has id:background-tasks"
d 'click label:"Ask Claude. Paste or drop files and images here"' 'type Use a subagent for both repos' 'key enter' 'wait 2500'
check "two running subagents show the background tasks chip in the status bar" has id:background-tasks
d 'click id:background-tasks' 'wait 700' "shot $shots/merge-background-tasks.png"
check "its dropdown lists both subagents" bash -c "$(declare -f has); sock=$sock; has id:background-task-0 && has id:background-task-1 && ! has id:background-task-2"
d 'click id:background-tasks' 'wait 400' 'click id:git-repo-0' 'wait 700' "shot $shots/merge-git-menu.png"
check "the git menu opens next to the background tasks chip" bash -c "$(declare -f has); sock=$sock; has id:git-push && has id:background-tasks"
d 'click id:git-repo-0' 'wait 400'
printf 'finished\t%s\tFix failing tests\tok\n' "$projects/chat/main" > "$WS_DEBUG_INJECT"
d 'key ctrl-alt-shift-f9' 'wait 900' "shot $shots/merge-notification.png"
check "a notification card shows while subagents run" has id:card-0
d 'click id:card-close-0' 'wait 400' 'click id:ticket-switcher' 'wait 500' 'click id:ticket-item-0' 'wait 1500'
check "the chip counts subagents of other open tickets too (shown in acme/main)" bash -c "$(declare -f has state_is); sock=$sock; state='$state'; has id:background-tasks && state_is \"s['openTabs'][s['activeTab']] == '$projects/acme/main'\""
d 'click id:background-tasks' 'wait 600' 'click id:background-task-0' 'wait 1500'
check "a click on a background task goes to its ticket" state_is "s['openTabs'][s['activeTab']] == '$t'"
for _ in $(seq 45); do has id:background-tasks || break; sleep 1; done
check "the chip goes away when the subagents are done" bash -c "$(declare -f has); sock=$sock; ! has id:background-tasks"
d 'click id:editor-tab-0' 'wait 500'

# ---- quit and discard ------------------------------------------------------------------------
d 'type //never-saved' 'wait 400' 'key ctrl-q' 'wait 1000'
check "Ctrl+Q asks again" running
scripts/drive.py "$sock" 'click id:quit-discard' >>"$work/drive.log" 2>&1 || true # the app may be gone before it answers
for _ in $(seq 20); do running || break; sleep 0.5; done
check "Discard and quit ends the app and writes nothing" bash -c "! pgrep -x workspaces >/dev/null && ! grep -rqs 'never-saved' '$t'"
running && stop

echo
if [ "$failed" = 0 ]; then echo "all checks passed; screenshots in docs/shots/"; else echo "SOME CHECKS FAILED (driver log: $work/drive.log)"; fi
exit "$failed"

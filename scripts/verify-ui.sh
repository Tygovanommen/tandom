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
open_by_search() { d 'key ctrl-p' "type $1" 'wait 1200' 'key enter' 'wait 900'; }
main_fingerprint() {
  (cd "$projects/acme/main" && for r in backend frontend; do git -C $r rev-parse HEAD; git -C $r status -s; git -C $r stash list; done
   find . -path ./backend/.git -prune -o -path ./frontend/.git -prune -o -type f -print | sort | xargs md5sum) | md5sum
}

stop
rm -rf "$work"; mkdir -p "$work" "$shots"
scripts/make-fixture.sh "$projects" >/dev/null 2>&1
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
d 'key ctrl-p' 'type login' 'wait 1500' "shot $shots/search.png"
# 5 file hits, then the text hits: the 6th "down" is line 10 of LoginController.php
d 'key down' 'key down' 'key down' 'key down' 'key down' 'key down' 'wait 200' 'key enter' 'wait 1000'
d 'key ctrl-p' 'key escape' 'wait 1200' 'click id:editor-tab-2' 'wait 600' "shot $shots/main.png"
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
d 'click id:rail-workspace-1' 'wait 1500' 'click id:tree-row-3' 'wait 800' "shot $shots/workspace-chat.png"
check "second workspace opened (chat/main is the active tab)" bash -c "grep -A1 '\"activeTab\"' '$state' >/dev/null && tail -c 2000 '$state' | grep -q '\"activeTab\": 2' && grep -q '$projects/chat/main' '$state'"
d 'click id:rail-workspace-0' 'wait 1200' "shot $shots/back-in-acme.png" 'key ctrl-s' 'wait 1200'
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

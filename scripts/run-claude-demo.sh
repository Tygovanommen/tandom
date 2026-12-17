#!/usr/bin/env bash
# Builds the Claude panel demo with the driver feature and runs it on a virtual display against
# the fake CLI (scripts/fake-claude.sh) and a fixture ticket folder with a fake Claude history.
# Usage: scripts/run-claude-demo.sh            (extra environment is passed on, e.g. WS_DEMO_RESTORE)
# Then:  scripts/drive.py /tmp/claude-demo.sock 'click id:claude-settings' 'shot "Claude demo" /tmp/shot.png' quit
# Logs:  /tmp/claude-demo.log (panel events as EVENT lines), /tmp/claude-demo/fake-cli/{args,stdin,env}.log
set -euo pipefail
cd "$(dirname "$0")/.."
here="$PWD"
export DISPLAY="${CLAUDE_DEMO_DISPLAY:-:98}"
if ! xdpyinfo >/dev/null 2>&1; then
  Xvfb "$DISPLAY" -screen 0 900x900x24 >/tmp/xvfb-claude-demo.log 2>&1 &
  sleep 1
fi
cargo build -p workspaces --bin claude_demo --features driver

root=/tmp/claude-demo
ticket="$root/LOGIN-42"
if [ -z "${CLAUDE_DEMO_KEEP:-}" ]; then
  rm -rf "$root"
fi
mkdir -p "$ticket/backend/app/Http/Requests" "$ticket/backend/routes" "$ticket/frontend/pages" "$root/fake-cli"
echo "<?php // request" > "$ticket/backend/app/Http/Requests/LoginRequest.php"
echo "<?php // routes" > "$ticket/backend/routes/api.php"
# a small picture to attach
convert -size 64x64 gradient:'#4a6fa5-#a56f4a' "$ticket/design.png" 2>/dev/null || true

# a fake Claude Code history for the ticket folder: two earlier conversations
config="$root/claude-config"
folder="$config/projects/$(printf '%s' "$ticket" | sed 's/[^A-Za-z0-9]/-/g')"
mkdir -p "$folder"
cat > "$folder/11111111-aaaa-bbbb-cccc-000000000001.jsonl" <<'JSON'
{"type":"user","message":{"role":"user","content":"Why does the login form lose its state when the page reloads?"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"The form state lives in a `ref` that is created on every mount. Let me look at the page."}]}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/tmp/claude-demo/LOGIN-42/frontend/pages/login.vue"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"x"}]}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Keep it in `useState('login')` instead, so it survives a reload."}]}}
JSON
cat > "$folder/22222222-aaaa-bbbb-cccc-000000000002.jsonl" <<'JSON'
{"type":"user","message":{"role":"user","content":"Review the API routes"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"All routes are behind `auth:sanctum` except `POST /api/login`."}]}}
JSON
touch -d '3 hours ago' "$folder/11111111-aaaa-bbbb-cccc-000000000001.jsonl"
touch -d '2 days ago' "$folder/22222222-aaaa-bbbb-cccc-000000000002.jsonl"

sock=/tmp/claude-demo.sock
rm -f "$sock"
export WS_DEMO_DIR="$ticket"
export WS_CLAUDE_CLI="${WS_CLAUDE_CLI-$here/scripts/fake-claude.sh}"
export WS_DEMO_ATTACH="${WS_DEMO_ATTACH-$ticket/backend/app/Http/Requests/LoginRequest.php:$ticket/design.png}"
export FAKE_CLAUDE_LOG="$root/fake-cli"
export CLAUDE_CONFIG_DIR="$config"
GPUI_KIT_DRIVER="socket:$sock" nohup target/debug/claude_demo >/tmp/claude-demo.log 2>&1 &
echo "started pid $!, log /tmp/claude-demo.log, socket $sock"

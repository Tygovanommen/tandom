#!/usr/bin/env bash
# Runs the Claude panel demo against the fake CLI and saves the screenshots in docs/shots/claude-*.png.
# Needs what docs/GPUI_NOTES.md lists for running headless (Xvfb, lavapipe, ImageMagick).
set -euo pipefail
cd "$(dirname "$0")/.."
export DISPLAY="${CLAUDE_DEMO_DISPLAY:-:98}"
sock=/tmp/claude-demo.sock
out=docs/shots
mkdir -p "$out"
input='label:"Ask Claude. Paste or drop files and images here"'
drive() { scripts/drive.py "$sock" "$@" >/dev/null; }
shot() { drive "shot \"Claude demo\" $out/claude-$1.png"; echo "$out/claude-$1.png"; }
start() { [ -S "$sock" ] && drive quit || true; sleep 1; "$@" scripts/run-claude-demo.sh >/dev/null; sleep 4; drive 'wait 1500'; }

start env
shot empty
drive "click $input" 'type Add a login endpoint to the API and a login page that calls it.' 'key enter' 'wait 3800'
shot exchange
drive 'type Now do a long refactor of everything' 'key enter' 'wait 2500' 'type a draft typed while busy' 'key enter' 'wait 300'
shot running
drive 'click id:claude-stop' 'wait 1500'
drive 'click id:claude-new-session' 'type Second draft, not sent' 'click id:claude-new-session' \
  'type Review every API route in the backend and list the ones without tests' 'key enter' 'wait 3800'
shot tabs
drive 'click id:claude-tab-0' 'click id:demo-attach' 'wait 600'
shot attachments
drive 'click id:claude-model' 'wait 400'
shot model-picker
drive 'key escape' 'click id:claude-settings' 'wait 500'
shot settings
drive 'key escape' 'click id:claude-history' 'wait 700'
shot history
drive 'key escape' 'click id:claude-new-session' 'type Please deny this' 'key enter' 'wait 2000' 'type this gives an error' 'key enter' \
  'wait 800' 'type now crash' 'key enter' 'wait 1500' 'type and fail a tool' 'key enter' 'wait 1500'
shot error
start env WS_CLAUDE_CLI=/nonexistent/claude "WS_DEMO_RESTORE=9999-not-in-history=Fix failing tests"
drive "click $input" 'type Hello?' 'key enter' 'wait 1200'
shot error-cli-missing
drive quit || true

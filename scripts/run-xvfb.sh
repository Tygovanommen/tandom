#!/usr/bin/env bash
# Builds the app with the driver feature and runs it on a virtual display (Linux container).
# Usage: scripts/run-xvfb.sh [folder-to-show] [file-to-open]
# Then drive it:  scripts/drive.py /tmp/ws.sock 'wait 1000' 'shot /tmp/shot.png' quit
set -euo pipefail
cd "$(dirname "$0")/.."
export DISPLAY="${DISPLAY:-:99}"
if ! xdpyinfo >/dev/null 2>&1; then
  Xvfb "$DISPLAY" -screen 0 1400x900x24 >/tmp/xvfb.log 2>&1 &
  sleep 1
fi
cargo build -p workspaces --features driver
rm -f /tmp/ws.sock
GPUI_KIT_DRIVER=socket:/tmp/ws.sock GPUI_KIT_DRIVER_SIZE=1280x800 \
  WS_SPIKE_DIR="${1:-$PWD}" WS_SPIKE_FILE="${2:-}" \
  nohup target/debug/workspaces >/tmp/workspaces.log 2>&1 &
echo "started pid $!, log /tmp/workspaces.log, socket /tmp/ws.sock"

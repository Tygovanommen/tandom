#!/usr/bin/env bash
# Builds the app with the driver feature and runs it on a virtual display (Linux container),
# against a projects folder and with its own HOME, so the real app state is never touched.
# Usage: scripts/run-xvfb.sh [projects-dir] [home-dir]     (defaults /tmp/ws-projects, /tmp/ws-home)
# Then drive it:  scripts/drive.py /tmp/ws.sock 'wait 1500' 'shot /tmp/shot.png' quit
set -euo pipefail
cd "$(dirname "$0")/.."
export DISPLAY="${DISPLAY:-:99}"
if ! xdpyinfo >/dev/null 2>&1; then
  Xvfb "$DISPLAY" -screen 0 1440x900x24 >/tmp/xvfb.log 2>&1 &
  sleep 1
fi
cargo build -p workspaces --features driver
projects="${1:-/tmp/ws-projects}"
home="${2:-/tmp/ws-home}"
mkdir -p "$home/.config"
rm -f /tmp/ws.sock
HOME="$home" XDG_CONFIG_HOME="$home/.config" WS_PROJECTS_DIR="$projects" \
  GPUI_KIT_DRIVER=socket:/tmp/ws.sock GPUI_KIT_DRIVER_SIZE="${WS_SIZE:-1440x900}" \
  nohup target/debug/workspaces >/tmp/workspaces.log 2>&1 &
echo "started pid $!, log /tmp/workspaces.log, socket /tmp/ws.sock, state in $home/.config/workspaces-app"

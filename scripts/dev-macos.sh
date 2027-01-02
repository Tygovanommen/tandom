#!/usr/bin/env bash
# Builds the debug version, wraps it in an app and opens that: unlike `cargo run`, it can use the
# microphone (dictation). Ctrl+C quits it. Uses your own settings, as `cargo run` does.
# Usage: scripts/dev-macos.sh
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -p tandom --bin tandom
scripts/bundle-macos.sh "${CARGO_TARGET_DIR:-target}/debug/tandom" dist/dev
app="$PWD/dist/dev/Tandom.app"
trap 'pkill -f "^$app/Contents/MacOS/tandom" || true' EXIT
trap 'exit 130' INT TERM
echo "Tandom (dev) is open. Ctrl+C quits it."
# `open`, not the binary itself: macOS would ask for the microphone in the name of the terminal.
/usr/bin/open -n -W "$app" &
wait $!

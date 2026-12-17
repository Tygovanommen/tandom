#!/usr/bin/env bash
# Creates a small git repo to point the app at when testing by hand or under Xvfb.
# Usage: scripts/make-fixture.sh [target-dir]   (default /tmp/ws-fixture)
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
dir="${1:-/tmp/ws-fixture}"
rm -rf "$dir"
mkdir -p "$dir/backend/app/Services" "$dir/backend/resources/js" "$dir/backend/resources/css"
cd "$dir/backend"
s="$here/crates/app/fixtures/samples"
cp "$s/sample.php" app/Services/TicketFinder.php
cp "$s/sample.ts" resources/js/tickets.ts
cp "$s/sample.js" resources/js/app.js
cp "$s/sample.vue" resources/js/Counter.vue
cp "$s/sample.css" resources/css/app.css
cp "$s/sample.html" resources/index.html
cp "$s/sample.json" composer.json
cp "$s/sample.md" README.md
git init -q -b main
git -c user.name=fixture -c user.email=fixture@example.com add -A
git -c user.name=fixture -c user.email=fixture@example.com commit -q -m "Initial commit"
git checkout -q -b feature/LOGIN-42
echo "// changed" >> resources/js/app.js
echo "notes" > notes.txt
echo "$dir/backend"

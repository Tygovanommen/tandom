#!/usr/bin/env bash
# Wraps the built binary in an ad-hoc signed Tandom.app (no Apple developer certificate needed).
# Usage: scripts/bundle-macos.sh <binary> <out-dir>
set -euo pipefail
bin="$1"; out="$2"
version="$(grep -m1 "^version = " "$(dirname "$0")/../Cargo.toml" | cut -d'"' -f2)"
app="$out/Tandom.app"
rm -rf "$app"; mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/workspaces"
chmod +x "$app/Contents/MacOS/workspaces"
cp "$(dirname "$0")/../crates/app/assets/app-icon/icon.icns" "$app/Contents/Resources/icon.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Tandom</string>
  <key>CFBundleDisplayName</key><string>Tandom</string>
  <key>CFBundleIdentifier</key><string>nl.netonic.workspaces-app</string>
  <key>CFBundleExecutable</key><string>workspaces</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
# Ad-hoc signature over the whole bundle, Info.plist included: macOS's Notification Center only
# lets a bundle with a sealed identity send notifications (see crates/app/src/notifications.rs).
if command -v codesign >/dev/null; then
  codesign --force --sign - "$app"
fi
echo "$app"

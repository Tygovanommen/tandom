#!/usr/bin/env bash
# Wraps the built binary in a signed Tandom.app (no Apple developer certificate needed).
# Signed with the self-signed "Tandom Code Signing" certificate when it is there:
# ~/.config/tandom/codesign.p12 (+ codesign.p12.password), or TANDOM_CODESIGN_P12 (base64) and
# TANDOM_CODESIGN_PASSWORD (for CI). macOS then knows every release as the same app, so the user's
# answers to its permission prompts survive updates. Without it the bundle is signed ad hoc, whose
# identity is the hash of that one build: every update would ask for all permissions again.
# Usage: scripts/bundle-macos.sh <binary> <out-dir>
set -euo pipefail
bin="$1"; out="$2"
version="$(grep -m1 "^version = " "$(dirname "$0")/../Cargo.toml" | cut -d'"' -f2)"
app="$out/Tandom.app"
rm -rf "$app"; mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/tandom"
chmod +x "$app/Contents/MacOS/tandom"
cp "$(dirname "$0")/../crates/app/assets/app-icon/icon.icns" "$app/Contents/Resources/icon.icns"
# Before the signature, which covers it. Settings -> About opens it (crates/core/src/update.rs).
"$(dirname "$0")/third-party-licenses.py" "$app/Contents/Resources/THIRD-PARTY-LICENSES.txt"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Tandom</string>
  <key>CFBundleDisplayName</key><string>Tandom</string>
  <key>CFBundleIdentifier</key><string>io.github.tygovanommen.tandom</string>
  <key>CFBundleExecutable</key><string>tandom</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <!-- The in-app browser opens servers under test, which on dev machines are plain http
       (e.g. Herd/Valet .test sites). This lets the WKWebView load http:// while App Transport
       Security still guards the app's own network calls. -->
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsArbitraryLoadsInWebContent</key><true/>
  </dict>
  <!-- Without this text macOS ends Tandom when it asks for the microphone. -->
  <key>NSMicrophoneUsageDescription</key>
  <string>To write down what you say when you dictate a prompt. The sound stays on this Mac.</string>
  <!-- Tandom uses none of these itself. macOS asks in its name for what the agents and terminal
       commands it started do, such as a search through the whole home folder. -->
  <key>NSAppleMusicUsageDescription</key>
  <string>An agent or command running in Tandom asked for this. Tandom itself does not need it.</string>
  <key>NSPhotoLibraryUsageDescription</key>
  <string>An agent or command running in Tandom asked for this. Tandom itself does not need it.</string>
  <!-- Not "does not need it": a page in the in-app browser can be on another device. -->
  <key>NSLocalNetworkUsageDescription</key>
  <string>An agent, command or web page in Tandom wants to reach a device on your network. Servers on this Mac (localhost) work without this.</string>
</dict>
</plist>
PLIST
# A signature over the whole bundle, Info.plist included: macOS's Notification Center only lets a
# bundle with a sealed identity send notifications (see crates/app/src/notifications.rs).
if command -v codesign >/dev/null; then
  tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
  p12="$HOME/.config/tandom/codesign.p12"
  if [ -n "${TANDOM_CODESIGN_P12:-}" ]; then
    p12="$tmp/codesign.p12"; printf '%s' "$TANDOM_CODESIGN_P12" | base64 -d > "$p12"
    p12_password="${TANDOM_CODESIGN_PASSWORD:-}"
  elif [ -f "$p12" ]; then
    p12_password="$(cat "$p12.password")"
  else
    p12=""
  fi
  if [ -n "$p12" ]; then
    # A keychain of its own for this one signature, so the user's login keychain is not touched.
    keychain="$tmp/tandom-sign.keychain-db"; keychain_password="$(openssl rand -hex 16)"
    trap 'security delete-keychain "$keychain" 2>/dev/null; rm -rf "$tmp"' EXIT
    security create-keychain -p "$keychain_password" "$keychain"
    security set-keychain-settings "$keychain"
    security unlock-keychain -p "$keychain_password" "$keychain"
    security import "$p12" -k "$keychain" -P "$p12_password" -T /usr/bin/codesign >/dev/null
    security set-key-partition-list -S apple-tool:,apple: -k "$keychain_password" "$keychain" >/dev/null
    # codesign of macOS 15 (GitHub's runner) finds the key only in a keychain that is searched. Not
    # on a Mac of someone's own: this changes the user's list.
    if [ "${GITHUB_ACTIONS:-}" = true ]; then
      security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')
    fi
    codesign --force --sign "Tandom Code Signing" --keychain "$keychain" "$app"
    if ! codesign -dr - "$app" 2>&1 | grep -q 'certificate leaf'; then
      echo "Signing with the Tandom certificate failed." >&2
      exit 1
    fi
  else
    echo "No Tandom signing certificate ($p12): signing ad hoc; macOS will ask for permissions again after every update." >&2
    codesign --force --sign - "$app"
  fi
fi
echo "$app"

#!/usr/bin/env bash
# Builds the release app and its disk image: dist/Tandom-macos-arm64.dmg, the name the app's
# updater looks for (crates/core/src/update.rs). Used by CI and for releases made by hand.
# Usage: scripts/build-dmg.sh
set -euo pipefail
cd "$(dirname "$0")/.."

# The compiler writes the paths of the sources into the binary (panic messages). Without these,
# they hold the builder's home folder and user name: /Users/<name>/.cargo/registry/...
# Of several prefixes that match, the last one wins, so the checkout goes after the home folder.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=tandom"
cargo build --release -p tandom --bin tandom

rm -rf build-app dmg dist/Tandom-macos-arm64.dmg
scripts/bundle-macos.sh target/release/tandom build-app
mkdir -p dmg dist
ditto build-app/Tandom.app dmg/Tandom.app
ln -s /Applications dmg/Applications
hdiutil create -volname Tandom -srcfolder dmg -fs HFS+ -format UDZO dist/Tandom-macos-arm64.dmg
rm -rf build-app dmg

if strings -a target/release/tandom | grep -qF "$HOME"; then
  echo "The binary still holds $HOME; check the --remap-path-prefix flags." >&2
  exit 1
fi
echo "dist/Tandom-macos-arm64.dmg"

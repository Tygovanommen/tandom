#!/usr/bin/env bash
# Builds the release app and its disk image: dist/Tandom-macos-arm64.dmg, the name the app's
# updater looks for (crates/core/src/update.rs). Used by CI and for releases made by hand.
# Also writes dist/Tandom-macos-arm64.dmg.sig, without which the updater refuses the dmg. The key
# is TANDOM_SIGNING_KEY (base64, for CI) or the file ~/.config/tandom/release-signing.pk8.
# And dist/Tandom-macos-arm64.dSYM.zip: the function names of this build, which are not in the app
# itself. scripts/symbolicate.py needs them to read a crash report, and another build of the same
# source does not do: publish them with the release.
# Usage: scripts/build-dmg.sh [--build-only]
# --build-only stops after the compiler and needs no key: CI fills its cache with it.
set -euo pipefail
cd "$(dirname "$0")/.."

key_file="$HOME/.config/tandom/release-signing.pk8"
if [ "${1:-}" != --build-only ] && [ -z "${TANDOM_SIGNING_KEY:-}" ] && [ ! -f "$key_file" ]; then
  echo "No release key: set TANDOM_SIGNING_KEY or put the key at $key_file." >&2
  exit 1
fi

# The compiler writes the paths of the sources into the binary (panic messages). Without these,
# they hold the builder's home folder and user name: /Users/<name>/.cargo/registry/...
# Of several prefixes that match, the last one wins, so the checkout goes after the home folder.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=tandom"
# Only here, not in Cargo.toml: they make every release build slower.
export CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed
# The home folder also ends up in the symbols of the libraries in C, and those are published.
export CFLAGS="${CFLAGS:-} -ffile-prefix-map=$HOME=~" CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$HOME=~"
# release_key signs the dmg below. In one build with the app it shares the app's libraries; on its own
# it needs other features of them, and compiles them all again.
cargo build --release -p tandom -p tandom_core --bin tandom --bin release_key
if [ "${1:-}" = --build-only ]; then exit 0; fi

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
symbols=target/release/tandom.dSYM
build_id() { dwarfdump --uuid "$1" | cut -d' ' -f2; }
if [ ! -d "$symbols" ] || [ "$(build_id "$symbols")" != "$(build_id target/release/tandom)" ]; then
  echo "$symbols is not there or is of another build." >&2
  exit 1
fi
if grep -rqaF "$HOME" "$symbols"; then
  echo "$symbols still holds $HOME; check the prefix-map flags." >&2
  exit 1
fi
rm -f dist/Tandom-macos-arm64.dSYM.zip
ditto -c -k --keepParent "$symbols" dist/Tandom-macos-arm64.dSYM.zip

rm -f dist/Tandom-macos-arm64.dmg.sig
if [ -n "${TANDOM_SIGNING_KEY:-}" ]; then
  target/release/release_key sign dist/Tandom-macos-arm64.dmg
else
  target/release/release_key sign "$key_file" dist/Tandom-macos-arm64.dmg
fi

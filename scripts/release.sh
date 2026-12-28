#!/usr/bin/env bash
# Releases a new version: sets it in Cargo.toml, commits, tags v<version> and pushes. CI then
# builds the apps and publishes them as a GitHub release, where the app's updater finds them.
# Usage: scripts/release.sh 0.2.0
set -euo pipefail
cd "$(dirname "$0")/.."

version="${1:-}"
if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Usage: scripts/release.sh <major.minor.patch>   (now: $(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2))" >&2
  exit 1
fi
current="$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)"
if [ "$(printf '%s\n%s\n' "$current" "$version" | sort -V | tail -1)" != "$version" ] || [ "$current" = "$version" ]; then
  echo "$version is not newer than $current." >&2
  exit 1
fi
if [ -n "$(git status --porcelain)" ]; then
  echo "The working tree has changes; commit or stash them first." >&2
  exit 1
fi
branch="$(git rev-parse --abbrev-ref HEAD)"
if [ "$branch" != "main" ]; then
  echo "Release from main (now on $branch)." >&2
  exit 1
fi
if git rev-parse -q --verify "refs/tags/v$version" >/dev/null; then
  echo "Tag v$version already exists." >&2
  exit 1
fi

scripts/check-gpui-fix.py

# Nothing else tests a release: CI does not run while the account is over its Actions limit.
echo "Checking: clippy and the tests..."
cargo clippy --quiet --locked --workspace --all-targets -- -D warnings || { echo "Clippy fails; nothing was released." >&2; exit 1; }
cargo test --quiet --locked --workspace || { echo "Tests fail; nothing was released." >&2; exit 1; }
# Known holes in the libraries (rustsec.org). Unmaintained ones are only listed.
audit=target/tools/bin/cargo-audit
if [ ! -x "$audit" ]; then
  echo "Installing cargo-audit in target/tools (once, a few minutes)..."
  cargo install --quiet cargo-audit --locked --root target/tools || { echo "Could not install cargo-audit; nothing was released." >&2; exit 1; }
fi
"$audit" audit --quiet || { echo "A library has a known hole, or the list could not be read; nothing was released." >&2; exit 1; }
if [ -n "$(git status --porcelain)" ]; then
  echo "Files changed during the checks; nothing was released." >&2
  exit 1
fi

# The first `version = ` is [workspace.package]'s; both crates take theirs from it.
perl -0pi -e "s/^version = \"[^\"]*\"/version = \"$version\"/m" Cargo.toml
if [ "$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)" != "$version" ]; then
  echo "Could not set the version in Cargo.toml." >&2
  git checkout -- Cargo.toml
  exit 1
fi
cargo update --workspace --offline >/dev/null 2>&1 || cargo update --workspace >/dev/null
git add Cargo.toml Cargo.lock
git commit -m "Release v$version"
git tag -a "v$version" -m "Tandom $version"

echo "Created commit and tag v$version."
read -r -p "Push main and v$version to origin now? [y/N] " answer
if [[ "$answer" =~ ^[Yy]$ ]]; then
  git push origin main "v$version"
  echo "Pushed. The release appears at $(gh repo view --json url -q .url 2>/dev/null || echo 'GitHub')/releases when CI is done."
else
  echo "Not pushed. Later: git push origin main v$version"
fi

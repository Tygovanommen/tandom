# Releasing

```bash
scripts/release.sh 1.0.0    # sets the version, commits, tags v1.0.0 and offers to push
```

It runs clippy and all tests first, checks the libraries for known holes with cargo-audit (which it
installs in `target/tools` the first time), and stops when one fails.

Pushing the tag makes CI (`.github/workflows/build.yml`) build the macOS disk image and
publish it as a GitHub release, where the in-app updater finds it. When CI can not run, build
the macOS disk image from the tag yourself and publish it by hand; the updater looks for an asset
named exactly `Tandom-macos-arm64.dmg`:

```bash
git archive v1.0.0 | tar -x -C /tmp/rel && cd /tmp/rel
scripts/build-dmg.sh       # builds dist/Tandom-macos-arm64.dmg, without your home folder in the app
gh release create v1.0.0 dist/Tandom-macos-arm64.dmg dist/Tandom-macos-arm64.dmg.sig \
  dist/Tandom-macos-arm64.dSYM.zip --title "Tandom 1.0.0" --generate-notes
```

Without the `.sig` the app refuses the update.

## Reading a crash report

A release has no function names in it, so a crash report only shows addresses. The names are in the
`dSYM.zip` of that release:

```bash
scripts/symbolicate.py report.txt    # "Copy report", crash.txt or an .ips file of macOS
scripts/symbolicate.py --slow tandom.log    # what the interface was doing when it "stood still"
```

It downloads the symbols of the version in the report, or takes a file as its second argument, and
refuses those of another build.

## The pictures in the README

After a visible change, record `docs/demo.gif` and `docs/screenshot.png` again (macOS, needs Pillow).
It runs the app offscreen on demo projects, with a scripted Claude and a pretend GitHub:

```bash
cargo build -p tandom --features driver && scripts/readme-shots.py
```

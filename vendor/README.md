# Changed copies of GPUI crates

`gpui_platform_apple` and `gpui_platform_macos` are the 0.3.0 releases from crates.io (Apache-2.0),
used through `[patch.crates-io]` in `Cargo.toml`. Two things are different, marked with `Tandom:`.

## Drawing buffers

GPUI asks the window for a drawing buffer (`CAMetalLayer nextDrawable`) on the main thread. When
macOS has none free, that call blocks for up to a second and the whole app stands still. Here a
thread per window asks (`gpui_platform_apple/src/drawable_source.rs`). A frame waits at most 25 ms;
after that it is skipped, and `gpui_platform_macos/src/window.rs` presents it on a later tick.

## Clicks and input methods

GPUI passes every click to macOS's text input (`NSTextInputContext handleEvent:`). macOS then starts the
input method and waits for its answer, for 3 seconds when that does not come, with the app standing still.
Here a click is passed on only when an input method can be busy: while composing, with an input source such
as Japanese, or after a letter was held (the menu with accents). See `MouseDown` in
`gpui_platform_macos/src/window.rs`.

## When this can go

GPUI fixed the drawing buffers itself in https://github.com/zed-industries/gpui/pull/728 (merged 17 December 2026, after
0.3.0). `scripts/check-gpui-fix.py` tells whether the newest gpui-kit uses a later GPUI;
`scripts/release.sh` runs it at every release. When it does:

1. Check that this GPUI release has the fix: `gpui_platform_macos/src/drawable_request.rs`. Look whether it
   still passes every click to the input method; if so, that change has to be made again, or proposed to GPUI.
2. Update `gpui-kit` in `crates/app/Cargo.toml`.
3. Remove `vendor/`, `exclude` and `[patch.crates-io]` in `Cargo.toml`, `scripts/check-gpui-fix.py` and
   its line in `scripts/release.sh`, and the lines about `vendor/` in `docs/GPUI_NOTES.md`.

If the release does not have the fix, copy its crates here and make the change again: cargo does not use
copies of another version, and only warns about an unused patch.

## Tests

The tests of `drawable_source.rs` do not run with `cargo test --workspace`, and the crate's other tests
need fonts that only GPUI's own repository has. Run them in a copy of the crate, with a font at
`../../assets/fonts/lilex/Lilex-Regular.ttf` and `../gpui/test_fonts/GpuiTestColor.ttf` next to it:
`cargo test --lib --features runtime_shaders,test-support,font-kit drawable_source`.

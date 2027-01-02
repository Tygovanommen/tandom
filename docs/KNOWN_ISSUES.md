# Known issues

Bugs we know and leave in for now, with what to do about them.

## Tandom crashes on a file with extremely deeply nested code

- **When**: opening a file nested about 2000 levels deep, such as some generated or minified code. Not in normal code.
- **Why**: gpui-component looks for the parts of a file that can be folded with a function that calls itself for every level. It does so on
  a background thread, which has a small stack on macOS (512 KB), and that overflows. The function is `collect` in
  `extract_fold_ranges_in_rows`, in `src/highlighter/input_adapter.rs`.
- **Seen in**: gpui-component 1.2.0, and gpui-kit's main branch on 2 January 2027.
- **Why it is not fixed here**: that takes a changed copy of the whole package in `vendor/`, 306 files, for something this rare.
- **When it can go**: `scripts/release.sh` looks at every release whether the newest gpui-component has it fixed
  (`scripts/check-gpui-fix.py`), and says so. Then update `gpui-kit` in `crates/app/Cargo.toml` and remove this item and the patch.
- **The fix, if it is needed sooner** or to propose to gpui-kit: [gpui-component-folds.patch](gpui-component-folds.patch), for 1.2.0,
  with a test.

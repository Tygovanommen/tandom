# tandom_whisper

Writes down speech. `src/ffi.rs` is the only code that talks to [whisper.cpp](https://github.com/ggml-org/whisper.cpp), which comes from the
package [whisper-rs-sys](https://crates.io/crates/whisper-rs-sys) and is built with CMake (`brew install cmake`), with the settings in
`.cargo/config.toml`.

The package has a version of its own. Which whisper.cpp is in it is in *Settings → Dictation*, or: `cargo test -p tandom_whisper version -- --nocapture`.

The speech models are not here: the app downloads them. Their addresses and checksums are `SPEECH` and `VOICE` in
`crates/core/src/dictation.rs`.

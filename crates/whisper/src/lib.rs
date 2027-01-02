//! Writes down speech with Whisper, for dictating prompts. macOS only; empty elsewhere.
//!
//! It runs in a process of its own ([`run`]), which Tandom starts when the user begins to talk and stops
//! some time after: the model takes about 800 MB of memory, and an error in its C++ code does not
//! take the app down with it. The sound never leaves the computer.
//!
//! [`cut`] cuts the speech into pieces at pauses, [`hear`] turns a piece into text.

pub mod protocol;

#[cfg(target_os = "macos")]
mod cut;
#[cfg(target_os = "macos")]
mod ffi;
#[cfg(target_os = "macos")]
mod hear;
#[cfg(target_os = "macos")]
mod process;
#[cfg(target_os = "macos")]
pub use process::run;

/// The version of whisper.cpp it is built with, such as "1.8.3".
pub const WHISPER_CPP: &str = env!("WHISPER_CPP_VERSION");

/// Samples per second of the sound it takes: one channel, as `f32`.
pub const RATE: usize = 16_000;

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn the_version_of_whisper_cpp_is_known() {
        println!("whisper.cpp {}", super::WHISPER_CPP);
        assert!(super::WHISPER_CPP.split('.').count() == 3, "{}", super::WHISPER_CPP);
    }
}

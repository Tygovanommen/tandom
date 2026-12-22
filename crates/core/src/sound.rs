//! Short notification sounds, played with what the operating system already has: no audio
//! library. [`play`] returns at once.
//!
//! - macOS: a system sound file (`Glass.aiff` when Claude is done, `Funk.aiff` when it needs the
//!   user), played by the system sound server (`AudioServicesPlaySystemSound`). Not `afplay` or
//!   `NSSound`: on macOS 27 both made the system ask whether *Tandom* may use the microphone.
//! - Linux: `canberra-gtk-play` with a sound-theme id, else `paplay` with a freedesktop sound
//!   file. Often neither is installed; then nothing is heard.
//!
//! Only the choice of command ([`command_for`]) is unit tested; nothing here was listened to.

use std::process::Stdio;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// Claude finished a turn.
    Done,
    /// Claude needs the user: a tool was not allowed.
    Question,
}

/// The operating systems [`command_for`] knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    MacOs,
    Linux,
}

impl Os {
    /// The system this program was built for; anything that is not macOS counts as Linux.
    pub fn current() -> Os {
        if cfg!(target_os = "macos") { Os::MacOs } else { Os::Linux }
    }
}

/// A program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayCommand {
    pub program: &'static str,
    pub args: Vec<&'static str>,
}

/// The commands that play `sound` on `os`, in the order to try them: the first one that can be
/// started wins.
pub fn command_for(os: Os, sound: Sound) -> Vec<PlayCommand> {
    let command = |program: &'static str, args: &[&'static str]| PlayCommand { program, args: args.to_vec() };
    match (os, sound) {
        // Played by the system sound server instead: see [`system_sound_file`].
        (Os::MacOs, _) => Vec::new(),
        (Os::Linux, Sound::Done) => vec![
            command("canberra-gtk-play", &["-i", "complete"]),
            command("paplay", &["/usr/share/sounds/freedesktop/stereo/complete.oga"]),
        ],
        (Os::Linux, Sound::Question) => vec![
            command("canberra-gtk-play", &["-i", "dialog-question"]),
            command("paplay", &["/usr/share/sounds/freedesktop/stereo/dialog-information.oga"]),
        ],
    }
}

/// Plays `sound` in the background and returns at once. Never panics; when no player can be
/// started nothing happens. Silent in unit tests and in a build that a script drives
/// (`GPUI_KIT_DRIVER`): an agent testing Tandom would chime at the user all the time.
pub fn play(sound: Sound) {
    if cfg!(test) || std::env::var_os("GPUI_KIT_DRIVER").is_some() {
        return;
    }
    if Os::current() == Os::MacOs {
        play_system_sound(sound);
        return;
    }
    let commands = command_for(Os::current(), sound);
    // A thread, so that finding and starting the program (and reaping it) never holds up the UI.
    let _ = std::thread::Builder::new().name("sound".into()).spawn(move || {
        for candidate in commands {
            let started = crate::env::command(candidate.program)
                .args(&candidate.args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            if let Ok(mut child) = started {
                // Wait so that no zombie process is left behind; a failed player is not retried.
                let _ = child.wait();
                return;
            }
        }
    });
}

/// The macOS system sound file for `sound`.
pub fn system_sound_file(sound: Sound) -> &'static str {
    match sound {
        Sound::Done => "/System/Library/Sounds/Glass.aiff",
        Sound::Question => "/System/Library/Sounds/Funk.aiff",
    }
}

/// Hands the sound to the system sound server, which plays it in its own process. Anything that
/// opens audio in ours (`afplay`, `NSSound`) made macOS ask whether Tandom may use the microphone.
#[cfg(target_os = "macos")]
fn play_system_sound(sound: Sound) {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        fn AudioServicesCreateSystemSoundID(url: *const c_void, out: *mut u32) -> i32;
        fn AudioServicesPlaySystemSound(id: u32);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(alloc: *const c_void, buf: *const u8, len: isize, is_dir: u8) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }
    // One registered id per sound for the life of the app (registering again would leak one each time).
    static IDS: [OnceLock<Option<u32>>; 2] = [OnceLock::new(), OnceLock::new()];
    let slot = match sound {
        Sound::Done => &IDS[0],
        Sound::Question => &IDS[1],
    };
    let id = slot.get_or_init(|| {
        let path = system_sound_file(sound).as_bytes();
        // SAFETY: plain C calls; the URL is released after the id is made, the id keeps the file.
        unsafe {
            let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), path.as_ptr(), path.len() as isize, 0);
            if url.is_null() {
                return None;
            }
            let mut id = 0u32;
            let status = AudioServicesCreateSystemSoundID(url, &mut id);
            CFRelease(url);
            (status == 0).then_some(id)
        }
    });
    if let Some(id) = *id {
        // SAFETY: `id` came from AudioServicesCreateSystemSoundID; the call returns at once.
        unsafe { AudioServicesPlaySystemSound(id) }
    }
}

#[cfg(not(target_os = "macos"))]
fn play_system_sound(_sound: Sound) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_system_sound_files() {
        assert!(command_for(Os::MacOs, Sound::Done).is_empty(), "no afplay: it made macOS ask for the microphone");
        assert_eq!(system_sound_file(Sound::Done), "/System/Library/Sounds/Glass.aiff");
        assert_eq!(system_sound_file(Sound::Question), "/System/Library/Sounds/Funk.aiff");
    }

    #[test]
    fn linux_tries_canberra_then_paplay() {
        for sound in [Sound::Done, Sound::Question] {
            let programs: Vec<_> = command_for(Os::Linux, sound).iter().map(|c| c.program).collect();
            assert_eq!(programs, ["canberra-gtk-play", "paplay"]);
        }
        assert_eq!(command_for(Os::Linux, Sound::Done)[0].args, ["-i", "complete"]);
        assert_ne!(command_for(Os::Linux, Sound::Done), command_for(Os::Linux, Sound::Question));
    }
}

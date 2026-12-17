//! Short notification sounds, played with what the operating system already has: no audio
//! library. [`play`] starts a small program and returns at once.
//!
//! - macOS: `afplay` with a system sound file (`Glass.aiff` when Claude is done, `Funk.aiff`
//!   when it needs the user).
//! - Windows: PowerShell playing a system sound (`Asterisk` / `Question`), with no window.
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
    Windows,
    Linux,
}

impl Os {
    /// The system this program was built for; anything that is not macOS or Windows counts as
    /// Linux.
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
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
        (Os::MacOs, Sound::Done) => vec![command("afplay", &["/System/Library/Sounds/Glass.aiff"])],
        (Os::MacOs, Sound::Question) => vec![command("afplay", &["/System/Library/Sounds/Funk.aiff"])],
        (Os::Windows, sound) => {
            // Play() returns before the sound is over, hence the short sleep.
            let script = match sound {
                Sound::Done => "[System.Media.SystemSounds]::Asterisk.Play(); Start-Sleep -Milliseconds 1500",
                Sound::Question => "[System.Media.SystemSounds]::Question.Play(); Start-Sleep -Milliseconds 1500",
            };
            vec![command(
                "powershell",
                &["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script],
            )]
        }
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
/// started nothing happens.
pub fn play(sound: Sound) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_plays_system_sound_files() {
        let done = command_for(Os::MacOs, Sound::Done);
        assert_eq!(done, [PlayCommand { program: "afplay", args: vec!["/System/Library/Sounds/Glass.aiff"] }]);
        let question = command_for(Os::MacOs, Sound::Question);
        assert_eq!(question[0].args, ["/System/Library/Sounds/Funk.aiff"]);
    }

    #[test]
    fn windows_uses_a_hidden_powershell() {
        for (sound, name) in [(Sound::Done, "Asterisk"), (Sound::Question, "Question")] {
            let commands = command_for(Os::Windows, sound);
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].program, "powershell");
            assert_eq!(commands[0].args[..5], ["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command"]);
            assert!(commands[0].args[5].starts_with(&format!("[System.Media.SystemSounds]::{name}.Play()")));
        }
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

    #[test]
    fn playing_never_panics() {
        // No player is installed on the build machine; this only has to return.
        play(Sound::Done);
        play(Sound::Question);
    }
}

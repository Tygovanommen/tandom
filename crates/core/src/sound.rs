//! Short notification sounds, played with what the operating system already has: no audio
//! library. [`play`] returns at once.
//!
//! - macOS: a system sound file (`Glass.aiff` when Claude is done, `Funk.aiff` when it needs the
//!   user, unless the user chose another from [`choices`]), played by the system sound server (`AudioServicesPlaySystemSound`). Not `afplay` or
//!   `NSSound`: on macOS 27 both made the system ask whether *Tandom* may use the microphone.
//! - Linux: `canberra-gtk-play` with a sound-theme id, else `paplay` with a freedesktop sound
//!   file. Often neither is installed; then nothing is heard.
//!
//! Only the choice of command ([`command_for`]) and of file is unit tested; nothing here was listened to.

use std::path::{Path, PathBuf};
use std::process::Stdio;

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// Claude finished a turn.
    Done,
    /// Claude needs the user: a tool was not allowed.
    Question,
}

impl Sound {
    /// The macOS sound played until the user chooses another.
    pub fn default_name(self) -> &'static str {
        match self {
            Sound::Done => "Glass",
            Sound::Question => "Funk",
        }
    }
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

/// Plays `sound` (on macOS the file called `chosen`, if any) in the background and returns at once. Never panics; when no player can be
/// started nothing happens. Silent in unit tests and in a build that a script drives
/// (`GPUI_KIT_DRIVER`): an agent testing Tandom would chime at the user all the time.
pub fn play(sound: Sound, chosen: Option<&str>) {
    if cfg!(test) || std::env::var_os("GPUI_KIT_DRIVER").is_some() {
        return;
    }
    if Os::current() == Os::MacOs {
        play_system_sound(sound, chosen);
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

/// The sounds that come with macOS.
const SYSTEM_DIR: &str = "/System/Library/Sounds";
/// What the system sound server plays.
const EXTENSIONS: [&str; 4] = ["aiff", "aif", "wav", "caf"];

/// The names of the sounds to choose from, each list sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SoundChoices {
    /// The ones that come with macOS.
    pub system: Vec<String>,
    /// The user's own, from `~/Library/Sounds`, without names macOS has too.
    pub own: Vec<String>,
}

fn own_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join("Library/Sounds")
}

/// The folder the user's own sounds go in, made when it is not there yet.
pub fn make_own_dir() -> std::io::Result<PathBuf> {
    let dir = own_dir();
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The sounds to choose from; `None` on Linux, where the desktop's sound theme decides.
pub fn choices() -> Option<SoundChoices> {
    (Os::current() == Os::MacOs).then(|| choices_in(Path::new(SYSTEM_DIR), &own_dir()))
}

fn choices_in(system: &Path, own: &Path) -> SoundChoices {
    let system = names_in(system);
    let own = names_in(own).into_iter().filter(|name| !system.contains(name)).collect();
    SoundChoices { system, own }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str())) && path.is_file())
        .filter_map(|path| Some(path.file_stem()?.to_str()?.to_string()))
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    names
}

/// The file of the sound called `name`. The name comes from the state file, so one that is not a
/// plain file name finds nothing.
fn file_named(name: &str, dirs: &[&Path]) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let extensions = EXTENSIONS.iter().flat_map(|e| [e.to_string(), e.to_uppercase()]);
    dirs.iter()
        .flat_map(|dir| extensions.clone().map(move |extension| dir.join(format!("{name}.{extension}"))))
        .find(|path| path.is_file())
}

fn chosen_file(chosen: Option<&str>) -> Option<PathBuf> {
    file_named(chosen?, &[Path::new(SYSTEM_DIR), &own_dir()])
}

/// The name of the sound that plays for `sound`: `chosen`, or the default when its file is gone.
pub fn name_in_use(sound: Sound, chosen: Option<&str>) -> String {
    match chosen {
        Some(name) if chosen_file(chosen).is_some() => name.to_string(),
        _ => sound.default_name().to_string(),
    }
}

/// The macOS system sound file for `sound` when the user chose none.
pub fn system_sound_file(sound: Sound) -> PathBuf {
    Path::new(SYSTEM_DIR).join(format!("{}.aiff", sound.default_name()))
}

/// Hands the sound to the system sound server, which plays it in its own process. Anything that
/// opens audio in ours (`afplay`, `NSSound`) made macOS ask whether Tandom may use the microphone.
/// A chosen file that is gone or cannot be played gives the default sound.
#[cfg(target_os = "macos")]
fn play_system_sound(sound: Sound, chosen: Option<&str>) {
    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        fn AudioServicesPlaySystemSound(id: u32);
    }
    let id = chosen_file(chosen).and_then(|file| sound_id(&file)).or_else(|| sound_id(&system_sound_file(sound)));
    if let Some(id) = id {
        // SAFETY: `id` came from AudioServicesCreateSystemSoundID; the call returns at once.
        unsafe { AudioServicesPlaySystemSound(id) }
    }
}

/// The sound server's id for `file`. One per file for the life of the app (registering again
/// would leak one each time).
#[cfg(target_os = "macos")]
fn sound_id(file: &Path) -> Option<u32> {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::os::unix::ffi::OsStrExt as _;
    use std::sync::{LazyLock, Mutex, PoisonError};
    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        fn AudioServicesCreateSystemSoundID(url: *const c_void, out: *mut u32) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(alloc: *const c_void, buf: *const u8, len: isize, is_dir: u8) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }
    static IDS: LazyLock<Mutex<HashMap<PathBuf, u32>>> = LazyLock::new(Default::default);
    let mut ids = IDS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(id) = ids.get(file) {
        return Some(*id);
    }
    let path = file.as_os_str().as_bytes();
    // SAFETY: plain C calls; the URL is released after the id is made, the id keeps the file.
    let id = unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), path.as_ptr(), path.len() as isize, 0);
        if url.is_null() {
            return None;
        }
        let mut id = 0u32;
        let status = AudioServicesCreateSystemSoundID(url, &mut id);
        CFRelease(url);
        (status == 0).then_some(id)?
    };
    ids.insert(file.to_path_buf(), id);
    Some(id)
}

#[cfg(not(target_os = "macos"))]
fn play_system_sound(_sound: Sound, _chosen: Option<&str>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_system_sound_files() {
        assert!(command_for(Os::MacOs, Sound::Done).is_empty(), "no afplay: it made macOS ask for the microphone");
        assert_eq!(system_sound_file(Sound::Done), Path::new("/System/Library/Sounds/Glass.aiff"));
        assert_eq!(system_sound_file(Sound::Question), Path::new("/System/Library/Sounds/Funk.aiff"));
    }

    #[test]
    fn lists_and_finds_sounds() {
        let root = tempfile::tempdir().unwrap();
        let (system, own) = (root.path().join("system"), root.path().join("own"));
        for dir in [&system, &own] {
            std::fs::create_dir(dir).unwrap();
        }
        for file in ["Tink.aiff", "Glass.aiff"] {
            std::fs::write(system.join(file), "").unwrap();
        }
        for file in ["Glass.wav", "chime.wav", "LOUD.WAV", "notes.txt", ".hidden.wav"] {
            std::fs::write(own.join(file), "").unwrap();
        }
        let choices = choices_in(&system, &own);
        assert_eq!(choices.system, ["Glass", "Tink"]);
        assert_eq!(choices.own, ["chime", "LOUD"]);
        assert_eq!(choices_in(&system, &root.path().join("none")).own, Vec::<String>::new());

        let dirs = [system.as_path(), own.as_path()];
        assert_eq!(file_named("Glass", &dirs), Some(system.join("Glass.aiff")));
        assert_eq!(file_named("chime", &dirs), Some(own.join("chime.wav")));
        assert!(file_named("LOUD", &dirs).is_some());
        for missing in ["gone", "", "../own/chime"] {
            assert_eq!(file_named(missing, &dirs), None);
        }
        assert_eq!(name_in_use(Sound::Done, Some("no such sound")), "Glass");
        assert_eq!(name_in_use(Sound::Question, None), "Funk");
    }

    /// Only registers them, which makes no sound.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_sound_server_takes_every_system_sound() {
        let names = names_in(Path::new(SYSTEM_DIR));
        assert!(names.contains(&"Glass".to_string()) && names.contains(&"Funk".to_string()));
        for name in names {
            let file = chosen_file(Some(&name)).unwrap();
            let id = sound_id(&file);
            assert!(id.is_some(), "{name}");
            assert_eq!(sound_id(&file), id, "registered once");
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
}

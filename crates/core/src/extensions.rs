//! The extensions for the in-app browser that Settings → Extensions offers: the catalog, and the
//! files of the installed ones (`<config dir>/tandom/extensions/<id>/<version>.zip`). Only what
//! the user installs there is used, never an extension of another browser on the computer.
//!
//! To add one: an entry in [`CATALOG`] and its icon in `crates/app/assets/extensions/`. The
//! version is pinned with its checksum, so what runs is what was tried in WebKit; raise both to
//! offer an update. Take the Firefox build: the extensions' pages say they run in Firefox, and
//! WebKit lacks parts of Chrome's API (`chrome.scripting.ExecutionWorld`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::env;
use crate::update::{first_line, run};

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub struct Extension {
    /// Names its folder, and its storage in WebKit: never change it.
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    /// An asset of the app.
    pub icon: &'static str,
    /// One line, for the list.
    pub summary: &'static str,
    /// Paragraphs, for its own page.
    pub about: &'static [&'static str],
    pub good_to_know: &'static [&'static str],
    pub keywords: &'static [&'static str],
    pub website: &'static str,
    pub source: &'static str,
    pub version: &'static str,
    /// The release's ZIP.
    pub url: &'static str,
    pub sha256: &'static str,
    pub megabytes: u32,
    /// It fills in passwords: agents are kept off a page where it may have.
    pub fills_logins: bool,
}

pub const CATALOG: &[Extension] = &[Extension {
    id: "bitwarden",
    name: "Bitwarden",
    vendor: "Bitwarden Inc.",
    icon: "extensions/bitwarden.png",
    summary: "Password manager. Fills in your logins on the sites you open in Tandom.",
    about: &[
        "Log in to your vault from the Bitwarden icon next to the address bar, and fill in the login of the site you're on. The number on the icon is how many logins you have for it.",
        "This is Bitwarden's own open source extension, downloaded from its releases on GitHub.",
    ],
    good_to_know: &[
        "Agents can't use a page while you log in with Bitwarden. Once you're logged in, they can use the site as you.",
        "Unlocking with Touch ID and opening Bitwarden in its own window don't work here.",
        "Removing it logs you out and deletes its copy of your vault from this Mac. Your Bitwarden account isn't touched.",
    ],
    keywords: &["password manager", "passwords", "vault", "autofill", "login"],
    website: "https://bitwarden.com",
    source: "https://github.com/bitwarden/clients",
    version: "2026.11.2",
    url: "https://github.com/bitwarden/clients/releases/download/browser-v2026.11.2/oss-dist-firefox-2026.11.2.zip",
    sha256: "fc4700f25796fbb08f93a64e2ed6a307453f60970e83d9de3d7a0f5242192d2b",
    megabytes: 27,
    fills_logins: true,
}];

/// An installed extension's file and version.
#[derive(Debug, PartialEq)]
pub struct Installed {
    pub file: PathBuf,
    pub version: String,
    pub enabled: bool,
    /// It has run before, so it has set itself up.
    pub started: bool,
}

impl Extension {
    /// Whether the (lower-case) search text is in its name, its maker or what it is for.
    pub fn matches(&self, query: &str) -> bool {
        [self.name, self.vendor, self.summary].iter().chain(self.keywords).any(|text| text.to_lowercase().contains(query))
    }

    fn dir(&self) -> PathBuf {
        dirs::config_dir().unwrap_or_default().join("tandom").join("extensions").join(self.id)
    }

    /// What is installed; an older version than the catalog's still counts.
    pub fn installed(&self) -> Option<Installed> {
        installed_in(&self.dir())
    }

    /// *blocking* (downloads it). Keeps the download only when its checksum is the catalog's.
    pub fn install(&self) -> Result<PathBuf, String> {
        let curl = env::find("curl").ok_or("curl is not installed.")?;
        let dir = self.dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let part = dir.join("download.part");
        let args = ["-fsSL", "--proto", "=https", "--proto-redir", "=https", "-A", "Tandom", "-o"].map(OsStr::new);
        let (ok, _, err) = run(&curl, args.into_iter().chain([part.as_os_str(), OsStr::new(self.url)]), DOWNLOAD_TIMEOUT);
        let done = if ok { self.keep(&part, &dir) } else { Err(format!("Could not download {}: {}", self.name, first_line(&err))) };
        let _ = std::fs::remove_file(&part);
        done
    }

    fn keep(&self, part: &Path, dir: &Path) -> Result<PathBuf, String> {
        let data = std::fs::read(part).map_err(|e| format!("Could not read the download: {e}"))?;
        if sha256(&data) != self.sha256 {
            return Err(format!("The download is not the release of {} that Tandom expects, so it is not installed.", self.name));
        }
        // the version it replaces
        while let Some(old) = installed_in(dir) {
            std::fs::remove_file(&old.file).map_err(|e| format!("Could not delete {}: {e}", old.file.display()))?;
        }
        let file = dir.join(format!("{}.zip", self.version));
        std::fs::rename(part, &file).map_err(|e| format!("Could not save {}: {e}", file.display()))?;
        Ok(file)
    }

    /// Turned off, it stays installed but does not run.
    pub fn set_enabled(&self, on: bool) -> Result<(), String> {
        let mark = self.dir().join(DISABLED);
        let done = if on && mark.exists() {
            std::fs::remove_file(&mark)
        } else if on {
            Ok(())
        } else {
            std::fs::write(&mark, "")
        };
        done.map_err(|e| format!("Could not save that: {e}"))
    }

    /// Notes that it has run.
    pub fn set_started(&self) -> Result<(), String> {
        std::fs::write(self.dir().join(STARTED), "").map_err(|e| format!("Could not save that: {e}"))
    }

    /// Deletes its files (what it stored is WebKit's to delete).
    pub fn remove(&self) -> Result<(), String> {
        let dir = self.dir();
        match std::fs::remove_dir_all(&dir) {
            Err(e) if dir.exists() => Err(format!("Could not delete {}: {e}", dir.display())),
            _ => Ok(()),
        }
    }
}

/// The file that says an extension is turned off.
const DISABLED: &str = "disabled";
/// The file that says an extension has run.
const STARTED: &str = "started";

fn installed_in(dir: &Path) -> Option<Installed> {
    let file = std::fs::read_dir(dir).ok()?.filter_map(Result::ok).map(|e| e.path()).find(|path| path.extension().is_some_and(|ext| ext == "zip"))?;
    let version = file.file_stem()?.to_str()?.to_string();
    Some(Installed { file, version, enabled: !dir.join(DISABLED).exists(), started: dir.join(STARTED).exists() })
}

fn sha256(data: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, data).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_is_complete() {
        for (ix, extension) in CATALOG.iter().enumerate() {
            assert!(CATALOG[..ix].iter().all(|other| other.id != extension.id), "{} is there twice", extension.id);
            assert_eq!(extension.sha256.len(), 64, "{}", extension.id);
            assert!(extension.url.starts_with("https://") && extension.url.contains(extension.version), "{}", extension.id);
        }
    }

    #[test]
    fn search_looks_at_name_maker_and_purpose() {
        let bitwarden = &CATALOG[0];
        assert!(["bitw", "inc.", "password", "vault"].iter().all(|query| bitwarden.matches(query)));
        assert!(!bitwarden.matches("dark mode"));
    }

    #[test]
    fn only_the_expected_download_is_kept() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let dir = std::env::temp_dir().join(format!("tandom-extensions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("download.part");
        std::fs::write(&part, "abc").unwrap();
        assert!(CATALOG[0].keep(&part, &dir).is_err());
        assert_eq!(installed_in(&dir), None);

        // an update replaces the older version
        std::fs::write(dir.join("1.0.zip"), "old").unwrap();
        let sum: &'static str = Box::leak(sha256(b"abc").into_boxed_str());
        let file = Extension { sha256: sum, version: "2.0", ..CATALOG_ENTRY }.keep(&part, &dir).unwrap();
        assert_eq!(installed_in(&dir), Some(Installed { file, version: "2.0".into(), enabled: true, started: false }));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::write(dir.join(DISABLED), "").unwrap();
        std::fs::write(dir.join(STARTED), "").unwrap();
        let now = installed_in(&dir).unwrap();
        assert!(!now.enabled && now.started);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const CATALOG_ENTRY: Extension = Extension {
        id: "test", name: "Test", vendor: "", icon: "", summary: "", about: &[], good_to_know: &[], keywords: &[], website: "", source: "",
        version: "1.0", url: "", sha256: "", megabytes: 1, fills_logins: false,
    };
}

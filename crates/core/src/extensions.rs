//! The extensions for the in-app browser that Settings → Extensions offers: the catalog, and the
//! files of the installed ones (`<config dir>/tandom/extensions/<id>/<version>.zip`). Only what
//! the user installs there is used, never an extension of another browser on the computer.
//!
//! They come from Mozilla's add-on site: the extensions' pages say they run in Firefox, and WebKit
//! lacks parts of Chrome's API (`chrome.scripting.ExecutionWorld`). The catalog has the version
//! that was tried by hand, with its checksum. Newer ones are found there ([`Extension::latest`]),
//! tried out by the app (`extensions::stage`), and wait in `<id>/next` until the next start.
//!
//! To add one: an entry in [`CATALOG`] and its icon in `crates/app/assets/extensions/`. Its version
//! only has to be raised when a newer one needs a change here.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::env;
use crate::update::{first_line, run, CURRENT};

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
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
    /// `None` when it is not open source.
    pub source: Option<&'static str>,
    /// Its name in the address of its page on addons.mozilla.org.
    pub store: &'static str,
    /// The version tried by hand: what is installed first, and compared with.
    pub version: &'static str,
    /// Its file (an `.xpi` is a ZIP).
    pub url: &'static str,
    pub sha256: &'static str,
    pub megabytes: u32,
    /// It fills in passwords: agents are kept off a page where it may have.
    pub fills_logins: bool,
}

pub const CATALOG: &[Extension] = &[BITWARDEN, ONE_PASSWORD, PROTON_PASS];

const BITWARDEN: Extension = Extension {
    id: "bitwarden",
    name: "Bitwarden",
    vendor: "Bitwarden Inc.",
    icon: "extensions/bitwarden.png",
    summary: "Password manager. Fills in your logins on the sites you open in Tandom.",
    about: &[
        "Log in to your vault from the Bitwarden icon next to the address bar, and fill in the login of the site you're on. The number on the icon is how many logins you have for it.",
        "This is Bitwarden's own extension for Firefox, downloaded from Mozilla's add-on site.",
    ],
    good_to_know: &[
        "Agents can't use a page while you log in with Bitwarden. Once you're logged in, they can use the site as you.",
        "Unlocking with Touch ID and opening Bitwarden in its own window don't work here.",
        "Removing it logs you out and deletes its copy of your vault from this Mac. Your Bitwarden account isn't touched.",
    ],
    keywords: &["password manager", "passwords", "vault", "autofill", "login"],
    website: "https://bitwarden.com",
    source: Some("https://github.com/bitwarden/clients"),
    store: "bitwarden-password-manager",
    version: "2026.11.2",
    url: "https://addons.mozilla.org/firefox/downloads/file/5423211/bitwarden_password_manager-2026.11.2.xpi",
    sha256: "c14295d6e4f72220ad9123eb4ea79e081292c8573b7cb35aaa08febdbb843448",
    megabytes: 29,
    fills_logins: true,
};

const ONE_PASSWORD: Extension = Extension {
    id: "1password",
    name: "1Password",
    vendor: "AgileBits Inc.",
    icon: "extensions/1password.png",
    summary: "Password manager. Fills in your 1Password logins on the sites you open in Tandom.",
    about: &[
        "Click the 1Password icon next to the address bar to sign in to your account, and to fill in the login of the site you're on.",
        "This is 1Password's own extension for Firefox, downloaded from Mozilla's add-on site. It is not open source.",
    ],
    good_to_know: &[
        "Agents can't use a page while you log in with 1Password, or 1Password's own pages. Once you're logged in, they can use the site as you.",
        "It doesn't connect to the 1Password app on this Mac, so you sign in here separately and can't unlock with Touch ID.",
        "Removing it signs you out and deletes its copy of your vaults from this Mac. Your 1Password account isn't touched.",
    ],
    keywords: &["password manager", "passwords", "vault", "autofill", "login", "one password", "agilebits"],
    website: "https://1password.com",
    source: None,
    store: "1password-x-password-manager",
    version: "8.12.50.20",
    url: "https://addons.mozilla.org/firefox/downloads/file/5408630/1password_x_password_manager-8.12.50.20.xpi",
    sha256: "a080d672b921509edcfa99320dc7607125d73d2c03c8ed627295f29df28d498d",
    megabytes: 19,
    fills_logins: true,
};

const PROTON_PASS: Extension = Extension {
    id: "proton-pass",
    name: "Proton Pass",
    vendor: "Proton AG",
    icon: "extensions/proton-pass.png",
    summary: "Password manager. Fills in your Proton Pass logins on the sites you open in Tandom.",
    about: &[
        "Click the Proton Pass icon next to the address bar to sign in with your Proton account, and to fill in the login of the site you're on.",
        "This is Proton's own open source extension for Firefox, downloaded from Mozilla's add-on site.",
    ],
    good_to_know: &[
        "Agents can't use a page while you log in with Proton Pass, or Proton Pass's own pages. Once you're logged in, they can use the site as you.",
        "It doesn't connect to the Proton Pass app on this Mac, so you can't unlock with Touch ID.",
        "Removing it signs you out and deletes its copy of your vaults from this Mac. Your Proton account isn't touched.",
    ],
    keywords: &["password manager", "passwords", "vault", "autofill", "login"],
    website: "https://proton.me/pass",
    source: Some("https://github.com/ProtonMail/WebClients"),
    store: "proton-pass",
    version: "1.46.0",
    url: "https://addons.mozilla.org/firefox/downloads/file/5426167/proton_pass-1.46.0.xpi",
    sha256: "7fa431629d8ca37227179f692ec9f9208943ae1eace29ca90f1075d8f0aeb409",
    megabytes: 14,
    fills_logins: true,
};

/// An installed extension's file and version.
#[derive(Debug, PartialEq)]
pub struct Installed {
    pub file: PathBuf,
    pub version: String,
    pub enabled: bool,
    /// It has run before, so it has set itself up.
    pub started: bool,
    /// The newer version that is ready to be used.
    pub update: Option<String>,
}

/// A version of an extension that can be downloaded.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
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

    /// The version in the catalog.
    pub fn tried(&self) -> Release {
        Release { version: self.version.into(), url: self.url.into(), sha256: self.sha256.into() }
    }

    /// *blocking* (one request). The newest version in the store.
    pub fn latest(&self) -> Result<Release, String> {
        let curl = env::find("curl").ok_or("curl is not installed.")?;
        let url = format!("https://addons.mozilla.org/api/v5/addons/addon/{}/", self.store);
        let (ok, out, err) = run(&curl, ["-fsSL", "--proto", "=https", "--proto-redir", "=https", "-A", "Tandom", &url], CHECK_TIMEOUT);
        if !ok {
            return Err(format!("Could not look for updates of {}: {}", self.name, first_line(&err)));
        }
        parse_release(&out).ok_or_else(|| format!("Could not read the versions of {}.", self.name))
    }

    /// Whether `release` is an update to try: newer than what is installed or waiting, and not
    /// turned down before by this version of Tandom.
    pub fn wants(&self, release: &Release) -> bool {
        let Some(installed) = self.installed() else { return false };
        let skipped = std::fs::read_to_string(self.dir().join(SKIPPED)).unwrap_or_default();
        is_newer(&release.version, installed.update.as_ref().unwrap_or(&installed.version)) && skipped != skip_mark(release)
    }

    /// *blocking*. Downloads a version to try it out; fails when its checksum is another.
    pub fn download(&self, release: &Release) -> Result<PathBuf, String> {
        let curl = env::find("curl").ok_or("curl is not installed.")?;
        let dir = self.dir().join(TRIAL);
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let file = dir.join(format!("{}.zip", release.version));
        let args = ["-fsSL", "--proto", "=https", "--proto-redir", "=https", "-A", "Tandom", "-o"].map(OsStr::new);
        let (ok, _, err) = run(&curl, args.into_iter().chain([file.as_os_str(), OsStr::new(&release.url)]), DOWNLOAD_TIMEOUT);
        let done = if ok { self.check(&file, release) } else { Err(format!("Could not download {}: {}", self.name, first_line(&err))) };
        if done.is_err() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        done.map(|()| file)
    }

    fn check(&self, file: &Path, release: &Release) -> Result<(), String> {
        let data = std::fs::read(file).map_err(|e| format!("Could not read the download: {e}"))?;
        if sha256(&data) != release.sha256 {
            return Err(format!("The download is not the release of {} that Tandom expects, so it is not installed.", self.name));
        }
        Ok(())
    }

    /// Uses a download from now on.
    pub fn keep(&self, download: &Path) -> Result<(), String> {
        keep_in(&self.dir(), download)
    }

    /// Lets a download that works wait for [`Self::use_update`].
    pub fn stage(&self, download: &Path) -> Result<(), String> {
        keep_in(&self.dir().join(NEXT), download)
    }

    /// Turns down a version that does not work: it is not tried again.
    pub fn skip(&self, release: &Release) {
        let _ = std::fs::remove_dir_all(self.dir().join(TRIAL));
        let _ = std::fs::write(self.dir().join(SKIPPED), skip_mark(release));
    }

    /// Replaces the installed version with the update that waits, if there is one.
    pub fn use_update(&self) -> Result<(), String> {
        match zip_in(&self.dir().join(NEXT)) {
            Some(file) if self.installed().is_some() => self.keep(&file),
            _ => Ok(()),
        }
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

/// The version that was turned down, and by which Tandom (a newer one may run it).
const SKIPPED: &str = "skipped";
/// The folder of the download that is tried out.
const TRIAL: &str = "trial";
/// The folder of the update that waits.
const NEXT: &str = "next";

fn skip_mark(release: &Release) -> String {
    format!("{} {CURRENT}", release.version)
}

fn zip_in(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.filter_map(Result::ok).map(|e| e.path()).find(|path| path.extension().is_some_and(|ext| ext == "zip"))
}

fn version_of(file: &Path) -> Option<String> {
    Some(file.file_stem()?.to_str()?.to_string())
}

fn installed_in(dir: &Path) -> Option<Installed> {
    let file = zip_in(dir)?;
    let version = version_of(&file)?;
    let update = zip_in(&dir.join(NEXT)).and_then(|file| version_of(&file));
    Some(Installed { file, version, enabled: !dir.join(DISABLED).exists(), started: dir.join(STARTED).exists(), update })
}

/// Moves `download` into `dir`, instead of the version there.
fn keep_in(dir: &Path, download: &Path) -> Result<(), String> {
    let name = download.file_name().ok_or("The download has no name.")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let file = dir.join(name);
    std::fs::rename(download, &file).map_err(|e| format!("Could not save {}: {e}", file.display()))?;
    for old in std::fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok).map(|e| e.path()) {
        if old != file && old.extension().is_some_and(|ext| ext == "zip") {
            std::fs::remove_file(&old).map_err(|e| format!("Could not delete {}: {e}", old.display()))?;
        }
    }
    Ok(())
}

/// The store's answer. Its version names a file, and only the store's own files are taken.
fn parse_release(json: &str) -> Option<Release> {
    let json: serde_json::Value = serde_json::from_str(json).ok()?;
    let current = &json["current_version"];
    let version = current["version"].as_str().filter(|version| parts(version).is_some())?;
    let url = current["file"]["url"].as_str().filter(|url| url.starts_with("https://addons.mozilla.org/firefox/downloads/"))?;
    let sha256 = current["file"]["hash"].as_str()?.strip_prefix("sha256:")?;
    Some(Release { version: version.into(), url: url.into(), sha256: sha256.into() })
}

/// `8.12.50.20` as numbers.
fn parts(version: &str) -> Option<Vec<u64>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((parts(candidate), parts(current)), (Some(candidate), Some(current)) if candidate > current)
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
        let trial = dir.join(TRIAL);
        std::fs::create_dir_all(&trial).unwrap();
        let download = trial.join("2.0.zip");
        std::fs::write(&download, "abc").unwrap();
        assert!(CATALOG[0].check(&download, &CATALOG[0].tried()).is_err());
        assert!(CATALOG[0].check(&download, &Release { sha256: sha256(b"abc"), ..CATALOG[0].tried() }).is_ok());
        assert_eq!(installed_in(&dir), None);

        // an update waits next to the installed version, then replaces it
        std::fs::write(dir.join("1.0.zip"), "old").unwrap();
        keep_in(&dir.join(NEXT), &download).unwrap();
        let waiting = installed_in(&dir).unwrap();
        assert_eq!((waiting.version.as_str(), waiting.update.as_deref()), ("1.0", Some("2.0")));
        keep_in(&dir, &dir.join(NEXT).join("2.0.zip")).unwrap();
        assert_eq!(installed_in(&dir), Some(Installed { file: dir.join("2.0.zip"), version: "2.0".into(), enabled: true, started: false, update: None }));
        assert!(!dir.join("1.0.zip").exists());
        std::fs::write(dir.join(DISABLED), "").unwrap();
        std::fs::write(dir.join(STARTED), "").unwrap();
        let now = installed_in(&dir).unwrap();
        assert!(!now.enabled && now.started);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(is_newer("8.12.50.20", "8.12.50.9") && is_newer("2026.12.0", "2026.11.2"));
        assert!(!is_newer("1.46.0", "1.46.0") && !is_newer("1.9.0", "1.46.0") && !is_newer("2.0b1", "1.0"));
    }

    #[test]
    fn only_the_stores_own_files_are_taken() {
        let answer = |version: &str, url: &str| format!(r#"{{"current_version":{{"version":"{version}","file":{{"url":"{url}","hash":"sha256:ab"}}}}}}"#);
        let url = "https://addons.mozilla.org/firefox/downloads/file/1/a-1.2.xpi";
        assert_eq!(parse_release(&answer("1.2", url)), Some(Release { version: "1.2".into(), url: url.into(), sha256: "ab".into() }));
        assert_eq!(parse_release(&answer("../1", url)), None);
        assert_eq!(parse_release(&answer("1.2", "https://example.test/a.xpi")), None);
    }
}

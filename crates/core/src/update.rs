//! Updates: finding a newer release of Tandom on GitHub, downloading it and putting it in place
//! of the installed app.
//!
//! A release is a GitHub release of [`REPO`] made by CI for a `v*` tag (see
//! `.github/workflows/build.yml`), with one file per system: [`asset_name`]. The newest one comes
//! from the API's "latest release", which skips drafts and pre-releases.
//!
//! The requests go out anonymously first (a public repo). When that fails they go through the
//! `gh` CLI with its account, so a private repo works for whoever is logged in to `gh` with
//! access to it, the same way [`crate::forge`] uses it. No token is stored by this app.
//!
//! Installing replaces the installed app on disk while it runs, which both systems allow: the
//! running process keeps the old files open. The new version starts with
//! [`relaunch_after_exit`] once this process has quit.
//!
//! Every release file has a signature next to it (`<file>.sig`, Ed25519, made with the
//! `release_key` tool by `scripts/build-dmg.sh`). [`download`] refuses a file whose signature does
//! not check out against [`RELEASE_KEY`], so whoever can change a release on GitHub still can not
//! get their own app installed.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;

use crate::env;

/// The GitHub repository whose releases are Tandom's.
pub const REPO: &str = "Tygovanommen/tandom";
/// The version of this build (from `Cargo.toml`).
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// The public key releases are signed with (Ed25519, base64). The private key stays with whoever
/// publishes releases; `release_key new` makes a pair.
pub const RELEASE_KEY: &str = "vU6Sfh1qNkLFKUYqc08mb3ISjeTcML2g6JxJNixuDfQ=";

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);

/// A release that is newer than this build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// "0.2.0", without the tag's "v".
    pub version: String,
    /// The git tag, "v0.2.0".
    pub tag: String,
    /// The release's page on GitHub.
    pub page: String,
    /// The download for this system; `None` when the release has none.
    pub asset: Option<Asset>,
}

/// One file of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    /// The direct download (works without an account for a public repo).
    pub url: String,
    /// In bytes; 0 when GitHub did not say.
    pub size: u64,
    /// The download of its signature (`<name>.sig`); empty when the release has none.
    pub signature_url: String,
}

/// The name of the release file for the system this build is for.
pub fn asset_name() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("Tandom-macos-arm64.dmg")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("Tandom-macos-x64.dmg")
    } else {
        None
    }
}

/// "v1.2.3", "1.2" or "1.2.3-beta.1" as (major, minor, patch). A pre-release suffix is ignored.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.trim();
    let text = text.strip_prefix('v').or_else(|| text.strip_prefix('V')).unwrap_or(text);
    let core = text.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut next = || -> Option<u64> {
        match parts.next() {
            Some(part) => part.parse().ok(),
            None => Some(0),
        }
    };
    let version = (next()?, next()?, next()?);
    if parts.next().is_some() {
        return None;
    }
    Some(version)
}

/// True when `candidate` is a higher version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

/// *blocking* (one request, a second or so). The latest release when it is newer than this
/// build, `None` when this build is up to date.
pub fn check() -> Result<Option<Release>, String> {
    let json = fetch_latest()?;
    let release = parse_release(&json, asset_name())?;
    Ok(is_newer(&release.version, CURRENT).then_some(release))
}

/// The API's answer about the latest release.
fn fetch_latest() -> Result<String, String> {
    // Tests point this at a JSON file of their own (`file:///…`), whose assets can be files too.
    let feed = std::env::var("WS_UPDATE_FEED").ok().filter(|url| !url.is_empty());
    let url = feed.clone().unwrap_or_else(|| format!("https://api.github.com/repos/{REPO}/releases/latest"));
    let public = match env::find("curl") {
        Some(curl) => {
            let (ok, out, err) = run(
                &curl,
                ["-fsSL", "-H", "Accept: application/vnd.github+json", "-H", "User-Agent: Tandom-updater", &url],
                CHECK_TIMEOUT,
            );
            if ok {
                return Ok(out);
            }
            first_line(&err)
        }
        None => "curl is not installed".to_string(),
    };
    if feed.is_some() {
        return Err(format!("Could not read {url}: {public}"));
    }
    // A private repo (404 without an account) or the anonymous rate limit: ask with gh's account.
    let Some(gh) = env::find("gh") else {
        return Err(format!("Could not reach the releases of {REPO}: {public}"));
    };
    let (ok, out, err) = run(&gh, ["api", &format!("repos/{REPO}/releases/latest")], CHECK_TIMEOUT);
    if ok {
        return Ok(out);
    }
    let why = first_line(if err.trim().is_empty() { &out } else { &err });
    if why.contains("404") {
        return Err(format!("No release of Tandom was found on GitHub ({REPO})."));
    }
    Err(format!("Could not reach the releases of {REPO}: {why}"))
}

/// The release in the API's JSON, with the file named `asset` when it has it.
fn parse_release(json: &str, asset: Option<&str>) -> Result<Release, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let tag = text("tag_name");
    if parse_version(&tag).is_none() {
        return Err(format!("The latest release has a tag that is not a version: \"{tag}\""));
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let assets = value.get("assets").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let named = |wanted: &str| assets.iter().find(|item| item.get("name").and_then(Value::as_str) == Some(wanted));
    let url = |item: &Value| item.get("browser_download_url").and_then(Value::as_str).unwrap_or_default().to_string();
    let asset = asset.and_then(|wanted| {
        let item = named(wanted)?;
        Some(Asset {
            name: wanted.to_string(),
            url: url(item),
            size: item.get("size").and_then(Value::as_u64).unwrap_or(0),
            signature_url: named(&format!("{wanted}.sig")).map(url).unwrap_or_default(),
        })
    });
    // Opened in the browser by Download: only a GitHub page.
    let page = Some(text("html_url")).filter(|page| page.starts_with("https://github.com/")).unwrap_or_default();
    Ok(Release { version, tag, page, asset })
}

/// Where updates are downloaded and unpacked: `<OS cache dir>/tandom/updates`.
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("tandom").join("updates")
}

/// *blocking* (downloads tens of MB). Downloads the release's file for this system into
/// [`cache_dir`] and makes it ready to install: on macOS the app is copied out of the disk image.
/// Gives what [`install`] takes.
pub fn download(release: &Release) -> Result<PathBuf, String> {
    let asset = release
        .asset
        .as_ref()
        .ok_or_else(|| format!("Tandom {} has no download for this computer.", release.version))?;
    if asset.signature_url.is_empty() {
        return Err(format!("Tandom {} has no signature for {}, so it is not installed. Download it by hand from the release page.", release.version, asset.name));
    }
    for url in [&asset.url, &asset.signature_url] {
        if !trusted_url(url) {
            return Err(format!("Not downloading from {url}: updates only come from GitHub's releases of {REPO}."));
        }
    }
    // the numbers only: whatever else is in the tag must not end up in a path
    let version = parse_version(&release.version).ok_or_else(|| format!("\"{}\" is not a version.", release.version))?;
    let dir = cache_dir().join(format!("{}.{}.{}", version.0, version.1, version.2));
    // A half-finished earlier attempt.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let file = dir.join(&asset.name);
    fetch_asset(release, &asset.name, &asset.url, &dir, &file)?;
    let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    if size == 0 || (asset.size > 0 && size != asset.size) {
        return Err(format!("The download of {} is incomplete ({size} of {} bytes).", asset.name, asset.size));
    }
    let sig_name = format!("{}.sig", asset.name);
    let sig_file = dir.join(&sig_name);
    fetch_asset(release, &sig_name, &asset.signature_url, &dir, &sig_file)?;
    let data = std::fs::read(&file).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
    let signature = std::fs::read_to_string(&sig_file).unwrap_or_default();
    if !verify(&data, &signature, RELEASE_KEY) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("The download of {} is not signed by Tandom's release key, so it is not installed.", asset.name));
    }
    let prepared = unpack(&file, &dir)?;
    #[cfg(target_os = "macos")]
    if let Err(e) = check_version(&prepared, version) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(prepared)
}

/// The signature says a file came from us, not which release it is: an older, signed one with a
/// known hole could be offered as the newest. So the app itself has to be the version offered.
#[cfg(target_os = "macos")]
fn check_version(app: &Path, offered: (u64, u64, u64)) -> Result<(), String> {
    let plist = app.join("Contents/Info.plist");
    let (ok, out, _) = run(
        Path::new("/usr/bin/plutil"),
        [OsStr::new("-extract"), OsStr::new("CFBundleShortVersionString"), OsStr::new("raw"), OsStr::new("-o"), OsStr::new("-"), plist.as_os_str()],
        LOCAL_TIMEOUT,
    );
    let found = out.trim();
    if ok && parse_version(found) == Some(offered) {
        return Ok(());
    }
    let found = if ok && !found.is_empty() { found } else { "an unknown version" };
    Err(format!("The download holds Tandom {found} instead of {}.{}.{}, so it is not installed.", offered.0, offered.1, offered.2))
}

/// Whether `signature` (base64, as `release_key sign` writes it) is `key`'s signature of `data`.
pub fn verify(data: &[u8], signature: &str, key: &str) -> bool {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    let (Ok(signature), Ok(key)) = (STANDARD.decode(signature.trim()), STANDARD.decode(key.trim())) else {
        return false;
    };
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(data, &signature).is_ok()
}

/// Release files come from GitHub's downloads of [`REPO`] over https (or from anywhere when
/// a test points `WS_UPDATE_FEED` at a feed of its own).
fn trusted_url(url: &str) -> bool {
    std::env::var("WS_UPDATE_FEED").is_ok_and(|feed| !feed.is_empty())
        || url.starts_with(&format!("https://github.com/{REPO}/releases/download/"))
}

fn fetch_asset(release: &Release, name: &str, url: &str, dir: &Path, file: &Path) -> Result<(), String> {
    let mut why = String::new();
    if let Some(curl) = env::find("curl") {
        let (ok, _, err) = run(&curl, ["-fsSL", "--proto", "=https,file", "--proto-redir", "=https", "-A", "Tandom-updater", "-o"].map(OsStr::new).into_iter().chain([file.as_os_str(), OsStr::new(url)]), DOWNLOAD_TIMEOUT);
        if ok {
            return Ok(());
        }
        why = first_line(&err);
    }
    // A private repo: its files need an account.
    if let Some(gh) = env::find("gh") {
        let dir = dir.to_string_lossy();
        let (ok, out, err) = run(
            &gh,
            ["release", "download", &release.tag, "--repo", REPO, "--pattern", name, "--dir", &dir, "--clobber"],
            DOWNLOAD_TIMEOUT,
        );
        if ok {
            return Ok(());
        }
        why = first_line(if err.trim().is_empty() { &out } else { &err });
    }
    Err(format!("Could not download {name}: {why}"))
}

/// The downloaded file as it is installed: the app out of the disk image on macOS.
#[cfg(target_os = "macos")]
fn unpack(file: &Path, dir: &Path) -> Result<PathBuf, String> {
    let mount = dir.join("mnt");
    std::fs::create_dir_all(&mount).map_err(|e| format!("Could not create {}: {e}", mount.display()))?;
    let (ok, out, err) = run(
        Path::new("/usr/bin/hdiutil"),
        [OsStr::new("attach"), OsStr::new("-nobrowse"), OsStr::new("-readonly"), OsStr::new("-noautoopen"), OsStr::new("-mountpoint"), mount.as_os_str(), file.as_os_str()],
        LOCAL_TIMEOUT,
    );
    if !ok {
        return Err(format!("Could not open the disk image: {}", first_line(if err.trim().is_empty() { &out } else { &err })));
    }
    let copied = copy_app_from(&mount, dir);
    let _ = run(Path::new("/usr/bin/hdiutil"), [OsStr::new("detach"), OsStr::new("-force"), mount.as_os_str()], LOCAL_TIMEOUT);
    let _ = std::fs::remove_file(file);
    copied
}

#[cfg(target_os = "macos")]
fn copy_app_from(mount: &Path, dir: &Path) -> Result<PathBuf, String> {
    let app = std::fs::read_dir(mount)
        .map_err(|e| format!("Could not read the disk image: {e}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "app") && !path.is_symlink())
        .ok_or("The disk image has no app in it.")?;
    let target = dir.join(app.file_name().unwrap_or_default());
    ditto(&app, &target)?;
    Ok(target)
}

#[cfg(not(target_os = "macos"))]
fn unpack(file: &Path, _dir: &Path) -> Result<PathBuf, String> {
    Ok(file.to_path_buf())
}

/// The installed app this process runs from: the `.app` bundle on macOS, the binary elsewhere.
/// `None` for a build that is not installed (`cargo run`, anything under a `target` folder).
pub fn installed_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    if exe.components().any(|c| c.as_os_str() == "target") {
        return None;
    }
    if cfg!(target_os = "macos") {
        // <name>.app/Contents/MacOS/<binary>
        let bundle = exe.parent()?.parent()?.parent()?;
        bundle.extension().is_some_and(|ext| ext == "app").then(|| bundle.to_path_buf())
    } else {
        Some(exe)
    }
}

/// The licences of the fonts, icons and libraries in the app (`scripts/third-party-licenses.py`).
/// Only the macOS bundle has the file.
pub fn licences_file() -> Option<PathBuf> {
    let file = installed_path()?.join("Contents/Resources/THIRD-PARTY-LICENSES.txt");
    file.is_file().then_some(file)
}

/// *blocking* (copies the app). Puts `prepared` (from [`download`]) in place of the installed
/// app. On failure the installed app is left as it was. Gives the installed path, for
/// [`relaunch_after_exit`].
pub fn install(prepared: &Path) -> Result<PathBuf, String> {
    let target = installed_path().ok_or("This copy of Tandom is not an installed app (it runs from a build folder), so it can not update itself.")?;
    let name = target.file_name().unwrap_or_default().to_string_lossy().to_string();
    let old = target.with_file_name(format!(".{name}.old"));
    remove_any(&old);
    let cannot = |e: std::io::Error| {
        format!(
            "Could not replace {}: {e}. Download the new version and install it by hand.",
            target.display()
        )
    };
    std::fs::rename(&target, &old).map_err(cannot)?;
    let placed = match std::fs::rename(prepared, &target) {
        Ok(()) => Ok(()),
        // Another disk: copy instead.
        Err(_) => copy_any(prepared, &target),
    };
    if let Err(e) = placed {
        remove_any(&target);
        let _ = std::fs::rename(&old, &target);
        return Err(format!("Could not put the new version in place: {e}"));
    }
    if cfg!(target_os = "macos") {
        // Not downloaded by a browser, but a copy from elsewhere may carry it.
        let _ = run(Path::new("/usr/bin/xattr"), [OsStr::new("-dr"), OsStr::new("com.apple.quarantine"), target.as_os_str()], LOCAL_TIMEOUT);
        remove_any(&old);
    }
    Ok(target)
}

/// *blocking*. Removes what an earlier update left: the replaced app and the downloads.
pub fn cleanup() {
    if let Some(target) = installed_path() {
        let name = target.file_name().unwrap_or_default().to_string_lossy().to_string();
        remove_any(&target.with_file_name(format!(".{name}.old")));
    }
    let _ = std::fs::remove_dir_all(cache_dir());
}

/// Starts `app` once this process has exited (call right before quitting).
pub fn relaunch_after_exit(app: &Path) -> Result<(), String> {
    let pid = std::process::id().to_string();
    crate::env::command("/bin/sh")
        .args(["-c", r#"while kill -0 "$0" 2>/dev/null; do sleep 0.1; done; open "$1""#, &pid])
        .arg(app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| format!("Could not restart Tandom: {e}"))
}

#[cfg(target_os = "macos")]
fn ditto(from: &Path, to: &Path) -> Result<(), String> {
    remove_any(to);
    let (ok, out, err) = run(Path::new("/usr/bin/ditto"), [from.as_os_str(), to.as_os_str()], LOCAL_TIMEOUT);
    if ok {
        Ok(())
    } else {
        Err(first_line(if err.trim().is_empty() { &out } else { &err }))
    }
}

fn copy_any(from: &Path, to: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        ditto(from, to)
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::copy(from, to).map(drop).map_err(|e| e.to_string())
    }
}

fn remove_any(path: &Path) {
    if path.is_dir() && !path.is_symlink() {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

/// Runs `program` and waits at most `timeout`: (succeeded, stdout, stderr).
pub(crate) fn run<I, S>(program: &Path, args: I, timeout: Duration) -> (bool, String, String)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = env::command(program);
    command.args(args);
    match crate::proc::run(command, None, timeout) {
        Ok(done) => {
            let (ok, out, mut err) = (done.ok(), done.out(), done.err());
            if !ok && err.trim().is_empty() && out.trim().is_empty() {
                err = format!("{} did not finish", program.display());
            }
            (ok, out, err)
        }
        Err(e) => (false, String::new(), format!("could not run {}: {e}", program.display())),
    }
}

pub(crate) fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.10"), Some((0, 10, 0)));
        assert_eq!(parse_version("2.0.0-beta.1"), Some((2, 0, 0)));
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("latest"), None);
        assert!(is_newer("v0.10.0", "0.9.9"));
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("nonsense", "0.1.0"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_app_has_to_be_the_version_that_was_offered() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Tandom.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        assert!(check_version(&app, (1, 2, 3)).is_err());
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>1.2.3</string></dict></plist>"#;
        std::fs::write(app.join("Contents/Info.plist"), plist).unwrap();
        assert_eq!(check_version(&app, (1, 2, 3)), Ok(()));
        assert!(check_version(&app, (1, 3, 0)).unwrap_err().contains("holds Tandom 1.2.3 instead of 1.3.0"));
    }

    #[test]
    fn reads_the_release_and_the_file_for_this_system() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://github.com/o/r/releases/tag/v0.2.0",
            "assets": [
                {"name": "Tandom-macos-x64.dmg", "browser_download_url": "https://x/x64", "size": 10},
                {"name": "Tandom-macos-arm64.dmg", "browser_download_url": "https://x/arm", "size": 20},
                {"name": "Tandom-macos-arm64.dmg.sig", "browser_download_url": "https://x/arm.sig", "size": 89}
            ]
        }"#;
        let release = parse_release(json, Some("Tandom-macos-arm64.dmg")).unwrap();
        assert_eq!(release.version, "0.2.0");
        assert_eq!(release.tag, "v0.2.0");
        assert_eq!(release.page, "https://github.com/o/r/releases/tag/v0.2.0");
        assert_eq!(release.asset, Some(Asset { name: "Tandom-macos-arm64.dmg".into(), url: "https://x/arm".into(), size: 20, signature_url: "https://x/arm.sig".into() }));
        assert_eq!(parse_release(json, Some("Tandom-macos-x64.dmg")).unwrap().asset.unwrap().signature_url, "");
        assert_eq!(parse_release(json, Some("Tandom-linux.tar.gz")).unwrap().asset, None);
        assert!(parse_release(r#"{"tag_name": "nightly"}"#, None).is_err());
    }

    #[test]
    fn only_a_signature_by_the_key_passes() {
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let pair = |seed: u8| Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let (ours, theirs) = (pair(1), pair(2));
        let key = STANDARD.encode(ours.public_key().as_ref());
        let signed = STANDARD.encode(ours.sign(b"app").as_ref());
        assert!(verify(b"app", &format!("{signed}\n"), &key));
        assert!(!verify(b"app changed", &signed, &key));
        assert!(!verify(b"app", &STANDARD.encode(theirs.sign(b"app").as_ref()), &key));
        assert!(!verify(b"app", "", &key));
        assert!(!verify(b"app", "not base64!", &key));
        assert!(!verify(b"app", &signed, ""));
    }

    #[test]
    fn the_release_key_is_a_real_key() {
        use base64::Engine;
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(RELEASE_KEY).map(|k| k.len()), Ok(32));
    }

    #[test]
    fn downloads_only_from_the_releases_of_the_repo() {
        if std::env::var_os("WS_UPDATE_FEED").is_some() {
            return;
        }
        assert!(trusted_url(&format!("https://github.com/{REPO}/releases/download/v1.0.0/Tandom-macos-arm64.dmg")));
        assert!(!trusted_url("https://evil.test/Tandom-macos-arm64.dmg"));
        assert!(!trusted_url(&format!("http://github.com/{REPO}/releases/download/v1.0.0/x")));
        assert!(!trusted_url(&format!("https://github.com/{REPO}.evil.test/releases/download/x")));
    }
}

//! Local history: earlier texts of the files edited in the app, kept outside git so a change
//! can be looked at and put back even when it was never committed (PhpStorm's Local History).
//!
//! A revision is the whole text of a file at one moment, with how it came to be
//! ([`Origin`]). They are written when an editor tab saves, and when a file that is open in a tab
//! is changed by another program. The text a file had before its first change here is kept too.
//!
//! On disk: `<base>/<key of the path>/<time in ms>-<origin>.txt`, plus `path.txt` with the
//! file's path. Revisions older than [`KEEP`] go, and so do the oldest beyond [`MAX_REVISIONS`]
//! of one file. Nothing here ever touches the file itself.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long a revision is kept.
pub const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The most revisions kept of one file; the oldest go first.
pub const MAX_REVISIONS: usize = 200;

/// Texts over this size are not kept.
pub const MAX_BYTES: usize = 1024 * 1024;

/// How a revision came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The text the file had before it was first changed here.
    Before,
    /// Saved from an editor tab.
    Saved,
    /// Changed by another program (Claude, git, an IDE) while it was open in a tab.
    External,
    /// Unsaved text of a tab that was dropped for the text on disk.
    Dropped,
    /// Put back from an earlier revision.
    Reverted,
}

impl Origin {
    const ALL: [Origin; 5] = [Origin::Before, Origin::Saved, Origin::External, Origin::Dropped, Origin::Reverted];

    fn code(self) -> &'static str {
        match self {
            Origin::Before => "before",
            Origin::Saved => "saved",
            Origin::External => "external",
            Origin::Dropped => "dropped",
            Origin::Reverted => "reverted",
        }
    }

    /// What the history list says about a revision.
    pub fn label(self) -> &'static str {
        match self {
            Origin::Before => "Before changes",
            Origin::Saved => "Saved",
            Origin::External => "Changed outside Tandom",
            Origin::Dropped => "Unsaved text, replaced from disk",
            Origin::Reverted => "Reverted",
        }
    }
}

/// One kept text of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    /// When it was written, in milliseconds since 1970.
    pub time_ms: u64,
    pub origin: Origin,
    /// The file that holds the text.
    pub file: PathBuf,
}

impl Revision {
    pub fn text(&self) -> Result<String, String> {
        std::fs::read_to_string(&self.file).map_err(|e| format!("Could not read this revision: {e}"))
    }
}

/// Milliseconds since 1970.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The folder of a file's revisions: its name and a hash of its whole path (FNV-1a, so the
/// folder stays the same across versions of the app).
fn folder(base: &Path, path: &Path) -> PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.to_string_lossy().bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    let name: String = path
        .file_name()
        .map(|n| n.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).take(40).collect())
        .unwrap_or_default();
    base.join(format!("{name}-{hash:016x}"))
}

/// The revisions of `path`, newest first.
pub fn revisions_in(base: &Path, path: &Path) -> Vec<Revision> {
    let mut out = revisions_of_folder(&folder(base, path));
    out.sort_by_key(|r| std::cmp::Reverse(r.time_ms));
    out
}

fn revisions_of_folder(dir: &Path) -> Vec<Revision> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (time, code) = name.strip_suffix(".txt")?.split_once('-')?;
            let origin = Origin::ALL.into_iter().find(|o| o.code() == code)?;
            Some(Revision { time_ms: time.parse().ok()?, origin, file: entry.path() })
        })
        .collect()
}

/// Keeps `after` as a revision of `path`. `before` is the text the file had until now: it is kept
/// first (as [`Origin::Before`]) when the history does not end with it, so the state before the
/// first change seen here, or before one that was missed, can be put back too. A text equal to
/// the newest revision is not written again. Errors are not reported: history is a convenience,
/// and saving a file must not fail over it.
pub fn record_in(base: &Path, path: &Path, before: Option<&str>, after: &str, origin: Origin, now_ms: u64) {
    let dir = folder(base, path);
    let mut revisions = revisions_of_folder(&dir);
    revisions.sort_by_key(|r| r.time_ms);
    let mut newest_time = revisions.last().map(|r| r.time_ms);
    let mut newest_text = revisions.last().and_then(|r| std::fs::read_to_string(&r.file).ok());
    // A change by another program that the history ends with already is one made from here
    // (a revert), seen again by an open tab.
    if origin == Origin::External && newest_text.as_deref() == Some(after) {
        return;
    }
    if revisions.is_empty() {
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let _ = std::fs::write(dir.join("path.txt"), path.to_string_lossy().as_bytes());
    }
    let mut written = 0;
    for (text, origin) in before.map(|text| (text, Origin::Before)).into_iter().chain([(after, origin)]) {
        if text.len() > MAX_BYTES || newest_text.as_deref() == Some(text) {
            continue;
        }
        // Later than every revision there is, also when two are written in the same millisecond.
        let time = newest_time.map_or(now_ms, |newest| now_ms.max(newest + 1));
        if std::fs::write(dir.join(format!("{time}-{}.txt", origin.code())), text).is_err() {
            return;
        }
        newest_time = Some(time);
        newest_text = Some(text.to_string());
        written += 1;
    }
    let old = now_ms.saturating_sub(KEEP.as_millis() as u64);
    let extra = (revisions.len() + written).saturating_sub(MAX_REVISIONS);
    for (ix, revision) in revisions.iter().enumerate() {
        if ix < extra || revision.time_ms < old {
            let _ = std::fs::remove_file(&revision.file);
        }
    }
}

/// Removes the revisions older than [`KEEP`] of every file, and the folders left empty. For the
/// start of the app: files that are no longer edited are not cleaned up by [`record_in`].
pub fn prune_in(base: &Path, now_ms: u64) {
    let old = now_ms.saturating_sub(KEEP.as_millis() as u64);
    let Ok(folders) = std::fs::read_dir(base) else {
        return;
    };
    for dir in folders.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()) {
        let revisions = revisions_of_folder(&dir);
        let kept = revisions.iter().filter(|r| r.time_ms >= old).count();
        for revision in revisions.iter().filter(|r| r.time_ms < old) {
            let _ = std::fs::remove_file(&revision.file);
        }
        if kept == 0 {
            let _ = std::fs::remove_file(dir.join("path.txt"));
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(base: &Path, path: &Path) -> Vec<(Origin, String)> {
        revisions_in(base, path).iter().map(|r| (r.origin, r.text().unwrap())).collect()
    }

    #[test]
    fn a_save_keeps_the_text_before_it_and_the_new_one() {
        let tmp = tempfile::tempdir().unwrap();
        let file = Path::new("/work/acme/main/app/User.php");
        record_in(tmp.path(), file, Some("one\n"), "two\n", Origin::Saved, 1000);
        // newest first; both written in the same millisecond still have an order
        assert_eq!(texts(tmp.path(), file), [(Origin::Saved, "two\n".into()), (Origin::Before, "one\n".into())]);

        // the next save starts from what the history ends with: no second "before"
        record_in(tmp.path(), file, Some("two\n"), "three\n", Origin::Saved, 2000);
        assert_eq!(texts(tmp.path(), file).len(), 3);

        // a change that was missed (made while the file was not open) shows up as a "before"
        record_in(tmp.path(), file, Some("other\n"), "four\n", Origin::External, 3000);
        let all = texts(tmp.path(), file);
        assert_eq!(all[0], (Origin::External, "four\n".into()));
        assert_eq!(all[1], (Origin::Before, "other\n".into()));

        // a tab that sees a change the history has already (a revert made from here) adds nothing
        record_in(tmp.path(), file, Some("stale\n"), "four\n", Origin::External, 3500);
        assert_eq!(texts(tmp.path(), file).len(), 5);

        // the same text again is not a new revision
        record_in(tmp.path(), file, Some("four\n"), "four\n", Origin::Saved, 4000);
        assert_eq!(texts(tmp.path(), file).len(), 5);

        // another file with the same name has its own history
        let other = Path::new("/work/acme/LOGIN-42/app/User.php");
        assert!(revisions_in(tmp.path(), other).is_empty());
    }

    #[test]
    fn old_and_surplus_revisions_go() {
        let tmp = tempfile::tempdir().unwrap();
        let file = Path::new("/work/a.txt");
        let keep = KEEP.as_millis() as u64;
        record_in(tmp.path(), file, None, "old\n", Origin::Saved, 1000);
        record_in(tmp.path(), file, None, "new\n", Origin::Saved, keep + 5000);
        assert_eq!(texts(tmp.path(), file), [(Origin::Saved, "new\n".into())]);

        for n in 0..MAX_REVISIONS as u64 + 10 {
            record_in(tmp.path(), file, None, &format!("{n}\n"), Origin::Saved, keep + 6000 + n);
        }
        let all = revisions_in(tmp.path(), file);
        assert_eq!(all.len(), MAX_REVISIONS);
        assert_eq!(all[0].text().unwrap(), format!("{}\n", MAX_REVISIONS + 9));

        // a text that is too large is skipped, without an error
        record_in(tmp.path(), file, None, &"x".repeat(MAX_BYTES + 1), Origin::Saved, keep + 9000);
        assert_eq!(revisions_in(tmp.path(), file).len(), MAX_REVISIONS);

        prune_in(tmp.path(), 3 * keep);
        assert!(revisions_in(tmp.path(), file).is_empty());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }
}

//! What a turn changed, once it is over: the files git sees differ, less those that somebody else
//! changed meanwhile ([`changed`]).
//!
//! A turn that is cut off (Tandom quits, its session or worktree is closed) leaves what is needed
//! for that on disk ([`keep`]), as there is no time to read the files then. [`settle`] reads them
//! afterwards: at once when Tandom goes on, else at its next start. What changed in between is
//! somebody else's.
//!
//! All of it is blocking.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::checkpoint::{self, FileStep, Snapshot};
use crate::own_writes::{Mine, Writes};
use crate::turns::{self, SavedTurn};

/// What is known of a turn from its start and its tool calls.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Facts {
    /// The repos, and what they are called.
    pub dirs: Vec<PathBuf>,
    pub names: Vec<(PathBuf, String)>,
    /// The files when it began.
    pub before: Snapshot,
    /// The files its tool calls named.
    pub named: Vec<PathBuf>,
    /// It ran something that can change any file.
    pub ran_commands: bool,
    /// The same two of the other sessions, meanwhile.
    pub by_others: HashSet<PathBuf>,
    pub others_ran: bool,
}

/// What there is to undo of a turn.
#[derive(Debug, Default)]
pub struct Changed {
    pub steps: Vec<FileStep>,
    /// Of these files, the ones the user worked in too, and another session.
    pub yours: HashSet<PathBuf>,
    pub others: HashSet<PathBuf>,
    /// What Undo does not cover, in words.
    pub notes: Vec<String>,
    /// The repos git could not read, and whether it was too slow there.
    pub failed: Vec<(PathBuf, bool)>,
}

/// Whose a change is that git saw between the start and the end of a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Whose {
    TheTurns,
    /// The user's, another session's, or another program's.
    SomeoneElses,
    /// This turn's or another session's: both ran commands.
    Unclear,
}

/// `named`: a tool call of the turn named the file; `ran`: the turn ran commands; `by_other`:
/// another session named it; `other_ran`: another session ran commands.
fn whose(named: bool, ran: bool, user: Mine, by_other: bool, other_ran: bool) -> Whose {
    match () {
        _ if named => Whose::TheTurns,
        _ if !ran || user == Mine::Last || by_other => Whose::SomeoneElses,
        _ if other_ran => Whose::Unclear,
        _ => Whose::TheTurns,
    }
}

/// The changes of a turn, from the files as they are now. `writes` gives what the user did
/// meanwhile, asked once the files are read. `until`: when it was cut off (Unix seconds).
pub fn changed(facts: &Facts, writes: impl FnOnce() -> Writes, until: Option<u64>) -> Changed {
    let after = checkpoint::snapshot(&facts.dirs);
    let mut steps = checkpoint::changes(&facts.before, &after);
    let writes = writes();
    let (mut yours, mut unclear, mut late) = (HashSet::new(), Vec::new(), Vec::new());
    steps.retain(|step| {
        let path = step.full_path();
        let user = writes.of(&path);
        let whose = whose(facts.named.contains(&path), facts.ran_commands, user, facts.by_others.contains(&path), facts.others_ran);
        if whose != Whose::SomeoneElses && until.is_some_and(|until| changed_after(&path, until)) {
            late.push(step.path.clone());
            return false;
        }
        match whose {
            Whose::TheTurns if user != Mine::No => _ = yours.insert(path),
            Whose::Unclear => unclear.push(step.path.clone()),
            _ => {}
        }
        whose == Whose::TheTurns
    });
    let mut failed: Vec<(PathBuf, bool)> = facts.before.failed().to_vec();
    failed.extend(after.failed().iter().filter(|(dir, _)| !facts.before.failed().iter().any(|(known, _)| known == dir)).cloned());
    // a repo in which this turn did nothing needs no word
    failed.retain(|(dir, _)| facts.ran_commands || facts.named.iter().any(|file| file.starts_with(dir)));
    let others = steps.iter().map(FileStep::full_path).filter(|path| facts.by_others.contains(path)).collect();
    let notes = notes(&failed, &unclear, &late, &facts.names);
    Changed { steps, yours, others, notes, failed }
}

/// Whether `path` was changed (or deleted) after `at`, in Unix seconds.
fn changed_after(path: &Path, at: u64) -> bool {
    // the time of the inode too: a file that is moved or copied here can keep its old one
    let touched = |meta: std::fs::Metadata| meta.mtime().max(meta.ctime()) > at as i64;
    match path.symlink_metadata() {
        Ok(meta) => touched(meta),
        // gone: the folder it was in knows, or the one that folder was in
        Err(_) => path.ancestors().skip(1).find_map(|dir| dir.symlink_metadata().ok()).is_none_or(touched),
    }
}

/// What Undo does not cover: the repos git could not read (and whether it was too slow there),
/// the files that can be another session's, and those that changed after the turn was cut off.
fn notes(failed: &[(PathBuf, bool)], unclear: &[String], late: &[String], roots: &[(PathBuf, String)]) -> Vec<String> {
    let name = |dir: &PathBuf| match roots.iter().find(|(root, _)| root == dir) {
        Some((_, name)) if !name.is_empty() => name.clone(),
        _ => dir.file_name().unwrap_or_default().to_string_lossy().into_owned(),
    };
    let list = |files: &[String]| {
        const NAMED: usize = 5;
        let mut names = files.iter().take(NAMED).cloned().collect::<Vec<_>>().join(", ");
        if files.len() > NAMED {
            names.push_str(&format!(" and {} more", files.len() - NAMED));
        }
        names
    };
    let mut notes: Vec<String> = failed
        .iter()
        .map(|(dir, slow)| {
            let why = if *slow { "git took too long to read its files" } else { "git could not read its files" };
            format!("No undo for {}: {why}.", name(dir))
        })
        .collect();
    if !unclear.is_empty() {
        notes.push(format!("Not covered by Undo, as another session may have made these changes: {}.", list(unclear)));
    }
    if !late.is_empty() {
        notes.push(format!("Not covered by Undo, as these files changed after the turn was cut off: {}.", list(late)));
    }
    notes
}

/// A turn that was cut off.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Cut {
    /// [`SavedTurn::turn`] and [`SavedTurn::prompt`].
    pub turn: u64,
    pub prompt: String,
    /// When (Unix seconds).
    pub at: u64,
    pub facts: Facts,
    /// What the user did in the files during the turn.
    pub writes: Writes,
}

/// How long an agent that is stopped can still be busy with a file, in seconds.
const STOPPING: u64 = 5;

/// What the name of a cut-off turn's file ends with; before it are the conversation and the turn.
const SUFFIX: &str = ".cut";

/// Keeps `cut` of conversation `session` for [`settle`]. Quick: it can run while Tandom quits.
pub fn keep(session: &str, cut: &Cut) -> Result<(), String> {
    keep_in(&turns::dir(), session, cut)
}

fn keep_in(dir: &Path, session: &str, cut: &Cut) -> Result<(), String> {
    if !turns::plain(session) {
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let file = dir.join(format!("{session}.{}{SUFFIX}", cut.turn));
    crate::files::write_private(&file, &serde_json::to_string(cut).map_err(|e| e.to_string())?)
}

/// Reads what the cut-off turns of conversation `session` changed (of all conversations with
/// `None`), so that they can be undone like any other.
pub fn settle(session: Option<&str>) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |at| at.as_secs());
    settle_in(&turns::dir(), session, now);
}

pub(crate) fn settle_in(dir: &Path, session: Option<&str>, now: u64) {
    // whoever comes second finds them done
    static SETTLING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = SETTLING.lock().unwrap_or_else(|e| e.into_inner());
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((id, _)) = name.strip_suffix(SUFFIX).and_then(|name| name.rsplit_once('.')) else {
            continue;
        };
        if session.is_some_and(|session| session != id) {
            continue;
        }
        let cut = std::fs::read_to_string(entry.path()).ok().and_then(|text| serde_json::from_str::<Cut>(&text).ok());
        if let Some(cut) = cut {
            if let Err(e) = settle_one(dir, id, cut, now) {
                crate::log::warn(&format!("the changes of a turn that was cut off: {e}"));
            }
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

fn settle_one(dir: &Path, session: &str, cut: Cut, now: u64) -> Result<(), String> {
    let Cut { turn, prompt, at, facts, writes } = cut;
    let Changed { steps, yours, others, notes, failed } = changed(&facts, || writes, Some(at + STOPPING));
    if steps.is_empty() {
        // it can be there already: a turn that ended, with a command of it that ran on
        let gone = failed.is_empty().then_some(turn);
        return turns::keep_in(dir, session, Vec::new(), gone, now);
    }
    let (yours, others) = (yours.into_iter().collect(), others.into_iter().collect());
    turns::keep_in(dir, session, vec![SavedTurn { turn, prompt, steps, yours, others, notes, ..Default::default() }], None, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{commit_all, init_repo};
    use std::fs;

    #[test]
    fn a_change_belongs_to_who_made_it() {
        use Whose::*;
        // (named, ran commands, the user, another session named it, another ran commands)
        assert_eq!(whose(true, false, Mine::Partly, true, true), TheTurns, "a call of the turn named it");
        assert_eq!(whose(false, true, Mine::No, false, false), TheTurns, "a command changed it");
        assert_eq!(whose(false, true, Mine::Last, false, false), SomeoneElses, "as the user saved it");
        assert_eq!(whose(false, true, Mine::Partly, false, false), TheTurns, "a formatter came after the user");
        assert_eq!(whose(false, false, Mine::No, false, false), SomeoneElses, "another program: the turn ran nothing");
        assert_eq!(whose(false, true, Mine::No, true, true), SomeoneElses);
        assert_eq!(whose(false, true, Mine::No, false, true), Unclear);
    }

    #[test]
    fn what_undo_does_not_cover_is_said() {
        let roots = [(PathBuf::from("/p/backend"), "backend".to_string())];
        assert!(notes(&[], &[], &[], &roots).is_empty());
        let said = notes(&[("/p/backend".into(), true), ("/p/x".into(), false)], &["a.txt".into(), "b.txt".into()], &["c.txt".into()], &roots);
        assert_eq!(
            said,
            [
                "No undo for backend: git took too long to read its files.",
                "No undo for x: git could not read its files.",
                "Not covered by Undo, as another session may have made these changes: a.txt, b.txt.",
                "Not covered by Undo, as these files changed after the turn was cut off: c.txt.",
            ]
        );
    }

    fn now() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
    }

    /// A repo in which a turn that ran commands changed `a.txt`, deleted `gone/c.txt` and made `b.txt`.
    fn cut_turn(dir: &Path) -> (PathBuf, Cut) {
        let root = dir.join("backend");
        fs::create_dir_all(root.join("gone")).unwrap();
        init_repo(&root, "main");
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::write(root.join("gone/c.txt"), "c\n").unwrap();
        commit_all(&root, "first");
        let before = checkpoint::snapshot(std::slice::from_ref(&root));
        fs::write(root.join("a.txt"), "agent\n").unwrap();
        fs::write(root.join("b.txt"), "new\n").unwrap();
        fs::remove_dir_all(root.join("gone")).unwrap();
        let facts = Facts { dirs: vec![root.clone()], before, ran_commands: true, ..Default::default() };
        (root, Cut { turn: now(), prompt: "Do it".into(), at: now(), facts, writes: Writes::default() })
    }

    #[test]
    fn a_turn_that_was_cut_off_can_be_undone() {
        let dir = tempfile::tempdir().unwrap();
        let (root, cut) = cut_turn(dir.path());
        let store = dir.path().join("undo");
        keep_in(&store, "s-1", &cut).unwrap();
        settle_in(&store, Some("s-2"), now());
        assert_eq!(fs::read_dir(&store).unwrap().count(), 1, "of another conversation");

        let turns = turns::load_in(&store, "s-1", now());
        assert_eq!((turns.len(), turns[0].turn, turns[0].prompt.as_str(), turns[0].steps.len()), (1, cut.turn, "Do it", 3));
        assert!(!store.join(format!("s-1.{}.cut", cut.turn)).exists());
        assert_eq!(checkpoint::restore(&turns[0].steps).unwrap().done.len(), 3);
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
        assert!(root.join("gone/c.txt").exists() && !root.join("b.txt").exists());
    }

    #[test]
    fn what_changed_after_the_cut_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let (_, mut cut) = cut_turn(dir.path());
        // as if it was cut off a minute before all of it, but for a file named by the turn
        cut.at -= 60;
        cut.facts.named = vec![cut.facts.dirs[0].join("a.txt")];
        let store = dir.path().join("undo");
        keep_in(&store, "s", &cut).unwrap();
        settle_in(&store, None, now());
        assert!(turns::load_in(&store, "s", now()).is_empty());
        let seen = changed(&cut.facts, Writes::default, Some(cut.at + STOPPING));
        assert!(seen.steps.is_empty());
        assert_eq!(seen.notes, ["Not covered by Undo, as these files changed after the turn was cut off: a.txt, b.txt, gone/c.txt."]);
    }

    #[test]
    fn the_users_own_edits_stay_theirs_over_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let (root, mut cut) = cut_turn(dir.path());
        let began = std::time::Instant::now();
        crate::own_writes::saved(&root.join("b.txt"), "new\n");
        cut.writes = crate::own_writes::since(began);
        let store = dir.path().join("undo");
        keep_in(&store, "s", &cut).unwrap();
        let turns = turns::load_in(&store, "s", now());
        let files: Vec<&str> = turns[0].steps.iter().map(|step| step.path.as_str()).collect();
        assert_eq!(files, ["a.txt", "gone/c.txt"]);
    }

    #[test]
    fn a_worktree_that_is_gone_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (root, cut) = cut_turn(dir.path());
        let store = dir.path().join("undo");
        keep_in(&store, "s", &cut).unwrap();
        fs::remove_dir_all(root).unwrap();
        settle_in(&store, None, now());
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
    }
}

//! Which changes of a file the user unticked in its diff, for a commit of part of a file
//! (PhpStorm's check boxes in the commit diff). Shared by the diff tab, where the boxes are,
//! and the Commit view, which commits the rest. A file with nothing unticked has no entry.
//!
//! The changes are those of HEAD against the file on disk. When the file changes, the diff
//! tab forgets the ones that are gone ([`prune`]); the commit itself refuses a file whose
//! changes are no longer the ones that were picked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui_kit::*;
use tandom_core::api::DiffChange;

#[derive(Default)]
pub struct HunkChoices {
    /// Absolute file path → the unticked changes.
    excluded: HashMap<PathBuf, Vec<DiffChange>>,
    /// Absolute file path → all its changes as the diff tab last showed them (for files with
    /// unticked changes): the commit is refused when the file's changes differ from these.
    seen: HashMap<PathBuf, Vec<DiffChange>>,
}

impl Global for HunkChoices {}

/// The unticked changes of `file`.
pub fn excluded(file: &Path, cx: &App) -> Vec<DiffChange> {
    cx.try_global::<HunkChoices>().and_then(|choices| choices.excluded.get(file).cloned()).unwrap_or_default()
}

/// All changes of `file` as its diff last showed them; empty when nothing is unticked.
pub fn seen(file: &Path, cx: &App) -> Vec<DiffChange> {
    cx.try_global::<HunkChoices>().and_then(|choices| choices.seen.get(file).cloned()).unwrap_or_default()
}

pub fn is_excluded(file: &Path, change: &DiffChange, cx: &App) -> bool {
    cx.try_global::<HunkChoices>().and_then(|choices| choices.excluded.get(file)).is_some_and(|list| list.contains(change))
}

/// Ticks or unticks one change; `all` are the changes the diff shows now.
pub fn toggle(file: &Path, change: DiffChange, all: &[DiffChange], cx: &mut App) {
    let choices = cx.default_global::<HunkChoices>();
    choices.seen.insert(file.to_path_buf(), all.to_vec());
    let list = choices.excluded.entry(file.to_path_buf()).or_default();
    match list.iter().position(|c| *c == change) {
        Some(ix) => {
            list.remove(ix);
        }
        None => list.push(change),
    }
    if list.is_empty() {
        choices.excluded.remove(file);
        choices.seen.remove(file);
    }
}

/// Ticks every change of `file` again (after a commit, or "tick all").
pub fn clear(file: &Path, cx: &mut App) {
    if cx.try_global::<HunkChoices>().is_some_and(|choices| choices.excluded.contains_key(file)) {
        let choices = cx.default_global::<HunkChoices>();
        choices.excluded.remove(file);
        choices.seen.remove(file);
    }
}

/// The diff of `file` shows `current` now: forgets unticked changes that are gone, and notes
/// `current` as what the user sees.
pub fn prune(file: &Path, current: &[DiffChange], cx: &mut App) {
    let Some((list, seen)) = cx.try_global::<HunkChoices>().and_then(|choices| Some((choices.excluded.get(file)?, choices.seen.get(file))))
    else {
        return;
    };
    if list.iter().all(|change| current.contains(change)) && seen.is_some_and(|seen| seen == current) {
        return;
    }
    let choices = cx.default_global::<HunkChoices>();
    if let Some(list) = choices.excluded.get_mut(file) {
        list.retain(|change| current.contains(change));
        if list.is_empty() {
            choices.excluded.remove(file);
            choices.seen.remove(file);
        } else {
            choices.seen.insert(file.to_path_buf(), current.to_vec());
        }
    }
}

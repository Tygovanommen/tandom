//! What the user changed in files through Tandom itself: a save in an editor tab or a diff, a
//! file made, pasted or deleted in the file tree. An agent can be at work in the same folders, and
//! git only sees that a file differs; this tells whose change it was.
//!
//! Kept in memory, for the turns that run now; [`Writes`] is the part of one turn, which goes on disk
//! when that turn is cut off ([`crate::turn_end`]). A change made in another program (an IDE next to
//! Tandom) is not in here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// A turn does not take longer than this.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum What {
    /// Its text as the user left it.
    Text(u64),
    /// Copied to here, a folder with all that is in it.
    Pasted,
    /// Deleted, a folder with all that was in it.
    Deleted,
}

static WRITES: Mutex<Option<HashMap<PathBuf, (Instant, What)>>> = Mutex::new(None);

/// FNV-1a: the same in every version of Tandom, which the standard library's does not promise.
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

fn note(path: &Path, what: What) {
    let now = Instant::now();
    let mut writes = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let writes = writes.get_or_insert_with(HashMap::new);
    writes.retain(|_, (at, _)| now.duration_since(*at) < KEEP);
    writes.insert(path.to_path_buf(), (now, what));
}

pub fn saved(path: &Path, text: &str) {
    note(path, What::Text(hash(text.as_bytes())));
}

pub fn pasted(path: &Path) {
    note(path, What::Pasted);
}

pub fn deleted(path: &Path) {
    note(path, What::Deleted);
}

/// What the user had to do with a file since some moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mine {
    No,
    /// They changed it, and it is different again now.
    Partly,
    /// It is as they left it.
    Last,
}

/// What the user did since some moment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Writes(HashMap<PathBuf, What>);

pub fn since(moment: Instant) -> Writes {
    let writes = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    Writes(writes.iter().flatten().filter(|(_, (at, _))| *at >= moment).map(|(path, (_, what))| (path.clone(), *what)).collect())
}

impl Writes {
    /// *blocking*. What the user did to `path`, against what is there now.
    pub fn of(&self, path: &Path) -> Mine {
        let at = |path: &Path| self.0.get(path).copied();
        // a folder counts for what is in it
        let found = at(path).or_else(|| path.ancestors().skip(1).find_map(|dir| at(dir).filter(|what| !matches!(what, What::Text(_)))));
        let there = path.symlink_metadata().is_ok();
        let last = match found {
            None => return Mine::No,
            Some(What::Text(text)) => std::fs::read(path).is_ok_and(|now| hash(&now) == text),
            Some(What::Pasted) => there,
            Some(What::Deleted) => !there,
        };
        if last {
            Mine::Last
        } else {
            Mine::Partly
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(path: &Path, moment: Instant) -> Mine {
        since(moment).of(path)
    }

    #[test]
    fn a_file_is_the_users_until_something_else_changes_it() {
        let dir = tempfile::tempdir().unwrap();
        let (file, other) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
        let before = Instant::now();
        std::fs::write(&file, "me\n").unwrap();
        saved(&file, "me\n");
        assert_eq!((of(&file, before), of(&other, before)), (Mine::Last, Mine::No));
        assert_eq!(of(&file, Instant::now()), Mine::No, "saved before that moment");
        std::fs::write(&file, "me\nagent\n").unwrap();
        assert_eq!(of(&file, before), Mine::Partly);
    }

    #[test]
    fn a_folder_counts_for_what_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let (gone, made) = (dir.path().join("gone"), dir.path().join("made"));
        let before = Instant::now();
        deleted(&gone);
        std::fs::create_dir(&made).unwrap();
        std::fs::write(made.join("x.txt"), "x").unwrap();
        pasted(&made);
        assert_eq!(of(&gone.join("deep/x.txt"), before), Mine::Last);
        assert_eq!(of(&made.join("x.txt"), before), Mine::Last);
        assert_eq!(of(&made.join("deleted.txt"), before), Mine::Partly);
    }
}

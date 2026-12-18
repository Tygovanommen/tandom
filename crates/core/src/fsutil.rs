//! Small file system checks that never follow a link at the path itself.

use std::fs;
use std::path::Path;

/// A real folder, not a link to one.
pub(crate) fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).map(|m| m.file_type().is_dir()).unwrap_or(false)
}

/// A real folder (not a link to one) with nothing in it.
pub(crate) fn is_empty_dir(dir: &Path) -> bool {
    is_real_dir(dir) && fs::read_dir(dir).map(|mut entries| entries.next().is_none()).unwrap_or(false)
}

/// True if `parent` has an entry called `name` in any letter case (macOS would treat
/// `login-42` and `LOGIN-42` as the same folder).
pub(crate) fn exists_ignore_case(parent: &Path, name: &str) -> bool {
    !names_ignoring_case(parent, name).is_empty()
}

/// True if `parent` has an entry called `name` in another letter case only.
pub(crate) fn exists_other_case(parent: &Path, name: &str) -> bool {
    names_ignoring_case(parent, name).iter().any(|n| n != name)
}

/// The names of the entries of `parent` that are `name` when letter case is ignored.
fn names_ignoring_case(parent: &Path, name: &str) -> Vec<String> {
    let wanted = name.to_lowercase();
    match fs::read_dir(parent) {
        Ok(entries) => {
            entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.to_lowercase() == wanted).collect()
        }
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_and_letter_case() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::create_dir(dir.join("Empty")).unwrap();
        fs::write(dir.join("file.txt"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("Empty"), dir.join("link")).unwrap();
        assert!(is_real_dir(&dir.join("Empty")) && is_empty_dir(&dir.join("Empty")));
        assert!(!is_real_dir(&dir.join("link")) && !is_empty_dir(&dir.join("link")) && !is_real_dir(&dir.join("file.txt")));
        assert!(!is_empty_dir(dir) && !is_real_dir(&dir.join("gone")));
        assert!(exists_ignore_case(dir, "empty") && exists_ignore_case(dir, "Empty") && !exists_ignore_case(dir, "other"));
        assert!(exists_other_case(dir, "empty") && !exists_other_case(dir, "Empty"));
    }
}

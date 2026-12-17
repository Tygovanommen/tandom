//! Listing folders and reading/writing text files for the file tree and editor.

use std::path::{Path, PathBuf};

use crate::api::{FileEntry, HIDDEN_NAMES, MAX_TEXT_BYTES};

/// The entries of one folder (not recursive): folders first, then files, each sorted by name
/// ignoring case. [`HIDDEN_NAMES`] are left out. A symlink to a folder counts as a folder.
/// An unreadable folder gives an empty list.
pub fn list_dir(path: &Path) -> Vec<FileEntry> {
    let Ok(read) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut out: Vec<FileEntry> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if HIDDEN_NAMES.contains(&name.as_str()) {
                return None;
            }
            let path = e.path();
            // is_dir() follows symlinks, so a linked folder shows as a folder
            Some(FileEntry { name, is_dir: path.is_dir(), path })
        })
        .collect();
    out.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
    out
}

/// Reads a UTF-8 text file. Errors (as a message for the user) on folders, binary files and
/// files over [`MAX_TEXT_BYTES`].
pub fn read_text(path: &Path) -> Result<String, String> {
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not read {shown}: {e}"))?;
    if meta.is_dir() {
        return Err(format!("{shown} is a folder"));
    }
    if meta.len() > MAX_TEXT_BYTES {
        let mb = |bytes: u64| bytes as f64 / 1024.0 / 1024.0;
        return Err(format!(
            "{shown} is too large to open ({:.1} MB, the limit is {:.0} MB)",
            mb(meta.len()),
            mb(MAX_TEXT_BYTES)
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read {shown}: {e}"))?;
    if bytes.contains(&0) {
        return Err(format!("{shown} is a binary file"));
    }
    String::from_utf8(bytes).map_err(|_| format!("{shown} is not a UTF-8 text file"))
}

/// Writes a text file, replacing its contents. The text goes to a temp file in the same folder
/// that is then moved over the target, so a crash never leaves a half-written file. On unix an
/// existing file keeps its permissions; a symlink keeps pointing at the (rewritten) file.
pub fn write_text(path: &Path, text: &str) -> Result<(), String> {
    // write through a symlink instead of replacing the link itself
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let err = |e: std::io::Error| format!("Could not write {}: {e}", path.display());
    let name = target.file_name().ok_or_else(|| format!("Could not write {}: not a file path", path.display()))?;
    let tmp: PathBuf = target.with_file_name(format!(".{}.{}.tmp", name.to_string_lossy(), std::process::id()));
    let result = (|| {
        use std::io::Write;
        // on disk before the rename: a power cut must not leave an empty file under the real name
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if let Ok(meta) = std::fs::metadata(&target) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(err)
}

/// True when the file at `path` no longer holds `expected`, the text last read from or written to
/// it: another program changed it, or it can no longer be read as text. A file that is gone has
/// not changed (writing it again loses nothing).
pub fn changed_on_disk(path: &Path, expected: &str) -> bool {
    match std::fs::read(path) {
        Ok(bytes) => bytes != expected.as_bytes(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Saves texts that have no other place to go (the unsaved editor tabs of a ticket folder that is
/// gone) as files in a new folder `<base>/<time>-<label>/`, named `<n>-<file name>` in the order
/// given. Returns that folder. Never replaces anything.
pub fn save_recovered_in(base: &Path, label: &str, files: &[(PathBuf, String)]) -> Result<PathBuf, String> {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let safe = |name: &str| -> String {
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect()
    };
    std::fs::create_dir_all(base).map_err(|e| format!("Could not create {}: {e}", base.display()))?;
    let mut dir = base.join(format!("{secs}-{}", safe(label)));
    let mut attempt = 1;
    // create_dir fails on a folder that exists: an earlier rescue is never written into
    while let Err(e) = std::fs::create_dir(&dir) {
        attempt += 1;
        if e.kind() != std::io::ErrorKind::AlreadyExists || attempt > 100 {
            return Err(format!("Could not create {}: {e}", dir.display()));
        }
        dir = base.join(format!("{secs}-{}-{attempt}", safe(label)));
    }
    for (n, (path, text)) in files.iter().enumerate() {
        let name = path.file_name().map(|f| safe(&f.to_string_lossy())).unwrap_or_else(|| "file".into());
        write_text(&dir.join(format!("{}-{name}", n + 1)), text)?;
    }
    Ok(dir)
}

/// The language id for syntax highlighting, by file extension; "text" when unknown.
pub fn language_for(path: &Path) -> &'static str {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name.ends_with(".blade.php") {
        return "html";
    }
    match name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("") {
        "php" => "php",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" => "typescript",
        "tsx" => "tsx",
        "json" => "json",
        "md" => "markdown",
        "css" | "scss" => "css",
        "html" | "htm" | "vue" => "html",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn list_dir_sorts_and_hides() {
        let dir = tempfile::tempdir().unwrap();
        for d in ["src", ".git", "node_modules", "vendor", ".idea", "Zed"] {
            fs::create_dir(dir.path().join(d)).unwrap();
        }
        for f in ["b.txt", "A.txt", ".env", ".DS_Store"] {
            fs::write(dir.path().join(f), "x").unwrap();
        }
        let listed = list_dir(dir.path());
        let names: Vec<_> = listed.iter().map(|e| (e.name.as_str(), e.is_dir)).collect();
        assert_eq!(names, [("src", true), ("Zed", true), (".env", false), ("A.txt", false), ("b.txt", false)]);
        assert_eq!(listed[0].path, dir.path().join("src"));
        assert!(list_dir(&dir.path().join("nope")).is_empty());
        assert!(list_dir(&dir.path().join("b.txt")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn list_dir_reports_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        fs::create_dir(p.join("real")).unwrap();
        fs::write(p.join("file"), "x").unwrap();
        symlink(p.join("real"), p.join("a-dir-link")).unwrap();
        symlink(p.join("file"), p.join("file-link")).unwrap();
        symlink(p.join("gone"), p.join("broken-link")).unwrap();
        let names: Vec<_> = list_dir(p).into_iter().map(|e| (e.name, e.is_dir)).collect();
        let expected =
            [("a-dir-link", true), ("real", true), ("broken-link", false), ("file", false), ("file-link", false)];
        assert_eq!(names, expected.map(|(n, d)| (n.to_string(), d)));
    }

    #[test]
    fn read_text_refuses_what_is_not_text() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        write_text(&f, "héllo\n").unwrap();
        assert_eq!(read_text(&f).unwrap(), "héllo\n");
        fs::write(&f, "").unwrap();
        assert_eq!(read_text(&f).unwrap(), "");

        fs::write(&f, [0xff, 0xfe, b'a']).unwrap();
        assert!(read_text(&f).unwrap_err().contains("not a UTF-8 text file"));
        fs::write(&f, b"abc\0def").unwrap();
        assert!(read_text(&f).unwrap_err().contains("binary"));
        assert!(read_text(dir.path()).unwrap_err().contains("is a folder"));
        assert!(read_text(&dir.path().join("nope")).unwrap_err().starts_with("Could not read"));

        let big = fs::File::create(&f).unwrap();
        big.set_len(MAX_TEXT_BYTES + 1).unwrap(); // sparse: no real 5 MB write
        assert!(read_text(&f).unwrap_err().contains("too large"));
        big.set_len(MAX_TEXT_BYTES).unwrap(); // at the limit it is read (and is all NUL bytes)
        assert!(read_text(&f).unwrap_err().contains("binary"));
    }

    #[test]
    fn write_text_replaces_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        write_text(&f, "one").unwrap();
        write_text(&f, "two").unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "two");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        // a missing parent folder is an error, and no temp file is left anywhere
        assert!(write_text(&dir.path().join("nope/a.txt"), "x").unwrap_err().starts_with("Could not write"));
        assert!(write_text(dir.path(), "x").is_err()); // target is a folder
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn write_text_keeps_permissions_and_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("run.sh");
        fs::write(&f, "old").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o750)).unwrap();
        write_text(&f, "new").unwrap();
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o750);

        let link = dir.path().join("link.sh");
        symlink(&f, &link).unwrap();
        write_text(&link, "via link").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&f).unwrap(), "via link");
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o750);
    }

    #[test]
    fn changed_on_disk_sees_what_another_program_did() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.php");
        write_text(&f, "<?php // mine\n").unwrap();
        assert!(!changed_on_disk(&f, "<?php // mine\n"));
        fs::write(&f, "<?php // theirs\n").unwrap();
        assert!(changed_on_disk(&f, "<?php // mine\n"));
        fs::write(&f, [0xff, 0x00]).unwrap();
        assert!(changed_on_disk(&f, "<?php // mine\n"), "no longer text");
        fs::remove_file(&f).unwrap();
        assert!(!changed_on_disk(&f, "<?php // mine\n"), "gone: saving again loses nothing");
        assert!(changed_on_disk(dir.path(), ""), "a folder now");
    }

    #[test]
    fn recovered_texts_get_a_folder_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("recovered");
        let files = [
            (PathBuf::from("/p/acme/T-1/backend/routes/api.php"), "<?php // unsaved\n".to_string()),
            (PathBuf::from("/p/acme/T-1/frontend/routes/api.php"), "other\n".to_string()),
        ];
        let first = save_recovered_in(&base, "T-1", &files).unwrap();
        assert_eq!(first.parent(), Some(base.as_path()));
        assert!(first.file_name().unwrap().to_string_lossy().ends_with("-T-1"));
        assert_eq!(fs::read_to_string(first.join("1-api.php")).unwrap(), "<?php // unsaved\n");
        assert_eq!(fs::read_to_string(first.join("2-api.php")).unwrap(), "other\n");
        // a second rescue (same second, same ticket) never writes into the first
        let second = save_recovered_in(&base, "T-1", &files[..1]).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read_dir(&first).unwrap().count(), 2);
        // odd names stay inside the folder
        let odd = save_recovered_in(&base, "../x y", &[(PathBuf::from(".."), "t".to_string())]).unwrap();
        assert_eq!(odd.parent(), Some(base.as_path()));
        assert_eq!(fs::read_to_string(odd.join("1-file")).unwrap(), "t");
    }

    #[test]
    fn languages() {
        let cases = [
            ("a.php", "php"),
            ("x/y/welcome.blade.php", "html"),
            ("a.js", "javascript"),
            ("a.mjs", "javascript"),
            ("a.cjs", "javascript"),
            ("a.ts", "typescript"),
            ("a.d.ts", "typescript"),
            ("a.tsx", "tsx"),
            ("package.json", "json"),
            ("README.MD", "markdown"),
            ("a.css", "css"),
            ("a.scss", "css"),
            ("a.html", "html"),
            ("a.htm", "html"),
            ("App.vue", "html"),
            ("Makefile", "text"),
            (".env", "text"),
            ("a.rs", "text"),
            ("php", "text"),
            ("", "text"),
        ];
        for (file, lang) in cases {
            assert_eq!(language_for(Path::new(file)), lang, "{file}");
        }
    }
}

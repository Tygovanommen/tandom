//! Copying files and folders (vendor/, node_modules/, .env) into a new worktree, and deleting a
//! ticket folder. Ported from the plugin's FileCloner.
//!
//! On macOS the copy uses `cp -c`, i.e. APFS clones: instant and no extra disk space until a file
//! changes. Deleting never follows a symlink: the link goes, its target stays.

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use wait_timeout::ChildExt;

/// How a copy was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// macOS `cp -c -R`.
    ApfsClone,
    /// Linux `cp -R --reflink=auto`.
    ReflinkOrCopy,
    /// A plain copy (`cp -R` on macOS, or the copy written in Rust).
    Copy,
}

/// A hung `cp` is killed after this long.
const CP_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// True if something is at `path`, also when it is a symlink whose target is gone.
pub fn exists_no_follow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Copies the file or folder `src` to `dst`.
///
/// Returns the method used, or `None` when nothing was copied because `src` is missing or `dst`
/// already exists (an existing target is never overwritten or merged into). A copy that fails
/// half-way is removed again.
pub fn copy(src: &Path, dst: &Path) -> Result<Option<Method>, String> {
    if !exists_no_follow(src) || exists_no_follow(dst) {
        return Ok(None);
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }

    if cfg!(target_os = "macos") {
        if run_cp(Path::new("/bin/cp"), &["-c", "-R"], src, dst) {
            return Ok(Some(Method::ApfsClone));
        }
        delete_quietly(dst);
        if run_cp(Path::new("/bin/cp"), &["-R"], src, dst) {
            return Ok(Some(Method::Copy));
        }
        delete_quietly(dst);
    } else if cfg!(target_os = "linux") {
        if run_cp(Path::new("cp"), &["-R", "--reflink=auto"], src, dst) {
            return Ok(Some(Method::ReflinkOrCopy));
        }
        delete_quietly(dst);
    }

    match plain_copy(src, dst) {
        Ok(()) => Ok(Some(Method::Copy)),
        Err(e) => {
            delete_quietly(dst); // no half-copied vendor/ or node_modules/
            Err(format!("Could not copy {} to {}: {e}", src.display(), dst.display()))
        }
    }
}

/// Runs `cp <flags> -- src dst`; output is discarded so a hung cp can't block past the timeout.
fn run_cp(program: &Path, flags: &[&str], src: &Path, dst: &Path) -> bool {
    let mut cmd = Command::new(program);
    cmd.args(flags).arg("--").arg(src).arg(dst).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    match child.wait_timeout(CP_TIMEOUT) {
        Ok(Some(status)) => status.success(),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            false
        }
    }
}

/// Recursive copy without external programs. Symlinks are copied as symlinks, never followed.
/// Fails if `dst` (or anything it would write) already exists.
pub fn plain_copy(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        copy_symlink(src, dst)
    } else if kind.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            plain_copy(&entry.path(), &dst.join(entry.file_name()))?;
        }
        // after the children, so a read-only folder can still be filled
        let _ = fs::set_permissions(dst, meta.permissions());
        Ok(())
    } else {
        if exists_no_follow(dst) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} already exists", dst.display())));
        }
        fs::copy(src, dst).map(|_| ())
    }
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(src)?, dst)
}

#[cfg(windows)]
fn copy_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    let target = fs::read_link(src)?;
    // Windows has two kinds of symlink; fs::metadata follows the link to see what it points at
    if fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false) {
        std::os::windows::fs::symlink_dir(target, dst)
    } else {
        std::os::windows::fs::symlink_file(target, dst)
    }
}

#[cfg(not(any(unix, windows)))]
fn copy_symlink(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "symlinks are not supported here"))
}

/// Recursively deletes a file or folder. Symlinks (and Windows junctions) inside it, or `path`
/// itself when it is one, are removed as links: what they point to is never entered or deleted.
/// A path that doesn't exist is fine.
pub fn delete_recursively(path: &Path) -> Result<(), String> {
    delete_inner(path).map_err(|e| format!("Could not delete {}: {e}", path.display()))
}

fn delete_inner(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let kind = meta.file_type();
    // on Windows is_symlink() is also true for junctions
    if kind.is_symlink() {
        return remove_link(path);
    }
    if !kind.is_dir() {
        return remove_file(path, &meta);
    }
    for entry in fs::read_dir(path)? {
        delete_inner(&entry?.path())?;
    }
    remove_dir(path, &meta)
}

/// Removes a symlink itself. Its permissions are never changed: that would change the target's.
pub(crate) fn remove_link(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        // a Windows directory symlink or junction is removed like an (empty) folder
        Err(e) if cfg!(windows) => fs::remove_dir(path).map_err(|_| e),
        Err(e) => Err(e),
    }
}

#[cfg(not(windows))]
fn remove_file(path: &Path, _meta: &fs::Metadata) -> io::Result<()> {
    fs::remove_file(path)
}

#[cfg(not(windows))]
fn remove_dir(path: &Path, _meta: &fs::Metadata) -> io::Result<()> {
    fs::remove_dir(path)
}

/// Windows refuses to delete read-only files (git's object files are read-only).
#[cfg(windows)]
fn remove_file(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    clear_read_only(path, meta);
    fs::remove_file(path)
}

#[cfg(windows)]
fn remove_dir(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    clear_read_only(path, meta);
    fs::remove_dir(path)
}

/// Only called for real files and folders, never for links (set_permissions follows links).
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)]
fn clear_read_only(path: &Path, meta: &fs::Metadata) {
    let mut perms = meta.permissions();
    if perms.readonly() {
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
}

/// [`delete_recursively`], ignoring errors (cleaning up after a failure).
pub fn delete_quietly(path: &Path) {
    let _ = delete_recursively(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn copies_a_file_and_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        write(&src.join(".env"), "APP_ENV=local\n");
        write(&src.join("vendor/acme/lib.php"), "<?php\n");

        assert!(copy(&src.join(".env"), &tmp.path().join("dst/.env")).unwrap().is_some());
        assert_eq!(fs::read_to_string(tmp.path().join("dst/.env")).unwrap(), "APP_ENV=local\n");

        let method = copy(&src.join("vendor"), &tmp.path().join("dst/vendor")).unwrap();
        assert!(method.is_some());
        assert_eq!(fs::read_to_string(tmp.path().join("dst/vendor/acme/lib.php")).unwrap(), "<?php\n");
    }

    #[test]
    fn missing_source_and_existing_target_copy_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("a.txt");
        let dst = tmp.path().join("b.txt");
        assert_eq!(copy(&src, &dst).unwrap(), None);
        assert!(!dst.exists());

        write(&src, "new");
        write(&dst, "mine");
        assert_eq!(copy(&src, &dst).unwrap(), None);
        assert_eq!(fs::read_to_string(&dst).unwrap(), "mine", "an existing target is never overwritten");

        // also a folder is not merged into an existing folder
        write(&tmp.path().join("srcdir/x"), "x");
        fs::create_dir(tmp.path().join("dstdir")).unwrap();
        assert_eq!(copy(&tmp.path().join("srcdir"), &tmp.path().join("dstdir")).unwrap(), None);
        assert!(!tmp.path().join("dstdir/x").exists());
        assert!(!tmp.path().join("dstdir/srcdir").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_keeps_symlinks_as_symlinks() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("node_modules");
        write(&src.join("x.js"), "x\n");
        fs::create_dir(src.join(".bin")).unwrap();
        symlink("../x.js", src.join(".bin/x")).unwrap();
        symlink("nowhere", src.join("dangling")).unwrap();

        // through cp
        let dst = tmp.path().join("via-cp");
        copy(&src, &dst).unwrap().unwrap();
        assert!(fs::symlink_metadata(dst.join(".bin/x")).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(dst.join(".bin/x")).unwrap(), Path::new("../x.js"));

        // and through the fallback written in Rust
        let dst = tmp.path().join("via-rust");
        plain_copy(&src, &dst).unwrap();
        assert_eq!(fs::read_to_string(dst.join("x.js")).unwrap(), "x\n");
        assert_eq!(fs::read_link(dst.join(".bin/x")).unwrap(), Path::new("../x.js"));
        assert_eq!(fs::read_link(dst.join("dangling")).unwrap(), Path::new("nowhere"));
    }

    #[test]
    fn plain_copy_refuses_an_existing_target() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("a/x"), "new");
        write(&tmp.path().join("b/x"), "mine");
        assert!(plain_copy(&tmp.path().join("a"), &tmp.path().join("b")).is_err());
        assert!(plain_copy(&tmp.path().join("a/x"), &tmp.path().join("b/x")).is_err());
        assert_eq!(fs::read_to_string(tmp.path().join("b/x")).unwrap(), "mine");
    }

    #[cfg(unix)]
    #[test]
    fn delete_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        write(&outside.join("precious.txt"), "keep\n");
        write(&outside.join("sub/deep.txt"), "keep\n");
        let ticket = tmp.path().join("T-1");
        write(&ticket.join(".idea/misc.xml"), "x");
        symlink(&outside, ticket.join("linked-dir")).unwrap();
        symlink(outside.join("precious.txt"), ticket.join("linked-file")).unwrap();
        symlink(&outside, ticket.join(".idea/nested-link")).unwrap();
        symlink("gone", ticket.join("dangling")).unwrap();

        delete_recursively(&ticket).unwrap();
        assert!(!exists_no_follow(&ticket), "ticket folder removed");
        assert_eq!(fs::read_to_string(outside.join("precious.txt")).unwrap(), "keep\n");
        assert!(outside.join("sub/deep.txt").is_file(), "symlink target kept");
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_symlink_removes_only_the_link() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        write(&outside.join("precious.txt"), "keep\n");
        let link = tmp.path().join("link");
        symlink(&outside, &link).unwrap();

        delete_recursively(&link).unwrap();
        assert!(!exists_no_follow(&link));
        assert!(outside.join("precious.txt").is_file());
    }

    #[test]
    fn delete_missing_path_is_fine_and_files_work() {
        let tmp = tempfile::tempdir().unwrap();
        delete_recursively(&tmp.path().join("nope")).unwrap();
        let f = tmp.path().join("f.txt");
        write(&f, "x");
        delete_recursively(&f).unwrap();
        assert!(!f.exists());
    }

    #[cfg(unix)]
    #[test]
    fn delete_removes_read_only_files() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("d/obj");
        write(&f, "x");
        fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
        delete_recursively(&tmp.path().join("d")).unwrap();
        assert!(!tmp.path().join("d").exists());
    }
}

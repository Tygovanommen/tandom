//! Listing folders and reading/writing text files for the file tree and editor.

use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Names never shown in the file tree.
pub const HIDDEN_NAMES: &[&str] = &[".git", "node_modules", "vendor", ".DS_Store", ".idea"];

/// Files larger than this are not opened in the editor.
pub const MAX_TEXT_BYTES: u64 = 5 * 1024 * 1024;

/// File extensions (lower case) shown as a picture instead of as text.
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "svg"];

/// File extensions (lower case) played as a video instead of read as text: what WebKit can play.
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "webm"];

/// Files larger than this (both sides together) are not shown side by side as pictures.
pub const MAX_IMAGE_DIFF_BYTES: u64 = 32 * 1024 * 1024;

/// Size and pixel dimensions of image data held in memory (a `git` version of a file).
pub fn image_info_from_bytes(bytes: &[u8]) -> ImageInfo {
    let dimensions = imagesize::blob_size(bytes).ok().map(|size| (size.width, size.height)).filter(|&(w, h)| w > 0 && h > 0);
    ImageInfo { dimensions, bytes: bytes.len() as u64 }
}

/// What the image viewer shows under a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInfo {
    /// Width and height in pixels; `None` when the header could not be read.
    pub dimensions: Option<(usize, usize)>,
    pub bytes: u64,
}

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

/// True when the extension of `path` is one of [`IMAGE_EXTENSIONS`] (any case).
pub fn is_image(path: &Path) -> bool {
    has_extension(path, IMAGE_EXTENSIONS)
}

/// True when the extension of `path` is one of [`VIDEO_EXTENSIONS`] (any case).
pub fn is_video(path: &Path) -> bool {
    has_extension(path, VIDEO_EXTENSIONS)
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| extensions.iter().any(|known| ext.eq_ignore_ascii_case(known)))
}

/// Size on disk and pixel dimensions of an image. Dimensions are read from the header only;
/// `None` when it is not understood (an SVG without a fixed size, a damaged file).
pub fn image_info(path: &Path) -> Result<ImageInfo, String> {
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not read {shown}: {e}"))?;
    if meta.is_dir() {
        return Err(format!("{shown} is a folder"));
    }
    let dimensions = imagesize::size(path).ok().map(|size| (size.width, size.height)).filter(|&(w, h)| w > 0 && h > 0);
    Ok(ImageInfo { dimensions, bytes: meta.len() })
}

/// Writes a text file, replacing its contents. The text goes to a temp file in the same folder
/// that is then moved over the target, so a crash never leaves a half-written file. On unix an
/// existing file keeps its permissions; a symlink keeps pointing at the (rewritten) file.
pub fn write_text(path: &Path, text: &str) -> Result<(), String> {
    write_bytes(path, text.as_bytes())
}

/// [`write_text`] for contents that need not be text.
pub fn write_bytes(path: &Path, contents: &[u8]) -> Result<(), String> {
    replace(path, contents, None)
}

/// [`write_text`] for a file only the user may read (it can hold keys), also when it was readable
/// for others before.
pub fn write_private(path: &Path, text: &str) -> Result<(), String> {
    replace(path, text.as_bytes(), Some(0o600))
}

/// Replaces the contents of `path` in one step. The file gets `mode`, else keeps its permissions.
fn replace(path: &Path, contents: &[u8], mode: Option<u32>) -> Result<(), String> {
    // write through a symlink instead of replacing the link itself
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let err = |e: std::io::Error| format!("Could not write {}: {e}", path.display());
    let name = target.file_name().ok_or_else(|| format!("Could not write {}: not a file path", path.display()))?;
    // a number of its own: two writes of one file at the same time must not share it
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp: PathBuf = target.with_file_name(format!(".{}.{}-{next}.tmp", name.to_string_lossy(), std::process::id()));
    let result = (|| {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let mode = mode.or_else(|| std::fs::metadata(&target).ok().map(|meta| meta.permissions().mode() & 0o7777));
        // never more open than the file it becomes, not even while it is written
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode.unwrap_or(0o666)).open(&tmp)?;
        // on disk before the rename: a power cut must not leave an empty file under the real name
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        if let Some(mode) = mode {
            // what the umask took off
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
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

/// Where a new file or folder called `name` goes in `dir`. As in PhpStorm the name may hold
/// folders ("Http/Kernel.php"), which are made as needed; it must stay inside `dir`.
pub fn new_entry_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim().trim_end_matches('/');
    if name.is_empty() {
        return Err("Enter a name.".into());
    }
    let rel = Path::new(name);
    let normal = rel.components().all(|c| matches!(c, std::path::Component::Normal(_)));
    if !normal || name.contains('\0') {
        return Err(format!("\"{name}\" is not a valid name."));
    }
    Ok(dir.join(rel))
}

/// Makes an empty file `name` in `dir` (see [`new_entry_path`]). Errors when it exists.
pub fn create_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = new_entry_path(dir, name)?;
    if crate::copy::exists_no_follow(&path) {
        return Err(format!("{} already exists.", name.trim()));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("Could not create {}: {e}", path.display()))?;
    Ok(path)
}

/// Makes the folder `name` in `dir` (see [`new_entry_path`]). Errors when it exists.
pub fn create_dir(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = new_entry_path(dir, name)?;
    if crate::copy::exists_no_follow(&path) {
        return Err(format!("{} already exists.", name.trim()));
    }
    std::fs::create_dir_all(&path).map_err(|e| format!("Could not create {}: {e}", path.display()))?;
    Ok(path)
}

/// The path a copy of `name` gets in `dir`: the name itself when that is free, else
/// "name copy.ext", "name copy 2.ext", … as Finder does. Folders keep dots in their name.
pub fn free_copy_name(dir: &Path, name: &str, is_dir: bool, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let first = dir.join(name);
    if !exists(&first) {
        return first;
    }
    let as_path = Path::new(name);
    let (stem, ext) = match (is_dir, as_path.file_stem(), as_path.extension()) {
        (false, Some(stem), Some(ext)) => (stem.to_string_lossy().into_owned(), format!(".{}", ext.to_string_lossy())),
        _ => (name.to_string(), String::new()),
    };
    (1..)
        .map(|n| if n == 1 { format!("{stem} copy{ext}") } else { format!("{stem} copy {n}{ext}") })
        .map(|candidate| dir.join(candidate))
        .find(|path| !exists(path))
        .expect("an endless range always has a free name")
}

/// Copies files and folders into `dir`, each under its own name or, when that is taken, a
/// "copy" name ([`free_copy_name`]). Returns the new paths. Stops at the first failure.
pub fn paste_into(dir: &Path, sources: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut made = Vec::new();
    for src in sources {
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.is_empty() || !crate::copy::exists_no_follow(src) {
            return Err(format!("{} no longer exists.", src.display()));
        }
        let is_dir = src.is_dir();
        if is_dir && dir.starts_with(src) {
            return Err(format!("{name} can not be pasted into itself."));
        }
        let target = free_copy_name(dir, &name, is_dir, crate::copy::exists_no_follow);
        match crate::copy::copy(src, &target)? {
            Some(_) => made.push(target),
            None => return Err(format!("Could not copy {name}.")),
        }
    }
    Ok(made)
}

/// Moves files and folders into `dir`, each under its own name. One that is in `dir` already
/// stays. When a name is taken nothing is moved, and nothing is ever replaced. Returns what was
/// moved (from, to), which can be a part of it when there is an error too.
pub fn move_into(dir: &Path, sources: &[PathBuf]) -> (Vec<(PathBuf, PathBuf)>, Option<String>) {
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    for src in sources.iter().filter(|src| src.parent() != Some(dir)) {
        let Some(name) = src.file_name().filter(|_| crate::copy::exists_no_follow(src)) else {
            return (Vec::new(), Some(format!("{} no longer exists.", src.display())));
        };
        let shown = name.to_string_lossy();
        if dir.starts_with(src) {
            return (Vec::new(), Some(format!("{shown} can not be moved into itself.")));
        }
        let target = dir.join(name);
        if crate::copy::exists_no_follow(&target) || moves.iter().any(|(_, to)| *to == target) {
            return (Vec::new(), Some(format!("Nothing was moved: {} already has a \"{shown}\".", dir.display())));
        }
        moves.push((src.clone(), target));
    }
    for (at, (src, target)) in moves.iter().enumerate() {
        if let Err(message) = move_one(src, target) {
            moves.truncate(at);
            return (moves, Some(message));
        }
    }
    (moves, None)
}

fn move_one(src: &Path, target: &Path) -> Result<(), String> {
    let failed = |why: String| format!("Could not move {} to {}: {why}", src.display(), target.display());
    // A rename replaces a file that is there: look again right before it.
    if crate::copy::exists_no_follow(target) {
        return Err(failed("something is there already".into()));
    }
    match std::fs::rename(src, target) {
        // Another disk: copy, then delete.
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => match crate::copy::copy(src, target)? {
            Some(_) => crate::copy::delete_recursively(src),
            None => Err(failed("it could not be copied".into())),
        },
        done => done.map_err(|e| failed(e.to_string())),
    }
}

/// Every language `language_for` can give, except "text". The app has a highlighter for each
/// (`crates/app/src/languages.rs`).
pub const LANGUAGES: &[&str] = &[
    "php", "javascript", "typescript", "tsx", "json", "markdown", "css", "html", "vue", "svelte", "astro", "bash", "yaml",
    "toml", "ini", "env", "xml", "sql", "graphql", "diff", "dockerfile", "make", "cmake", "rust", "go", "python", "ruby",
    "java", "kotlin", "swift", "c", "cpp", "csharp", "lua", "proto",
];

/// The language id for syntax highlighting, by file name; "text" when unknown.
pub fn language_for(path: &Path) -> &'static str {
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name == ".env" || name.starts_with(".env.") {
        return "env";
    }
    // `phpunit.xml.dist`, `config.yml.example`: the language of the real file
    let name = [".dist", ".example", ".sample"].iter().find_map(|end| name.strip_suffix(end)).unwrap_or(&name);
    if name.ends_with(".blade.php") {
        return "html";
    }
    match name {
        "dockerfile" | "containerfile" => return "dockerfile",
        "makefile" | "gnumakefile" => return "make",
        "cmakelists.txt" => return "cmake",
        "artisan" => return "php",
        "gemfile" | "rakefile" | "podfile" | "fastfile" | "brewfile" | "vagrantfile" => return "ruby",
        ".bashrc" | ".bash_profile" | ".bash_aliases" | ".profile" | ".zshrc" | ".zprofile" | ".zshenv" | ".envrc" => return "bash",
        ".editorconfig" | ".gitconfig" | ".gitmodules" | ".npmrc" => return "ini",
        ".prettierrc" | ".eslintrc" | ".babelrc" | ".stylelintrc" | "composer.lock" => return "json",
        "cargo.lock" | "poetry.lock" | "uv.lock" => return "toml",
        _ => {}
    }
    if name.starts_with("dockerfile.") {
        return "dockerfile";
    }
    match name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("") {
        "php" | "phtml" => "php",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "json" | "jsonc" | "json5" | "webmanifest" => "json",
        "md" | "mdx" | "markdown" => "markdown",
        "css" | "scss" | "less" => "css",
        "html" | "htm" | "erb" | "twig" => "html",
        // the app registers "vue" on top of the HTML grammar (`crates/app/src/vue.rs`)
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        "sh" | "bash" | "zsh" | "ksh" | "command" => "bash",
        "yml" | "yaml" => "yaml",
        "toml" => "toml",
        "ini" | "cfg" | "properties" => "ini",
        "env" => "env",
        "xml" | "svg" | "plist" | "xsd" | "xsl" | "xslt" | "xlf" | "xliff" | "wsdl" | "entitlements" | "csproj" | "iml" => "xml",
        "sql" => "sql",
        "graphql" | "gql" => "graphql",
        "diff" | "patch" => "diff",
        "dockerfile" => "dockerfile",
        "mk" => "make",
        "cmake" => "cmake",
        "rs" => "rust",
        "go" => "go",
        "py" | "pyi" => "python",
        "rb" | "rake" | "gemspec" => "ruby",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "cs" => "csharp",
        "lua" => "lua",
        "proto" => "proto",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn new_entries_stay_inside_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        assert_eq!(new_entry_path(base, " a.txt ").unwrap(), base.join("a.txt"));
        assert_eq!(new_entry_path(base, "Http/Kernel.php").unwrap(), base.join("Http/Kernel.php"));
        for bad in ["", "  ", "../x", "a/../../x", "/etc/passwd", "./x"] {
            assert!(new_entry_path(base, bad).is_err(), "{bad:?}");
        }

        let file = create_file(base, "Http/Kernel.php").unwrap();
        assert!(file.is_file());
        assert_eq!(create_file(base, "Http/Kernel.php").unwrap_err(), "Http/Kernel.php already exists.");
        let made = create_dir(base, "app/Models").unwrap();
        assert!(made.is_dir());
        assert!(create_dir(base, "app/Models").is_err());
        assert!(create_dir(base, "Http/Kernel.php").is_err());
    }

    #[test]
    fn copy_names_count_up() {
        let taken = |names: &'static [&'static str]| move |p: &Path| names.iter().any(|n| p == Path::new("/d").join(n));
        let name = |name: &str, is_dir: bool, names: &'static [&'static str]| {
            free_copy_name(Path::new("/d"), name, is_dir, taken(names)).file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(name("a.php", false, &[]), "a.php");
        assert_eq!(name("a.php", false, &["a.php"]), "a copy.php");
        assert_eq!(name("a.php", false, &["a.php", "a copy.php"]), "a copy 2.php");
        assert_eq!(name(".env", false, &[".env"]), ".env copy");
        assert_eq!(name("v1.2", true, &["v1.2"]), "v1.2 copy");
    }

    #[test]
    fn paste_copies_next_to_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        fs::create_dir_all(base.join("src/inner")).unwrap();
        fs::write(base.join("src/inner/a.txt"), "hi").unwrap();
        fs::write(base.join("b.txt"), "b").unwrap();

        let made = paste_into(base, &[base.join("b.txt"), base.join("src")]).unwrap();
        assert_eq!(made, [base.join("b copy.txt"), base.join("src copy")]);
        assert_eq!(fs::read_to_string(base.join("src copy/inner/a.txt")).unwrap(), "hi");

        let made = paste_into(&base.join("src/inner"), &[base.join("b.txt")]).unwrap();
        assert_eq!(made, [base.join("src/inner/b.txt")]);

        assert!(paste_into(&base.join("src/inner"), &[base.join("src")]).unwrap_err().contains("into itself"));
        assert!(paste_into(base, &[base.join("gone.txt")]).unwrap_err().contains("no longer exists"));
    }

    #[test]
    fn move_takes_files_and_folders_along_and_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        fs::create_dir_all(base.join("src/inner")).unwrap();
        fs::create_dir_all(base.join("to")).unwrap();
        fs::write(base.join("src/inner/a.txt"), "a").unwrap();
        fs::write(base.join("b.txt"), "b").unwrap();
        let to = base.join("to");

        let (moves, error) = move_into(&to, &[base.join("b.txt"), base.join("src")]);
        assert_eq!((moves.len(), error), (2, None));
        assert_eq!(moves[1], (base.join("src"), to.join("src")));
        assert_eq!(fs::read_to_string(to.join("src/inner/a.txt")).unwrap(), "a");
        assert!(!base.join("b.txt").exists() && !base.join("src").exists());

        // already there: stays
        assert_eq!(move_into(&to, &[to.join("b.txt")]), (vec![], None));
        // into itself
        assert!(move_into(&to.join("src/inner"), &[to.join("src")]).1.unwrap().contains("into itself"));

        // a taken name: nothing moves, not even the file that could
        fs::write(base.join("b.txt"), "other").unwrap();
        fs::write(base.join("free.txt"), "").unwrap();
        let (moves, error) = move_into(&to, &[base.join("free.txt"), base.join("b.txt")]);
        assert!(moves.is_empty() && error.unwrap().contains("already has"));
        assert!(base.join("free.txt").exists());
        assert_eq!(fs::read_to_string(to.join("b.txt")).unwrap(), "b");
        // two of the same name
        fs::write(to.join("src/free.txt"), "").unwrap();
        assert!(move_into(&to, &[base.join("free.txt"), to.join("src/free.txt")]).1.is_some());
    }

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
    fn videos_are_known_by_extension() {
        assert!(is_video(Path::new("a/demo.mp4")) && is_video(Path::new("demo.MOV")) && is_video(Path::new("x.webm")));
        assert!(!is_video(Path::new("mp4")) && !is_video(Path::new("a.mkv")) && !is_video(Path::new("a.gif")));
    }

    #[test]
    fn images_are_known_by_extension_and_measured() {
        assert!(is_image(Path::new("a/logo.PNG")) && is_image(Path::new("icon.svg")) && is_image(Path::new("x.jpeg")));
        assert!(!is_image(Path::new("a.txt")) && !is_image(Path::new("png")) && !is_image(Path::new("a.pdf")));

        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("dot.gif");
        // GIF89a header: 3 x 2 pixels
        fs::write(&f, [b'G', b'I', b'F', b'8', b'9', b'a', 3, 0, 2, 0, 0, 0, 0]).unwrap();
        assert_eq!(image_info(&f).unwrap(), ImageInfo { dimensions: Some((3, 2)), bytes: 13 });
        fs::write(&f, b"not a picture").unwrap();
        assert_eq!(image_info(&f).unwrap().dimensions, None);
        assert!(image_info(&dir.path().join("gone.png")).unwrap_err().starts_with("Could not read"));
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
            ("App.vue", "vue"),
            ("a.jsx", "javascript"),
            ("deploy.sh", "bash"),
            (".zshrc", "bash"),
            ("a.rs", "rust"),
            ("Cargo.toml", "toml"),
            ("Cargo.lock", "toml"),
            ("docker-compose.yml", "yaml"),
            ("Dockerfile", "dockerfile"),
            ("Dockerfile.dev", "dockerfile"),
            ("php.dockerfile", "dockerfile"),
            ("Makefile", "make"),
            (".env", "env"),
            (".env.example", "env"),
            (".editorconfig", "ini"),
            ("phpunit.xml.dist", "xml"),
            ("icon.svg", "xml"),
            ("dump.sql", "sql"),
            ("artisan", "php"),
            ("LICENSE", "text"),
            ("notes.txt", "text"),
            ("rs", "text"),
            ("php", "text"),
            ("", "text"),
        ];
        for (file, lang) in cases {
            assert_eq!(language_for(Path::new(file)), lang, "{file}");
            assert!(lang == "text" || LANGUAGES.contains(&lang), "{lang}");
        }
    }
}

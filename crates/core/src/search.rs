//! Search across the repos of a ticket: files by name (fuzzy) and text in files (literal).
//!
//! Both searches are bounded so a huge repo can not hang the app: the walk skips what git
//! ignores and the folders that hold generated or third-party files, stops after [`MAX_WALKED`] entries, and every
//! function has a `_cancellable` form that gives up as soon as a flag is set (the UI sets it
//! when the query changes). Nothing here panics; unreadable folders and files are skipped.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;

use ignore::WalkBuilder;
use regex::Regex;

use crate::api::HIDDEN_NAMES;

/// The walk of a root gives up after this many files and folders; the next root still gets its own.
pub const MAX_WALKED: usize = 60_000;
/// Folders nested deeper than this are not entered.
pub const MAX_DEPTH: usize = 32;
/// Files larger than this are not searched for text.
pub const MAX_TEXT_SEARCH_BYTES: u64 = 1024 * 1024;
/// Folder names that are never searched, on top of [`HIDDEN_NAMES`] and every dot-folder.
pub const SKIPPED_DIRS: &[&str] = &["dist", "build"];
/// Folders that are never searched, by path relative to the root.
pub const SKIPPED_PATHS: &[&str] = &["storage/framework"];
/// Longest preview line, in characters.
const PREVIEW_CHARS: usize = 160;

/// A file whose path matches the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHit {
    pub path: PathBuf,
    /// Index into the `roots` given to the search.
    pub root: usize,
    /// The path relative to its root, with `/` separators.
    pub rel: String,
    /// It is a folder ([`find_paths_cancellable`] and [`list_folder`] only).
    pub is_dir: bool,
    /// Higher is better.
    pub score: i32,
    /// Character indexes into `rel` of the matched characters, ascending (for highlighting).
    pub positions: Vec<usize>,
}

/// A line that contains the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextHit {
    pub path: PathBuf,
    /// Index into the `roots` given to the search.
    pub root: usize,
    /// The path relative to its root, with `/` separators.
    pub rel: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column of the match, in characters.
    pub column: usize,
    /// The line without its indentation, cut to a reasonable length around the match.
    pub preview: String,
    /// Where the match is in `preview`, as a byte range.
    pub preview_match: Range<usize>,
}

/// What kind of type a [`ClassHit`] is, for its row icon and ordering. All of these are found by
/// the same `class`-filter; the kind only colours the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassKind {
    Class,
    Interface,
    Trait,
    Enum,
    Struct,
    Type,
}

/// A type definition (a `class`, `interface`, `trait`, `enum`, `struct` or type alias) whose name
/// matches the query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassHit {
    pub path: PathBuf,
    /// Index into the `roots` given to the search.
    pub root: usize,
    /// The path relative to its root, with `/` separators.
    pub rel: String,
    /// The type's name.
    pub name: String,
    pub kind: ClassKind,
    /// 1-based line number of the definition.
    pub line: usize,
    /// 1-based column of the name, in characters.
    pub column: usize,
    /// Higher is better.
    pub score: i32,
    /// Character indexes into `name` of the matched characters, ascending (for highlighting).
    pub positions: Vec<usize>,
}

/// Files under `roots` whose relative path contains the characters of `query` in order
/// (ignoring case and spaces), best first, at most `limit`. Matches in the file name, at the
/// start of a word and next to each other rank higher. An empty query gives nothing.
pub fn find_files(roots: &[PathBuf], query: &str, limit: usize) -> Vec<FileHit> {
    find_files_cancellable(roots, query, limit, &AtomicBool::new(false))
}

/// [`find_files`] that stops early (returning what it has, unsorted work is dropped) once
/// `cancel` is set.
pub fn find_files_cancellable(roots: &[PathBuf], query: &str, limit: usize, cancel: &AtomicBool) -> Vec<FileHit> {
    find_entries(roots, query, limit, cancel, false)
}

/// [`find_files_cancellable`] that finds folders too.
pub fn find_paths_cancellable(roots: &[PathBuf], query: &str, limit: usize, cancel: &AtomicBool) -> Vec<FileHit> {
    find_entries(roots, query, limit, cancel, true)
}

/// Those of `files` that match `query` as in [`find_files`], best first, equally good ones in the
/// order they were in. An empty query keeps them all.
pub fn filter_files(files: &[FileHit], query: &str) -> Vec<FileHit> {
    let needle: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return files.to_vec();
    }
    let matching = files.iter().filter_map(|file| fuzzy_score(&needle, &file.rel).map(|(score, positions)| FileHit { score, positions, ..file.clone() }));
    let mut hits: Vec<FileHit> = matching.collect();
    hits.sort_by_key(|hit| std::cmp::Reverse(hit.score));
    hits
}

fn find_entries(roots: &[PathBuf], query: &str, limit: usize, cancel: &AtomicBool, folders: bool) -> Vec<FileHit> {
    let needle: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if needle.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    walk_entries(roots, cancel, MAX_DEPTH + 1, |root, path, rel, is_dir| {
        if is_dir && !folders {
            return true;
        }
        if let Some((score, positions)) = fuzzy_score(&needle, rel) {
            hits.push(FileHit { path: path.to_path_buf(), root, rel: rel.to_string(), is_dir, score, positions });
        }
        true
    });
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    hits.sort_by(|a, b| {
        b.score.cmp(&a.score).then(a.rel.len().cmp(&b.rel.len())).then(a.root.cmp(&b.root)).then(a.rel.cmp(&b.rel))
    });
    hits.truncate(limit);
    hits
}

/// What is directly in `folder` and would be searched: folders first, each in name order.
pub fn list_folder(folder: &Path) -> Vec<FileHit> {
    let mut hits = Vec::new();
    walk_entries(&[folder.to_path_buf()], &AtomicBool::new(false), 1, |root, path, rel, is_dir| {
        hits.push(FileHit { path: path.to_path_buf(), root, rel: rel.to_string(), is_dir, score: 0, positions: Vec::new() });
        true
    });
    // stable: the walk is in name order
    hits.sort_by_key(|hit| !hit.is_dir);
    hits
}

/// The files and folders to offer for a path typed so far. `base` is what the path is relative
/// to; `roots` are the folders that are searched.
///
/// Nothing typed: what is in the only root, or the roots themselves when there are more. A folder
/// (`src/`): what is in it. A folder and a part of a name (`src/us`): what matches inside that
/// folder. Anything else, or when that finds nothing: the best matches under all roots.
pub fn complete_path(base: &Path, roots: &[PathBuf], typed: &str, limit: usize, cancel: &AtomicBool) -> Vec<FileHit> {
    if typed.is_empty() {
        if let [root] = roots {
            return list_folder(root);
        }
        return roots
            .iter()
            .enumerate()
            .map(|(ix, root)| FileHit {
                path: root.clone(),
                root: ix,
                rel: root.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                is_dir: true,
                score: 0,
                positions: Vec::new(),
            })
            .collect();
    }
    if let Some(slash) = typed.rfind('/') {
        // with its slash, so that `/` is the disk's root and not nothing
        let (folder, name) = typed.split_at(slash + 1);
        let folder = base.join(folder);
        // not out of the ticket: `/` or `../` would search the whole disk
        let inside = !folder.components().any(|part| part == std::path::Component::ParentDir)
            && std::iter::once(base).chain(roots.iter().map(PathBuf::as_path)).any(|known| folder.starts_with(known));
        if inside && folder.is_dir() {
            let hits = if name.is_empty() { list_folder(&folder) } else { find_paths_cancellable(&[folder], name, limit, cancel) };
            if !hits.is_empty() || name.is_empty() {
                return hits;
            }
        }
    }
    find_paths_cancellable(roots, typed, limit, cancel)
}

/// Lines under `roots` that contain `query` (as typed, ignoring case), in walk order so hits of
/// one file are together; at most one hit per line and `limit` in total. Binary files and files
/// over [`MAX_TEXT_SEARCH_BYTES`] are skipped. A query of only white space gives nothing.
pub fn find_text(roots: &[PathBuf], query: &str, limit: usize) -> Vec<TextHit> {
    find_text_cancellable(roots, query, limit, &AtomicBool::new(false))
}

/// [`find_text`] that stops early once `cancel` is set.
pub fn find_text_cancellable(roots: &[PathBuf], query: &str, limit: usize, cancel: &AtomicBool) -> Vec<TextHit> {
    let needle = query.to_lowercase();
    if needle.trim().is_empty() || limit == 0 {
        return Vec::new();
    }
    let needle_chars = needle.chars().count();
    let mut hits = Vec::new();
    walk(roots, cancel, |root, path, rel| {
        let Some(text) = read_searchable(path) else {
            return true;
        };
        // Cheap check first: most files do not contain the query at all.
        if !contains_ignore_case(&text, &needle) {
            return true;
        }
        for (ix, line) in text.lines().enumerate() {
            let lower = line.to_lowercase();
            let Some(at) = lower.find(&needle) else {
                continue;
            };
            let start_char = lower[..at].chars().count();
            let (preview, preview_match) = preview_of(line, start_char, needle_chars);
            hits.push(TextHit {
                path: path.to_path_buf(),
                root,
                rel: rel.to_string(),
                line: ix + 1,
                column: start_char + 1,
                preview,
                preview_match,
            });
            if hits.len() >= limit {
                return false;
            }
        }
        true
    });
    hits
}

// ---------------------------------------------------------------------------------------------
// Classes
// ---------------------------------------------------------------------------------------------

/// Type definitions under `roots` whose name fuzzy-matches `query` (as [`find_files`] matches
/// paths), best first, at most `limit`. Only files of a known language are read; a definition is
/// recognised by a per-language regex (`class X`, `interface X`, `fn`-less `struct X`, …). An
/// empty query gives nothing.
pub fn find_classes(roots: &[PathBuf], query: &str, limit: usize) -> Vec<ClassHit> {
    find_classes_cancellable(roots, query, limit, &AtomicBool::new(false))
}

/// [`find_classes`] that stops early once `cancel` is set.
pub fn find_classes_cancellable(roots: &[PathBuf], query: &str, limit: usize, cancel: &AtomicBool) -> Vec<ClassHit> {
    let needle: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if needle.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    walk(roots, cancel, |root, path, rel| {
        let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
        let patterns = ext.as_deref().map(language_patterns).unwrap_or(&[]);
        if patterns.is_empty() {
            return true;
        }
        let Some(text) = read_searchable(path) else {
            return true;
        };
        for (ix, line) in text.lines().enumerate() {
            // The first pattern that matches wins, so a line is one definition at most.
            for pat in patterns {
                let Some(caps) = pat.re.captures(line) else {
                    continue;
                };
                let Some(name) = caps.name("name") else {
                    continue;
                };
                let Some((score, positions)) = fuzzy_score(&needle, name.as_str()) else {
                    break;
                };
                let kind = match pat.kind {
                    Kind::Fixed(kind) => kind,
                    Kind::FromKeyword => kind_from_keyword(caps.name("kw").map_or("", |kw| kw.as_str())),
                };
                hits.push(ClassHit {
                    path: path.to_path_buf(),
                    root,
                    rel: rel.to_string(),
                    name: name.as_str().to_string(),
                    kind,
                    line: ix + 1,
                    column: line[..name.start()].chars().count() + 1,
                    score,
                    positions,
                });
                break;
            }
        }
        true
    });
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    hits.sort_by(|a, b| {
        b.score.cmp(&a.score).then(a.name.len().cmp(&b.name.len())).then(a.root.cmp(&b.root)).then(a.rel.cmp(&b.rel)).then(a.line.cmp(&b.line))
    });
    hits.truncate(limit);
    hits
}

/// How a pattern's [`ClassKind`] is decided: a fixed one, or from the keyword it captured as `kw`
/// (so `class|interface|trait|…` in one regex each keep their own kind).
enum Kind {
    Fixed(ClassKind),
    FromKeyword,
}

/// One definition regex of a language. The regex must capture the type name as `name`, and the
/// keyword as `kw` when [`Kind::FromKeyword`].
struct ClassPattern {
    re: &'static LazyLock<Regex>,
    kind: Kind,
}

fn kind_from_keyword(keyword: &str) -> ClassKind {
    match keyword {
        "interface" | "protocol" => ClassKind::Interface,
        "trait" => ClassKind::Trait,
        "enum" => ClassKind::Enum,
        "struct" | "union" => ClassKind::Struct,
        // `record`, `object`, `module` and anything else read as a class.
        _ => ClassKind::Class,
    }
}

macro_rules! pattern {
    ($name:ident, $src:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($src).unwrap());
    };
}

pattern!(PHP_TYPE, r"\b(?P<kw>class|interface|trait|enum)\s+(?P<name>[A-Za-z_]\w*)");
pattern!(JS_TYPE, r"\b(?P<kw>class|interface|enum)\s+(?P<name>[A-Za-z_$][\w$]*)");
pattern!(TS_ALIAS, r"\btype\s+(?P<name>[A-Za-z_$][\w$]*)\s*[=<]");
pattern!(RS_TYPE, r"\b(?P<kw>struct|enum|trait|union)\s+(?P<name>[A-Za-z_]\w*)");
pattern!(RS_ALIAS, r"\btype\s+(?P<name>[A-Za-z_]\w*)");
pattern!(PY_CLASS, r"\bclass\s+(?P<name>[A-Za-z_]\w*)");
pattern!(GO_TYPE, r"\btype\s+(?P<name>[A-Za-z_]\w*)\s+(?P<kw>struct|interface)\b");
pattern!(JVM_TYPE, r"\b(?P<kw>class|interface|enum|record|object|protocol)\s+(?P<name>[A-Za-z_]\w*)");
pattern!(RB_TYPE, r"\b(?P<kw>class|module)\s+(?P<name>[A-Z]\w*)");
pattern!(C_TYPE, r"\b(?P<kw>class|struct|enum|union)\s+(?P<name>[A-Za-z_]\w*)");

const PHP_PATS: &[ClassPattern] = &[ClassPattern { re: &PHP_TYPE, kind: Kind::FromKeyword }];
const JS_PATS: &[ClassPattern] =
    &[ClassPattern { re: &JS_TYPE, kind: Kind::FromKeyword }, ClassPattern { re: &TS_ALIAS, kind: Kind::Fixed(ClassKind::Type) }];
const RS_PATS: &[ClassPattern] =
    &[ClassPattern { re: &RS_TYPE, kind: Kind::FromKeyword }, ClassPattern { re: &RS_ALIAS, kind: Kind::Fixed(ClassKind::Type) }];
const PY_PATS: &[ClassPattern] = &[ClassPattern { re: &PY_CLASS, kind: Kind::Fixed(ClassKind::Class) }];
const GO_PATS: &[ClassPattern] = &[ClassPattern { re: &GO_TYPE, kind: Kind::FromKeyword }];
const JVM_PATS: &[ClassPattern] = &[ClassPattern { re: &JVM_TYPE, kind: Kind::FromKeyword }];
const RB_PATS: &[ClassPattern] = &[ClassPattern { re: &RB_TYPE, kind: Kind::FromKeyword }];
const C_PATS: &[ClassPattern] = &[ClassPattern { re: &C_TYPE, kind: Kind::FromKeyword }];

/// The definition patterns for a file extension, or nothing for a language we do not read.
fn language_patterns(ext: &str) -> &'static [ClassPattern] {
    match ext {
        "php" => PHP_PATS,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => JS_PATS,
        "rs" => RS_PATS,
        "py" | "pyi" => PY_PATS,
        "go" => GO_PATS,
        "java" | "kt" | "kts" | "scala" | "swift" | "cs" => JVM_PATS,
        "rb" => RB_PATS,
        "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "hh" => C_PATS,
        _ => &[],
    }
}

// ---------------------------------------------------------------------------------------------
// Symbols: where a name is defined and used
// ---------------------------------------------------------------------------------------------

// This reads text, it does not understand the code: a name is found wherever it is written as a
// definition, also when that is another class's method of the same name. What git ignores (vendor/,
// node_modules/) is not searched.

/// Languages that call each other's code, by file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Php,
    Js,
    Rust,
    Python,
    Go,
    Jvm,
    Ruby,
    C,
}

fn family(path: &Path) -> Option<Family> {
    Some(match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "php" => Family::Php,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" | "astro" => Family::Js,
        "rs" => Family::Rust,
        "py" | "pyi" => Family::Python,
        "go" => Family::Go,
        "java" | "kt" | "kts" | "scala" | "swift" | "cs" => Family::Jvm,
        "rb" => Family::Ruby,
        "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "hh" => Family::C,
        _ => return None,
    })
}

/// What a line that defines `NAME` looks like. The name is the group `name`.
fn definition_patterns(family: Family) -> &'static [&'static str] {
    match family {
        Family::Php => &[
            r"\b(?:class|interface|trait|enum)\s+NAME\b",
            r"\bfunction\s+&?\s*NAME\s*\(",
            r"\bconst\s+(?:[?\w|\\]+\s+)?NAME\s*=",
            r"^\s*case\s+NAME\s*[=;]",
            r"\bdefine\(\s*['\x22]NAME['\x22]",
            r"\b(?:public|protected|private|readonly|static|var)\b[^=;(]*\$NAME\b",
        ],
        Family::Js => &[
            r"\b(?:class|interface|enum|namespace)\s+NAME\b",
            r"\btype\s+NAME\s*[=<]",
            r"\bfunction\s*\*?\s*NAME\s*[(<]",
            r"\b(?:const|let|var)\s+NAME\b",
            // a method, and a function in an object
            r"^\s*(?:(?:public|private|protected|static|async|override|abstract|get|set)\s+)*[*#]?NAME\s*(?:<[^>]*>)?\([^;(]*\)\s*(?::[^={]+)?\{",
            r"^\s*NAME\s*:\s*(?:async\s*)?(?:function\b|\([^)]*\)\s*=>)",
        ],
        Family::Rust => &[
            r"\b(?:struct|enum|trait|union|type|mod|fn)\s+NAME\b",
            r"\b(?:const|static)\s+(?:mut\s+)?NAME\s*:",
            r"\bmacro_rules!\s+NAME\b",
        ],
        Family::Python => &[r"\b(?:class|def)\s+NAME\b", r"^NAME\s*(?::[^=]+)?=[^=]"],
        Family::Go => &[r"^func\s+(?:\([^)]*\)\s*)?NAME\s*[(\[]", r"\btype\s+NAME\b", r"^\s*(?:const|var)\s+NAME\b"],
        Family::Jvm => &[
            r"\b(?:class|interface|enum|record|object|protocol|struct|typealias)\s+NAME\b",
            r"\b(?:fun|func|def)\s+(?:<[^>]*>\s*)?(?:\w+\.)?NAME\b",
            r"^\s*(?:(?:public|private|protected|internal|static|final|abstract|override|async|virtual|synchronized)\s+)+[\w<>\[\],.? ]+\s+NAME\s*\(",
        ],
        Family::Ruby => &[r"\b(?:class|module)\s+NAME\b", r"\bdef\s+(?:self\.)?NAME"],
        Family::C => &[
            r"\b(?:class|struct|enum|union)\s+NAME\b[^;]*$",
            r"^[A-Za-z_][\w\s*&:<>,]*[\s*&:]NAME\s*\([^;]*$",
            r"^\s*#\s*define\s+NAME\b",
        ],
    }
}

/// A name that can be looked up: a word of at least two characters that is no number.
pub fn is_symbol(name: &str) -> bool {
    name.chars().count() > 1
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether nothing next to `line[at..end]` makes it a part of a longer name.
fn is_whole_word(line: &str, at: usize, end: usize) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    !line[..at].chars().next_back().is_some_and(word) && !line[end..].chars().next().is_some_and(word)
}

/// The first place in `line` where `name` stands by itself, as a byte offset.
fn whole_word(line: &str, name: &str) -> Option<usize> {
    line.match_indices(name).map(|(at, _)| at).find(|at| is_whole_word(line, *at, at + name.len()))
}

fn is_comment(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "/*", "* ", "<!--"].iter().any(|mark| line.starts_with(mark))
}

fn symbol_hit(path: &Path, root: usize, rel: &str, line_ix: usize, line: &str, at: usize, name: &str) -> TextHit {
    let start = line[..at].chars().count();
    let (preview, preview_match) = preview_of(line, start, name.chars().count());
    TextHit { path: path.to_path_buf(), root, rel: rel.to_string(), line: line_ix + 1, column: start + 1, preview, preview_match }
}

/// Where `name`, written in the file `from`, is defined: in `from` itself first, then in its
/// repo, then in the others. Only files of the same language (or one that shares its code, as
/// TypeScript and Vue do) are read; nothing for a language we do not know.
pub fn find_definitions(roots: &[PathBuf], name: &str, from: &Path, cancel: &AtomicBool) -> Vec<TextHit> {
    let Some(kind) = family(from).filter(|_| is_symbol(name)) else {
        return Vec::new();
    };
    let named = format!("(?P<name>{})", regex::escape(name));
    let patterns: Vec<Regex> = definition_patterns(kind).iter().filter_map(|p| Regex::new(&p.replace("NAME", &named)).ok()).collect();
    let mut hits = Vec::new();
    walk(roots, cancel, |root, path, rel| {
        if family(path) != Some(kind) {
            return true;
        }
        let Some(text) = read_searchable(path).filter(|text| text.contains(name)) else {
            return true;
        };
        for (ix, line) in text.lines().enumerate().filter(|(_, line)| line.contains(name) && !is_comment(line)) {
            let found = patterns.iter().find_map(|p| p.captures(line)?.name("name").map(|m| m.start()));
            if let Some(at) = found.filter(|at| is_whole_word(line, *at, at + name.len())) {
                hits.push(symbol_hit(path, root, rel, ix, line, at, name));
            }
        }
        true
    });
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let home = roots.iter().position(|root| from.starts_with(root));
    // stable: the rest stays in the order of the walk
    hits.sort_by_key(|hit| (hit.path != from, Some(hit.root) != home));
    hits
}

/// The lines under `roots` that hold `name` as a word of its own, upper and lower case as given,
/// in walk order; at most `limit`.
pub fn find_usages(roots: &[PathBuf], name: &str, limit: usize, cancel: &AtomicBool) -> Vec<TextHit> {
    let mut hits = Vec::new();
    if name.trim().is_empty() || limit == 0 {
        return hits;
    }
    walk(roots, cancel, |root, path, rel| {
        let Some(text) = read_searchable(path).filter(|text| text.contains(name)) else {
            return true;
        };
        for (ix, line) in text.lines().enumerate() {
            if let Some(at) = whole_word(line, name) {
                hits.push(symbol_hit(path, root, rel, ix, line, at, name));
                if hits.len() >= limit {
                    return false;
                }
            }
        }
        true
    });
    hits
}

// ---------------------------------------------------------------------------------------------
// Walking
// ---------------------------------------------------------------------------------------------

fn skip_dir(name: &str, rel: &str) -> bool {
    name.starts_with('.') || HIDDEN_NAMES.contains(&name) || SKIPPED_DIRS.contains(&name) || SKIPPED_PATHS.contains(&rel)
}

fn skip_file(name: &str) -> bool {
    HIDDEN_NAMES.contains(&name)
}

/// Calls `visit(root index, path, relative path)` for every file under the roots, in name order.
/// Stops when `visit` returns false, `cancel` is set; a root ends at [`MAX_WALKED`]. In a git repo
/// what git ignores is not entered (`target/`, `coverage/`, …), as in ripgrep; the skipped names
/// above apply everywhere. Links to folders are not followed (no cycles, and nothing outside the
/// roots).
fn walk(roots: &[PathBuf], cancel: &AtomicBool, mut visit: impl FnMut(usize, &Path, &str) -> bool) {
    walk_entries(roots, cancel, MAX_DEPTH + 1, |root, path, rel, is_dir| is_dir || visit(root, path, rel));
}

/// [`walk`] that visits the folders too (the last argument tells), `max_depth` levels deep.
fn walk_entries(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    max_depth: usize,
    mut visit: impl FnMut(usize, &Path, &str, bool) -> bool,
) {
    for (root_ix, root) in roots.iter().enumerate() {
        let mut walked = 0usize;
        let filter_root = root.clone();
        let entries = WalkBuilder::new(root)
            // Dot-files are searched (.env), dot-folders are not: `skip_dir` decides.
            .hidden(false)
            // Only what git ignores, not ripgrep's own .ignore files.
            .ignore(false)
            .follow_links(false)
            .max_depth(Some(max_depth))
            .sort_by_file_name(|a, b| a.cmp(b))
            .filter_entry(move |entry| {
                if entry.depth() == 0 || !entry.file_type().is_some_and(|kind| kind.is_dir()) {
                    return true;
                }
                let name = entry.file_name().to_string_lossy();
                !skip_dir(&name, &rel_path(&filter_root, entry.path()))
            })
            .build();
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let Ok(entry) = entry else {
                continue;
            };
            if entry.depth() == 0 {
                continue;
            }
            walked += 1;
            if walked > MAX_WALKED {
                break;
            }
            let Some(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                if !visit(root_ix, path, &rel_path(root, path), true) {
                    return;
                }
                continue;
            }
            if !(kind.is_file() || (kind.is_symlink() && path.is_file())) || skip_file(&entry.file_name().to_string_lossy()) {
                continue;
            }
            if !visit(root_ix, path, &rel_path(root, path), false) {
                return;
            }
        }
    }
}

/// `path` relative to `root`, with `/` separators.
fn rel_path(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

// ---------------------------------------------------------------------------------------------
// Fuzzy matching
// ---------------------------------------------------------------------------------------------

const SCORE_MATCH: i32 = 16;
const SCORE_CONSECUTIVE: i32 = 28;
const SCORE_WORD_START: i32 = 20;
const SCORE_IN_NAME: i32 = 12;
const SCORE_GAP: i32 = -1;
const SCORE_NAME_CONTAINS: i32 = 60;
const SCORE_NAME_PREFIX: i32 = 40;
const SCORE_NAME_EXACT: i32 = 80;
const NEG: i32 = i32::MIN / 2;

/// Scores `rel` against the lowercased query characters. `None` when the characters do not
/// occur in order. Returns the score and the matched character positions.
fn fuzzy_score(needle: &[char], rel: &str) -> Option<(i32, Vec<usize>)> {
    let original: Vec<char> = rel.chars().collect();
    let hay: Vec<char> = original.iter().map(|c| lower(*c)).collect();
    let (n, m) = (needle.len(), hay.len());
    if n > m || !is_subsequence(needle, &hay) {
        return None;
    }
    let name_start = hay.iter().rposition(|c| *c == '/').map_or(0, |ix| ix + 1);

    // What a match at position j is worth on its own.
    let bonus = |j: usize| -> i32 {
        let mut score = SCORE_MATCH;
        if j >= name_start {
            score += SCORE_IN_NAME;
        }
        let word_start = j == 0
            || matches!(hay[j - 1], '/' | '_' | '-' | '.' | ' ')
            || (original[j].is_uppercase() && original[j - 1].is_lowercase());
        if word_start {
            score += SCORE_WORD_START;
        }
        score
    };

    // ends[i][j]: best score with needle[..=i] matched and needle[i] at hay[j].
    // best[i][j]: best score with needle[..=i] matched somewhere in hay[..=j].
    let mut ends = vec![NEG; n * m];
    let mut best = vec![NEG; n * m];
    for i in 0..n {
        let mut running = NEG;
        for j in 0..m {
            let mut here = NEG;
            if needle[i] == hay[j] {
                if i == 0 {
                    // Characters before the first match cost a little, so earlier is better.
                    here = bonus(j) + SCORE_GAP * (j.min(20) as i32);
                } else if j > 0 {
                    let after_gap = best[(i - 1) * m + j - 1];
                    let consecutive = ends[(i - 1) * m + j - 1];
                    if after_gap > NEG {
                        here = after_gap + bonus(j);
                    }
                    if consecutive > NEG {
                        here = here.max(consecutive + SCORE_MATCH + SCORE_CONSECUTIVE + if j >= name_start { SCORE_IN_NAME } else { 0 });
                    }
                }
            }
            ends[i * m + j] = here;
            running = if running > NEG { (running + SCORE_GAP).max(here) } else { here };
            best[i * m + j] = running;
        }
    }
    let mut score = best[n * m - 1];
    if score <= NEG {
        return None;
    }

    // Walk back to find which characters were matched.
    let mut positions = vec![0usize; n];
    let mut j = m;
    for i in (0..n).rev() {
        // The best end position for needle[i] at or before j - 1.
        let mut pick = None;
        let mut pick_score = NEG;
        for k in (0..j).rev() {
            let candidate = ends[i * m + k];
            if candidate <= NEG {
                continue;
            }
            // Later positions lose one point per skipped character, as in `best`.
            let adjusted = candidate + SCORE_GAP * ((j - 1 - k) as i32);
            if adjusted > pick_score {
                pick_score = adjusted;
                pick = Some(k);
            }
        }
        let k = pick?;
        positions[i] = k;
        j = k;
    }

    // Bonuses for the file name as a whole.
    let name = &hay[name_start..];
    if !needle.contains(&'/') {
        if let Some(at) = find_slice(name, needle) {
            score += SCORE_NAME_CONTAINS;
            if at == 0 {
                score += SCORE_NAME_PREFIX;
                let stem_len = name.iter().position(|c| *c == '.').unwrap_or(name.len());
                if needle.len() == name.len() || needle.len() == stem_len {
                    score += SCORE_NAME_EXACT;
                }
            }
            // Highlight the contiguous run in the name: it is what earned the bonus.
            positions = (name_start + at..name_start + at + n).collect();
        }
    }
    // Shorter paths first among equals.
    score -= (m as i32) / 8;
    Some((score, positions))
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_subsequence(needle: &[char], hay: &[char]) -> bool {
    let mut rest = needle.iter();
    let mut next = rest.next();
    for c in hay {
        match next {
            Some(want) if want == c => next = rest.next(),
            Some(_) => {}
            None => break,
        }
    }
    next.is_none()
}

fn find_slice(hay: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

// ---------------------------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------------------------

/// The text of a file worth searching, or `None` for folders, big files and binary files.
fn read_searchable(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_TEXT_SEARCH_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// `needle` must be lowercase already.
fn contains_ignore_case(text: &str, needle: &str) -> bool {
    if text.is_ascii() && needle.is_ascii() {
        let (hay, needle) = (text.as_bytes(), needle.as_bytes());
        if needle.len() > hay.len() {
            return false;
        }
        let first = needle[0];
        return hay
            .windows(needle.len())
            .any(|w| w[0].to_ascii_lowercase() == first && w.iter().zip(needle).all(|(a, b)| a.to_ascii_lowercase() == *b));
    }
    text.to_lowercase().contains(needle)
}

/// Cuts `line` down to something that fits a result row and says where the match is in it.
/// `start` and `len` are in characters.
fn preview_of(line: &str, start: usize, len: usize) -> (String, Range<usize>) {
    let chars: Vec<char> = line.chars().collect();
    let total = chars.len();
    let start = start.min(total);
    let end = (start + len).min(total);
    // Drop the indentation, but never part of the match.
    let indent = chars.iter().take_while(|c| c.is_whitespace()).count().min(start);
    // When the match is far to the right, start a little before it.
    let mut from = indent;
    if end.saturating_sub(from) > PREVIEW_CHARS {
        from = start.saturating_sub(20).max(indent);
    } else if end - from > PREVIEW_CHARS * 3 / 4 {
        from = start.saturating_sub(PREVIEW_CHARS / 2).max(indent);
    }
    let to = (from + PREVIEW_CHARS).min(total).max(end.min(from + PREVIEW_CHARS));
    let mut preview = String::new();
    let mut range = 0..0;
    if from > indent {
        preview.push('…');
    }
    for (ix, c) in chars.iter().enumerate().take(to).skip(from) {
        if ix == start {
            range.start = preview.len();
        }
        if ix == end {
            range.end = preview.len();
        }
        preview.push(if *c == '\t' { ' ' } else { *c });
    }
    if start >= to {
        range.start = preview.len();
    }
    if end >= to {
        range.end = preview.len();
    }
    let trimmed = preview.trim_end().len();
    preview.truncate(trimmed.max(range.end));
    if to < total {
        preview.push('…');
    }
    (preview, range)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let file = root.join(rel);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    /// Two roots shaped like a Laravel backend and a Nuxt frontend.
    fn fixture() -> (tempfile::TempDir, Vec<PathBuf>) {
        let tmp = tempfile::tempdir().unwrap();
        let backend = tmp.path().join("backend");
        let frontend = tmp.path().join("frontend");
        write(&backend, "app/Http/Controllers/LoginController.php", "<?php\nclass LoginController\n{\n    public function store() {}\n}\n");
        write(&backend, "app/Http/Controllers/LogoutController.php", "<?php\nclass LogoutController {}\n");
        write(&backend, "app/Models/User.php", "<?php\nclass User { /* login name */ }\n");
        write(&backend, "routes/api.php", "<?php\nRoute::post('/login', [LoginController::class, 'store']);\n");
        write(&backend, "composer.json", "{\"name\": \"acme/backend\"}\n");
        write(&backend, ".env", "APP_NAME=acme\n");
        write(&backend, "vendor/laravel/Login.php", "<?php // login\n");
        write(&backend, ".git/config", "login\n");
        write(&backend, "storage/framework/views/login.php", "login\n");
        write(&backend, "storage/logs/laravel.log", "nothing here\n");
        write(&backend, "public/build/login.js", "login\n");
        write(&frontend, "pages/login.vue", "<template>\n  <form @submit.prevent=\"login\">Login</form>\n</template>\n");
        write(&frontend, "composables/useAuth.ts", "export function useAuth() {\n  const login = async () => {}\n}\n");
        write(&frontend, "nuxt.config.ts", "export default defineNuxtConfig({})\n");
        write(&frontend, "node_modules/vue/login.js", "login\n");
        write(&frontend, ".nuxt/login.js", "login\n");
        write(&frontend, ".output/login.js", "login\n");
        write(&frontend, "dist/login.js", "login\n");
        (tmp, vec![backend, frontend])
    }

    fn rels(hits: &[FileHit]) -> Vec<&str> {
        hits.iter().map(|h| h.rel.as_str()).collect()
    }

    #[test]
    fn finds_files_in_all_roots_and_skips_excluded_folders() {
        let (_tmp, roots) = fixture();
        let hits = find_files(&roots, "login", 50);
        let found = rels(&hits);
        assert!(found.contains(&"app/Http/Controllers/LoginController.php"), "{found:?}");
        assert!(found.contains(&"pages/login.vue"), "{found:?}");
        for hit in &hits {
            for skipped in ["vendor", "node_modules", ".git", ".nuxt", ".output", "dist", "build", "storage/framework"] {
                assert!(!hit.rel.split('/').any(|part| part == skipped) && !hit.rel.contains(skipped), "{}", hit.rel);
            }
        }
        assert_eq!(hits.iter().find(|h| h.rel == "pages/login.vue").map(|h| h.root), Some(1));
        assert!(hits.iter().all(|h| h.path == roots[h.root].join(&h.rel)));
    }

    #[test]
    fn a_path_is_completed_by_browsing_and_by_searching() {
        let (tmp, roots) = fixture();
        let complete = |roots: &[PathBuf], typed: &str| complete_path(tmp.path(), roots, typed, 30, &AtomicBool::new(false));
        // nothing typed: the repos, or what is in the only one, folders first and no node_modules
        assert_eq!(rels(&complete(&roots, "")), ["backend", "frontend"]);
        assert_eq!(rels(&complete(&roots[1..], "")), ["composables", "pages", "nuxt.config.ts"]);
        // into a folder, and a name in it
        let inside = complete(&roots, "frontend/");
        assert_eq!(rels(&inside), ["composables", "pages", "nuxt.config.ts"]);
        assert!(inside[0].is_dir && !inside[2].is_dir);
        assert_eq!(complete(&roots, "backend/app/us")[0].path, roots[0].join("app/Models/User.php"));
        // a path relative to a repo is found too, and folders by name
        assert_eq!(complete(&roots, "routes/api")[0].path, roots[0].join("routes/api.php"));
        assert!(complete(&roots, "models").iter().any(|hit| hit.is_dir && hit.rel == "app/Models"));
        // never out of the ticket
        for typed in ["/", "../", "/etc/", "backend/../../"] {
            assert!(complete(&roots, typed).iter().all(|hit| roots.iter().any(|root| hit.path.starts_with(root))), "{typed}");
        }
        // searching files still gives only files
        assert!(find_files(&roots, "models", 30).iter().all(|hit| !hit.is_dir));
    }

    #[test]
    fn file_name_matches_rank_above_path_matches() {
        let (_tmp, roots) = fixture();
        // "user" is the whole name of User.php and scattered in useAuth.ts / Controllers.
        let hits = find_files(&roots, "user", 10);
        assert_eq!(hits[0].rel, "app/Models/User.php", "{:?}", rels(&hits));
        // An exact stem beats a longer name that starts the same.
        let hits = find_files(&roots, "login", 10);
        assert_eq!(hits[0].rel, "pages/login.vue", "{:?}", rels(&hits));
        assert_eq!(hits[1].rel, "app/Http/Controllers/LoginController.php", "{:?}", rels(&hits));
    }

    #[test]
    fn contiguous_matches_rank_above_scattered_ones() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "src/api_routes.ts", "");
        write(tmp.path(), "src/a_pretty_item.ts", "");
        let hits = find_files(&[tmp.path().to_path_buf()], "api", 10);
        assert_eq!(rels(&hits), vec!["src/api_routes.ts", "src/a_pretty_item.ts"]);
        assert!(hits[0].score > hits[1].score);
    }

    #[test]
    fn fuzzy_subsequence_and_path_queries() {
        let (_tmp, roots) = fixture();
        assert_eq!(find_files(&roots, "lgctl", 10)[0].rel, "app/Http/Controllers/LoginController.php");
        assert_eq!(find_files(&roots, "LC", 10)[0].rel, "app/Http/Controllers/LoginController.php");
        assert_eq!(find_files(&roots, "routes/api", 10)[0].rel, "routes/api.php");
        assert_eq!(find_files(&roots, "nuxt config", 10)[0].rel, "nuxt.config.ts");
        assert_eq!(find_files(&roots, ".env", 10)[0].rel, ".env");
        assert!(find_files(&roots, "zzzz", 10).is_empty());
        assert!(find_files(&roots, "  ", 10).is_empty());
        assert!(find_files(&roots, "login", 0).is_empty());
        assert_eq!(find_files(&roots, "o", 3).len(), 3);
    }

    #[test]
    fn filtering_a_list_keeps_its_order_where_it_can() {
        let file = |rel: &str| FileHit { path: rel.into(), root: 0, rel: rel.into(), is_dir: false, score: 0, positions: vec![] };
        let files = [file("b/user.php"), file("app/uses_readers.md"), file("a/user.php"), file("notes.md")];
        assert_eq!(rels(&filter_files(&files, " ")), ["b/user.php", "app/uses_readers.md", "a/user.php", "notes.md"]);
        assert_eq!(rels(&filter_files(&files, "USER")), ["b/user.php", "a/user.php", "app/uses_readers.md"]);
        assert_eq!(filter_files(&files, "notes")[0].positions, [0, 1, 2, 3, 4]);
        assert!(filter_files(&files, "zz").is_empty());
    }

    #[test]
    fn positions_point_at_the_matched_characters() {
        let (_tmp, roots) = fixture();
        let hit = &find_files(&roots, "logout", 10)[0];
        let chars: Vec<char> = hit.rel.chars().collect();
        let matched: String = hit.positions.iter().map(|ix| chars[*ix]).collect();
        assert_eq!(matched.to_lowercase(), "logout");
        assert!(hit.positions.windows(2).all(|w| w[0] < w[1]));

        let hit = &find_files(&roots, "lgctl", 10)[0];
        let chars: Vec<char> = hit.rel.chars().collect();
        let matched: String = hit.positions.iter().map(|ix| chars[*ix]).collect();
        assert_eq!(matched.to_lowercase(), "lgctl");
    }

    #[test]
    fn finds_text_ignoring_case_with_line_and_column() {
        let (_tmp, roots) = fixture();
        let hits = find_text(&roots, "logincontroller", 50);
        let places: Vec<(&str, usize, usize)> = hits.iter().map(|h| (h.rel.as_str(), h.line, h.column)).collect();
        assert_eq!(
            places,
            vec![("app/Http/Controllers/LoginController.php", 2, 7), ("routes/api.php", 2, 24)],
            "{hits:?}"
        );
        assert_eq!(hits[0].preview, "class LoginController");
        assert_eq!(&hits[0].preview[hits[0].preview_match.clone()], "LoginController");
        assert_eq!(&hits[1].preview[hits[1].preview_match.clone()], "LoginController");
    }

    #[test]
    fn text_search_skips_excluded_folders_binary_and_big_files_and_stops_at_the_limit() {
        let (tmp, roots) = fixture();
        fs::write(roots[0].join("binary.bin"), b"login\0login").unwrap();
        fs::write(roots[0].join("big.txt"), "login\n".repeat(200_000)).unwrap();
        let hits = find_text(&roots, "login", 500);
        assert!(!hits.is_empty());
        for hit in &hits {
            assert!(hit.rel != "binary.bin" && hit.rel != "big.txt", "{}", hit.rel);
            for skipped in ["vendor/", "node_modules/", ".git/", ".nuxt/", ".output/", "dist/", "build/", "storage/framework/"] {
                assert!(!hit.rel.contains(skipped), "{}", hit.rel);
            }
        }
        // Hits of one file are next to each other, roots in order.
        let files: Vec<&str> = hits.iter().map(|h| h.rel.as_str()).collect();
        let mut seen: Vec<&str> = Vec::new();
        for file in files {
            if seen.last() != Some(&file) {
                assert!(!seen.contains(&file), "{file} is not grouped");
                seen.push(file);
            }
        }
        assert!(hits.windows(2).all(|w| w[0].root <= w[1].root));
        assert_eq!(find_text(&roots, "login", 3).len(), 3);
        assert!(find_text(&roots, "   ", 10).is_empty());
        assert!(find_text(&roots, "login", 0).is_empty());
        drop(tmp);
    }

    #[test]
    fn text_search_handles_spaces_unicode_and_long_lines() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.txt", "\t\tconst naam = 'Één twee';\n");
        let long = format!("{}needle{}", "x".repeat(500), "y".repeat(500));
        write(tmp.path(), "b.txt", &long);
        let roots = [tmp.path().to_path_buf()];

        let hits = find_text(&roots, "één twee", 10);
        assert_eq!((hits[0].line, hits[0].column), (1, 17));
        assert_eq!(hits[0].preview, "const naam = 'Één twee';");
        assert_eq!(&hits[0].preview[hits[0].preview_match.clone()], "Één twee");

        let hits = find_text(&roots, "NEEDLE", 10);
        assert_eq!(hits[0].column, 501);
        assert!(hits[0].preview.chars().count() <= PREVIEW_CHARS + 2, "{}", hits[0].preview.len());
        assert!(hits[0].preview.starts_with('…') && hits[0].preview.ends_with('…'));
        assert_eq!(&hits[0].preview[hits[0].preview_match.clone()], "needle");
    }

    #[test]
    fn a_set_cancel_flag_stops_both_searches() {
        let (_tmp, roots) = fixture();
        let cancel = AtomicBool::new(true);
        assert!(find_files_cancellable(&roots, "login", 50, &cancel).is_empty());
        assert!(find_text_cancellable(&roots, "login", 50, &cancel).is_empty());
        assert!(find_classes_cancellable(&roots, "login", 50, &cancel).is_empty());
    }

    fn class_names(hits: &[ClassHit]) -> Vec<&str> {
        hits.iter().map(|h| h.name.as_str()).collect()
    }

    #[test]
    fn finds_classes_by_name_with_line_and_column() {
        let (_tmp, roots) = fixture();
        // The three PHP classes match "controller" / "user"; the .vue and .ts files have none.
        let controllers = find_classes(&roots, "controller", 50);
        let mut found = class_names(&controllers);
        found.sort_unstable();
        assert_eq!(found, vec!["LoginController", "LogoutController"]);

        let hit = &find_classes(&roots, "user", 10)[0];
        assert_eq!(hit.name, "User");
        assert_eq!(hit.kind, ClassKind::Class);
        assert_eq!(hit.rel, "app/Models/User.php");
        // `class User` sits on line 2, the name after "class ".
        assert_eq!((hit.line, hit.column), (2, 7));
        assert_eq!(hit.path, roots[hit.root].join(&hit.rel));

        // An exact name beats the longer ones that start the same.
        assert_eq!(find_classes(&roots, "logincontroller", 10)[0].name, "LoginController");
        // The fuzzy subsequence of a CamelCase name works too.
        assert_eq!(find_classes(&roots, "lc", 10)[0].name, "LoginController");
        assert!(find_classes(&roots, "zzzz", 10).is_empty());
        assert!(find_classes(&roots, "user", 0).is_empty());
    }

    #[test]
    fn class_kinds_come_from_the_keyword_per_language() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.ts", "export interface Shape {}\nexport type Id = string\n");
        write(tmp.path(), "b.rs", "pub struct Point;\npub trait Draw {}\n");
        write(tmp.path(), "c.php", "<?php\nenum Status: string {}\n");
        let roots = [tmp.path().to_path_buf()];
        let kind = |name: &str| find_classes(&roots, name, 10).into_iter().find(|h| h.name == name).map(|h| h.kind);
        assert_eq!(kind("Shape"), Some(ClassKind::Interface));
        assert_eq!(kind("Id"), Some(ClassKind::Type));
        assert_eq!(kind("Point"), Some(ClassKind::Struct));
        assert_eq!(kind("Draw"), Some(ClassKind::Trait));
        assert_eq!(kind("Status"), Some(ClassKind::Enum));
    }

    #[test]
    fn what_git_ignores_is_not_searched_in_a_repo_only() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let plain = tmp.path().join("plain");
        write(&repo, ".git/HEAD", "ref: refs/heads/main\n");
        write(&repo, ".gitignore", "target/\ncoverage\n*.log\n");
        write(&repo, "src/login.rs", "fn login() {}\n");
        write(&repo, "target/debug/login.rs", "fn login() {}\n");
        write(&repo, "coverage/login.html", "login\n");
        write(&repo, "web/coverage/login.html", "login\n");
        write(&repo, "login.log", "login\n");
        write(&repo, ".env", "LOGIN=1\n");
        // Not a repo: its .gitignore means nothing, the skipped names still apply.
        write(&plain, ".gitignore", "target/\n");
        write(&plain, "target/login.rs", "fn login() {}\n");
        write(&plain, "node_modules/x/login.js", "login\n");
        let roots = vec![repo, plain];

        let mut found: Vec<(usize, String)> = find_files(&roots, "login", 50).into_iter().map(|h| (h.root, h.rel)).collect();
        found.sort();
        assert_eq!(found, vec![(0, "src/login.rs".to_string()), (1, "target/login.rs".to_string())]);
        let mut texts: Vec<(usize, String)> = find_text(&roots, "login", 50).into_iter().map(|h| (h.root, h.rel)).collect();
        texts.sort();
        assert_eq!(texts, vec![(0, ".env".to_string()), (0, "src/login.rs".to_string()), (1, "target/login.rs".to_string())]);
    }

    #[test]
    fn missing_roots_and_links_to_folders_are_harmless() {
        let (tmp, mut roots) = fixture();
        roots.push(tmp.path().join("nope"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&roots[0], roots[0].join("loop")).unwrap();
        let hits = find_files(&roots, "logincontroller", 50);
        assert_eq!(rels(&hits), vec!["app/Http/Controllers/LoginController.php"]);
        assert_eq!(find_text(&roots, "defineNuxtConfig", 50).len(), 1);
    }

    fn places(hits: &[TextHit]) -> Vec<(&str, usize, usize)> {
        hits.iter().map(|hit| (hit.rel.as_str(), hit.line, hit.column)).collect()
    }

    #[test]
    fn a_name_leads_to_its_definition_in_the_same_language() {
        let dir = tempfile::tempdir().unwrap();
        let (back, front) = (dir.path().join("backend"), dir.path().join("frontend"));
        write(&back, "app/Cart.php", "<?php\nfinal class Cart {\n    // function total() is below\n    private ?int $total = null;\n    public function total(): int { return $this->subtotal(); }\n    const MAX = 3;\n}\n");
        write(&back, "app/Order.php", "<?php\nclass Order {\n    public function total(): int { return $cart->total(); }\n    public function totals() {}\n}\n");
        write(&front, "src/cart.ts", "import { total } from './total'\nif (total(1)) {\n}\nexport class Cart {\n  async load(id: number): Promise<void> {\n    load(() => {\n    })\n  }\n}\n");
        write(&front, "src/total.ts", "export const total = (n: number) => n\n");
        let roots = [back.clone(), front.clone()];
        let find = |name: &str, from: PathBuf| find_definitions(&roots, name, &from, &AtomicBool::new(false));
        assert_eq!(places(&find("Cart", back.join("app/Order.php"))), [("app/Cart.php", 2, 13)]);
        assert_eq!(places(&find("total", back.join("app/Order.php"))), [("app/Order.php", 3, 21), ("app/Cart.php", 4, 19), ("app/Cart.php", 5, 21)]);
        assert_eq!(places(&find("MAX", back.join("app/Order.php"))), [("app/Cart.php", 6, 11)]);
        assert_eq!(places(&find("total", front.join("src/cart.ts"))), [("src/total.ts", 1, 14)]);
        assert_eq!(places(&find("load", front.join("src/cart.ts"))), [("src/cart.ts", 5, 9)]);
        assert!(find("total", front.join("README.md")).is_empty());
        assert!(find("1", front.join("src/cart.ts")).is_empty());
    }

    #[test]
    fn every_language_knows_its_functions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        for (file, line) in [
            ("a.rs", "    pub(crate) async fn run_it<T>(x: T) {"),
            ("a.py", "    async def run_it(self):"),
            ("a.go", "func (s *Server) run_it(ctx Context) error {"),
            ("a.java", "    public static List<String> run_it(int x) {"),
            ("a.kt", "    fun run_it(x: Int) = x"),
            ("a.rb", "  def self.run_it"),
            ("a.c", "static int run_it(int x)"),
        ] {
            write(&root, file, &format!("{line}\n  run_it(1);\n"));
            let hits = find_definitions(std::slice::from_ref(&root), "run_it", &root.join(file), &AtomicBool::new(false));
            assert_eq!(hits.iter().map(|hit| hit.line).collect::<Vec<_>>(), [1], "{file}");
            fs::remove_file(root.join(file)).unwrap();
        }
    }

    #[test]
    fn usages_are_whole_words_in_the_case_given() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        write(&root, "a.ts", "total\nsubtotal\ntotals\nTotal\n$total + x\nsubtotal(total)\n");
        write(&root, "b.md", "the total\n");
        let hits = find_usages(&[root], "total", 10, &AtomicBool::new(false));
        assert_eq!(places(&hits), [("a.ts", 1, 1), ("a.ts", 5, 2), ("a.ts", 6, 10), ("b.md", 1, 5)]);
    }
}

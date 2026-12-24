//! Reading and changing `.env` files. A change touches only the value it is about: comments, order,
//! line endings and everything else in the file stay as they were.

use std::ops::Range;

/// One `KEY=value` of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    key: String,
    /// Without its quotes, escapes read.
    value: String,
    /// `${NAME}` in it stands for another value (not between single quotes).
    expands: bool,
    /// The bytes of the value in the file, quotes included.
    at: Range<usize>,
}

/// The values of one or more `.env` files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env(Vec<Entry>);

impl Env {
    pub fn parse(text: &str) -> Env {
        Env(entries(text))
    }

    /// Adds the values of a file that is read after this one, and so wins (`.env.local`).
    pub fn then(mut self, text: &str) -> Env {
        self.0.extend(entries(text));
        self
    }

    /// The names in it, each once, in the order of the file.
    pub fn keys(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = Vec::new();
        for entry in &self.0 {
            if !keys.contains(&entry.key.as_str()) {
                keys.push(&entry.key);
            }
        }
        keys
    }

    /// The value of `key`, with the `${NAME}`s in it filled in. The last one in the file counts.
    pub fn get(&self, key: &str) -> Option<String> {
        self.lookup(key, 0)
    }

    /// [`Self::get`] for a value that is not empty.
    pub fn filled(&self, key: &str) -> Option<String> {
        self.get(key).map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
    }

    fn lookup(&self, key: &str, depth: usize) -> Option<String> {
        let entry = self.0.iter().rev().find(|entry| entry.key == key)?;
        if !entry.expands || depth > 5 {
            return Some(entry.value.clone());
        }
        let mut out = String::new();
        let mut rest = entry.value.as_str();
        while let Some(start) = rest.find("${") {
            let Some(end) = rest[start..].find('}').map(|end| start + end) else {
                break;
            };
            out.push_str(&rest[..start]);
            let (name, fallback) = match rest[start + 2..end].split_once(":-") {
                Some((name, fallback)) => (name, fallback),
                None => (&rest[start + 2..end], ""),
            };
            out.push_str(&self.lookup(name, depth + 1).filter(|v| !v.is_empty()).unwrap_or_else(|| fallback.to_string()));
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Some(out)
    }
}

/// `text` with `key` set to `value`: every line that sets it is changed, or one is added at the end.
pub fn set(text: &str, key: &str, value: &str) -> String {
    let quoted = quote(value);
    let found: Vec<Range<usize>> = entries(text).into_iter().filter(|entry| entry.key == key).map(|entry| entry.at).collect();
    let mut out = text.to_string();
    if found.is_empty() {
        let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(end);
        }
        out.push_str(&format!("{key}={quoted}{end}"));
        return out;
    }
    // from the back, so the places before it stay right
    for at in found.into_iter().rev() {
        out.replace_range(at, &quoted);
    }
    out
}

/// Whether `text` sets `key`.
pub fn has(text: &str, key: &str) -> bool {
    entries(text).iter().any(|entry| entry.key == key)
}

/// A name that can stand before the `=`.
pub fn is_key(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `value` as it is written in the file: between quotes when it has something a reader of `.env`
/// files, or a shell, would take for something else.
fn quote(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./:@%+,=-".contains(c);
    if value.chars().all(plain) {
        return value.to_string();
    }
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' | '"' | '$' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn entries(text: &str) -> Vec<Entry> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let line_end = text[at..].find('\n').map_or(text.len(), |end| at + end);
        let next = match entry(text, at, line_end) {
            Some((entry, end)) => {
                found.push(entry);
                // a value between quotes can go on over more lines
                text[end..].find('\n').map_or(text.len(), |more| end + more)
            }
            None => line_end,
        };
        at = next + 1;
    }
    found
}

/// The entry on the line from `start` to `line_end`, and where its value ends.
fn entry(text: &str, start: usize, line_end: usize) -> Option<(Entry, usize)> {
    let line = &text[start..line_end];
    let body = line.trim_start_matches([' ', '\t', '\u{feff}']);
    let body = body.strip_prefix("export ").map_or(body, str::trim_start);
    let equals = body.find('=')?;
    let key = body[..equals].trim_end();
    if !is_key(key) {
        return None;
    }
    let after = body[equals + 1..].trim_start_matches([' ', '\t']);
    let from = line_end - after.len();
    let done = |value: String, expands: bool, end: usize| Some((Entry { key: key.to_string(), value, expands, at: from..end }, end));
    if let Some(mark @ ('"' | '\'' | '`')) = after.chars().next() {
        if let Some((value, end)) = quoted(text, from, mark) {
            return done(value, mark == '"', end);
        }
    }
    // up to a comment: a `#` after a space, or right after the `=`
    let mut end = after.len();
    let mut before = ' ';
    for (ix, c) in after.char_indices() {
        if c == '#' && before.is_whitespace() {
            end = ix;
            break;
        }
        before = c;
    }
    let value = after[..end].trim_end();
    done(value.to_string(), true, from + value.len())
}

/// The text between the quotes that open at `from`, and where the closing one ends.
fn quoted(text: &str, from: usize, mark: char) -> Option<(String, usize)> {
    let mut value = String::new();
    let mut chars = text[from + 1..].char_indices();
    while let Some((ix, c)) = chars.next() {
        if c == mark {
            return Some((value, from + 1 + ix + 1));
        }
        if c == '\\' && mark == '"' {
            match chars.next()? {
                (_, 'n') => value.push('\n'),
                (_, c @ ('"' | '\\' | '$')) => value.push(c),
                (_, c) => value.extend(['\\', c]),
            }
            continue;
        }
        value.push(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# app\nAPP_NAME=\"My shop\"\nAPP_URL=http://localhost:8000 # local\n\nexport TOKEN='a$b#c'\nEMPTY=\nKEY=\"-----BEGIN\nDB_DATABASE=not this\nEND\"\nDB_DATABASE=acme\nNAME=\"${APP_NAME} ${NOPE:-x}\"\nPASS=a#b\n";

    #[test]
    fn values_are_read() {
        let env = Env::parse(FILE);
        let get = |key: &str| env.get(key).unwrap();
        assert_eq!(get("APP_NAME"), "My shop");
        assert_eq!(get("APP_URL"), "http://localhost:8000");
        assert_eq!(get("TOKEN"), "a$b#c");
        assert_eq!(get("EMPTY"), "");
        assert_eq!(env.filled("EMPTY"), None);
        assert_eq!(get("DB_DATABASE"), "acme", "the line inside KEY is not a setting");
        assert_eq!(get("NAME"), "My shop x");
        assert_eq!(get("PASS"), "a#b");
        assert_eq!(env.get("NOPE"), None);
        assert_eq!(Env::parse("A=1\nB=2").then("A=3").get("A").as_deref(), Some("3"));
        // refers to itself: no endless loop
        assert!(Env::parse("A=${A}").get("A").is_some());
    }

    #[test]
    fn a_change_leaves_the_rest_alone() {
        let changed = set(FILE, "APP_URL", "http://localhost:21000");
        assert_eq!(changed, FILE.replace("http://localhost:8000", "http://localhost:21000"));
        let changed = set(FILE, "DB_DATABASE", "acme_login_42");
        assert_eq!(changed, FILE.replace("DB_DATABASE=acme", "DB_DATABASE=acme_login_42"));
        assert!(changed.contains("DB_DATABASE=not this"));
        assert_eq!(set("A=1\r\nB=2\r\n", "A", "3"), "A=3\r\nB=2\r\n");
        assert_eq!(set("A=1\r\nB=2", "C", "3"), "A=1\r\nB=2\r\nC=3\r\n");
        assert_eq!(set("", "C", "3"), "C=3\n");
        assert_eq!(set("A=\n", "A", "3"), "A=3\n");
        assert_eq!(set("A=1\nB=2\nA=5", "A", "3"), "A=3\nB=2\nA=3");
        assert_eq!(set("#A=1\n", "A", "3"), "#A=1\nA=3\n");
    }

    #[test]
    fn what_is_written_is_read_back() {
        for value in ["plain", "with space", "a#b", "a \"b\" \\ $c", "x=y&z", "", "two\nlines", "é"] {
            assert_eq!(Env::parse(&set("X=1\nA='old'\nY=2\n", "A", value)).get("A").as_deref(), Some(value), "{value}");
        }
    }

    #[test]
    fn odd_files_do_no_harm() {
        for text in ["=", "A", "A=\"open", "1A=2", "A B=2", "é=1", "A='", "\n\n", "A=\\", "\u{feff}A=1"] {
            let _ = (Env::parse(text), set(text, "A", "x y"));
        }
        assert_eq!(Env::parse("\u{feff}A=1").get("A").as_deref(), Some("1"));
        assert_eq!(Env::parse("A=\"open\nB=2").get("B").as_deref(), Some("2"));
    }
}

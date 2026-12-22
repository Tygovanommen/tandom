//! Small text helpers shared by the CLI parsers, the history readers and the notifications.

use serde_json::Value;

/// `text` on one line of at most `max` characters, the "…" of a cut included: whitespace (line
/// breaks too) and control characters become single spaces, and the ends are trimmed.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        flat
    }
}

/// `text` without blank lines around it, its line breaks and indentation kept, so a command's
/// output stays readable. Of a text over `max` characters the middle goes, with a line that says
/// how much: what a command ends with (its errors, a test summary) matters as much as its start.
/// `None` when nothing is left.
pub(crate) fn capped(text: &str, max: usize) -> Option<String> {
    let text = text.trim_end();
    // the first line keeps its indentation; blank lines before it go
    let blank = text.len() - text.trim_start().len();
    let text = &text[text[..blank].rfind('\n').map_or(0, |at| at + 1)..];
    if text.is_empty() {
        return None;
    }
    let count = text.chars().count();
    if count <= max {
        return Some(text.to_string());
    }
    let half = max / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(count - half).collect();
    Some(format!("{head}\n… {} characters left out …\n{tail}", count - 2 * half))
}

/// The string field `key` of a JSON object; `None` when it is missing or not a string.
pub(crate) fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_edges() {
        assert_eq!(one_line("", 5), "");
        assert_eq!(one_line("   \n ", 5), "");
        assert_eq!(one_line("abcde", 5), "abcde");
        assert_eq!(one_line("abcdef", 5), "abcd…");
        assert_eq!(one_line("ab cd", 5), "ab cd");
        assert_eq!(one_line("ab cde", 5), "ab c…");
        assert_eq!(one_line("abcde f", 6), "abcde…");
        assert_eq!(one_line("abcde   ", 5), "abcde");
        assert_eq!(one_line("anything", 1), "…");
        assert_eq!(one_line("anything", 0), "…");
        assert_eq!(one_line("a\tb\r\nc\u{7}d", 50), "a b c d");
        // cut on characters, not bytes
        assert_eq!(one_line(&"é😀".repeat(50), 81), format!("{}…", "é😀".repeat(40)));
    }

    #[test]
    fn capped_keeps_lines_and_cuts_on_length() {
        // short text is only trimmed, its line breaks kept
        assert_eq!(capped("\n \n  a\n    b  \n", 50).as_deref(), Some("  a\n    b"));
        assert_eq!(capped("   \n ", 5), None);
        // over the cap its middle goes, counting characters not bytes
        assert_eq!(capped("abcdefg", 4).as_deref(), Some("ab\n… 3 characters left out …\nfg"));
        assert_eq!(capped("é😀é😀é", 5).as_deref(), Some("é😀é😀é"));
        assert_eq!(capped("é😀é😀é", 4).as_deref(), Some("é😀\n… 1 characters left out …\n😀é"));
    }

    #[test]
    fn str_fields() {
        let value = serde_json::json!({"a": "x", "b": 1});
        assert_eq!(str_field(&value, "a"), Some("x"));
        assert_eq!((str_field(&value, "b"), str_field(&value, "c")), (None, None));
    }
}

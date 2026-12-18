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
    fn str_fields() {
        let value = serde_json::json!({"a": "x", "b": 1});
        assert_eq!(str_field(&value, "a"), Some("x"));
        assert_eq!((str_field(&value, "b"), str_field(&value, "c")), (None, None));
    }
}

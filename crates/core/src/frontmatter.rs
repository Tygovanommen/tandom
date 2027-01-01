//! The frontmatter of a Markdown file of Claude Code (a subagent, a skill): read, and changed without
//! touching the fields Tandom does not know.

/// The fields between the `---` lines. Per key the lines it takes: a value can go on over indented lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frontmatter(Vec<(String, String)>);

/// A file as its frontmatter and its body; `None` without a frontmatter.
pub fn split(text: &str) -> Option<(Frontmatter, String)> {
    let text = text.replace("\r\n", "\n");
    let rest = text.strip_prefix("---\n")?;
    let (front, body) = rest.split_once("\n---").map(|(front, body)| (front, body.split_once('\n').map_or("", |(_, body)| body)))?;
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in front.lines() {
        let key = line.split_once(':').map(|(key, _)| key).filter(|key| !key.is_empty() && !line.starts_with([' ', '\t', '#', '-']));
        match (key, fields.last_mut()) {
            (Some(key), _) => fields.push((key.to_string(), line.to_string())),
            (None, Some((_, lines))) => {
                lines.push('\n');
                lines.push_str(line);
            }
            (None, None) => fields.push((String::new(), line.to_string())),
        }
    }
    Some((Frontmatter(fields), body.to_string()))
}

impl Frontmatter {
    /// A value as one line of text, out of its quotes.
    pub fn get(&self, key: &str) -> Option<String> {
        let (_, lines) = self.0.iter().find(|(k, _)| k == key)?;
        let text = lines.split_once(':')?.1.trim();
        if let Some(quoted) = text.starts_with('"').then(|| serde_json::from_str::<String>(text).ok()).flatten() {
            return Some(one_line(&quoted));
        }
        if text.len() > 1 && text.starts_with('\'') && text.ends_with('\'') {
            return Some(one_line(&text[1..text.len() - 1].replace("''", "'")));
        }
        // `description: >` and its kind: the text is on the lines below
        let text = match text.split_once('\n') {
            Some((mark, rest)) if mark.starts_with(['>', '|']) => rest,
            _ => text,
        };
        // a list of `- item` lines reads as `a, b`
        let items: Vec<&str> = text.lines().filter_map(|line| line.trim().strip_prefix("- ")).collect();
        Some(if !items.is_empty() && items.len() == text.lines().count() { items.join(", ") } else { one_line(text) })
    }

    /// Writes `to` as it is after the key; `None` takes the field out.
    pub fn set(&mut self, key: &str, to: Option<String>) {
        let line = to.map(|to| format!("{key}: {to}"));
        match (self.0.iter().position(|(k, _)| k == key), line) {
            (Some(at), Some(line)) => self.0[at].1 = line,
            (Some(at), None) => {
                self.0.remove(at);
            }
            (None, Some(line)) => self.0.push((key.to_string(), line)),
            (None, None) => {}
        }
    }

    /// Writes any text: a JSON string is a YAML string too, whatever is in it.
    pub fn set_text(&mut self, key: &str, text: &str) {
        self.set(key, serde_json::to_string(&one_line(text)).ok());
    }

    /// The whole file.
    pub fn with_body(self, body: &str) -> String {
        let front: Vec<String> = self.0.into_iter().map(|(_, lines)| lines).collect();
        format!("---\n{}\n---\n\n{}\n", front.join("\n"), body.trim())
    }
}

pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

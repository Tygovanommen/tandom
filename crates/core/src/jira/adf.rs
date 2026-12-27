//! Atlassian's document format (the JSON of an issue's description) as Markdown, for an agent to read.
//! What a prompt can not hold is named instead (an image), and an unknown part gives the text in it.

use serde_json::Value;

/// *instant*. The document as Markdown; empty when there is nothing in it.
pub fn markdown(doc: &Value) -> String {
    blocks(doc).trim().to_string()
}

fn content(node: &Value) -> impl Iterator<Item = &Value> {
    node.get("content").and_then(Value::as_array).into_iter().flatten()
}

fn kind(node: &Value) -> &str {
    node.get("type").and_then(Value::as_str).unwrap_or_default()
}

fn attr<'a>(node: &'a Value, name: &str) -> &'a str {
    node.get("attrs").and_then(|attrs| attrs.get(name)).and_then(Value::as_str).unwrap_or_default()
}

fn number(node: &Value, name: &str) -> Option<u64> {
    node.get("attrs")?.get(name)?.as_u64()
}

/// The parts of `node` below each other, with an empty line between them.
fn blocks(node: &Value) -> String {
    let parts: Vec<String> = content(node).map(block).filter(|part| !part.trim().is_empty()).collect();
    parts.join("\n\n")
}

fn block(node: &Value) -> String {
    match kind(node) {
        "heading" => format!("{} {}", "#".repeat(number(node, "level").unwrap_or(1).clamp(1, 6) as usize), inline(node).trim()),
        "bulletList" | "decisionList" => list(node, |_, _| "- ".into()),
        "orderedList" => {
            let first = number(node, "order").unwrap_or(1);
            list(node, |ix, _| format!("{}. ", first.saturating_add(ix as u64)))
        }
        "taskList" => list(node, |_, item| if attr(item, "state") == "DONE" { "- [x] ".into() } else { "- [ ] ".into() }),
        "codeBlock" => {
            let code: String = content(node).filter_map(|text| text.get("text")?.as_str()).collect();
            // longer than any fence in the code itself
            let mut fence = String::from("```");
            while code.contains(&fence) {
                fence.push('`');
            }
            format!("{fence}{}\n{}\n{fence}", attr(node, "language"), code.trim_end())
        }
        "blockquote" | "panel" => blocks(node).lines().map(|line| format!("> {line}").trim_end().to_string()).collect::<Vec<_>>().join("\n"),
        "expand" | "nestedExpand" if !attr(node, "title").is_empty() => format!("**{}**\n\n{}", attr(node, "title"), blocks(node)),
        "rule" => "---".into(),
        "table" => table(node),
        "mediaSingle" | "mediaGroup" => content(node).filter(|part| kind(part) == "media").map(media).collect::<Vec<_>>().join("\n"),
        "blockCard" | "embedCard" => attr(node, "url").into(),
        "paragraph" => inline(node).trim().into(),
        // a part this does not know: with text in it a line, else what is below it
        _ if content(node).any(|part| kind(part) == "text") => inline(node).trim().into(),
        _ => blocks(node),
    }
}

/// The items of a list, each behind its own mark and with what is below it indented as far.
fn list(node: &Value, mark: impl Fn(usize, &Value) -> String) -> String {
    let mut lines = Vec::new();
    let mut ix = 0;
    for item in content(node) {
        // a list of tasks has the list below a task next to it, not in it
        if matches!(kind(item), "taskList" | "decisionList") {
            lines.extend(block(item).lines().map(|line| format!("  {line}")));
            continue;
        }
        let mark = mark(ix, item);
        ix += 1;
        let text = match kind(item) {
            "taskItem" | "decisionItem" => inline(item).trim().to_string(),
            _ => content(item).map(block).filter(|part| !part.trim().is_empty()).collect::<Vec<_>>().join("\n"),
        };
        // a task's box is text behind the mark, so what is below it is indented as for "- "
        let indent = " ".repeat(if mark.starts_with('-') { 2 } else { mark.len() });
        for (nr, line) in text.lines().enumerate() {
            lines.push(if nr == 0 { format!("{mark}{line}") } else { format!("{indent}{line}").trim_end().to_string() });
        }
    }
    lines.join("\n")
}

fn table(node: &Value) -> String {
    let mut lines = Vec::new();
    for row in content(node) {
        let cells: Vec<String> = content(row)
            .map(|cell| blocks(cell).split_whitespace().collect::<Vec<_>>().join(" ").replace('|', "\\|"))
            .collect();
        lines.push(format!("| {} |", cells.join(" | ")));
        if lines.len() == 1 {
            lines.push(format!("|{}", " --- |".repeat(cells.len())));
        }
    }
    lines.join("\n")
}

fn media(node: &Value) -> String {
    match attr(node, "alt") {
        "" => "(attachment in Jira)".into(),
        name => format!("(attachment in Jira: {name})"),
    }
}

fn inline(node: &Value) -> String {
    content(node).map(span).collect()
}

fn span(node: &Value) -> String {
    match kind(node) {
        "text" => text(node),
        "hardBreak" => "\n".into(),
        "mention" | "status" => attr(node, "text").into(),
        "emoji" => [attr(node, "text"), attr(node, "shortName")].into_iter().find(|text| !text.is_empty()).unwrap_or_default().into(),
        "inlineCard" => attr(node, "url").into(),
        "date" => attr(node, "timestamp").parse::<i64>().map(|ms| crate::log::date(ms.div_euclid(1000))).unwrap_or_default(),
        "media" | "mediaInline" => media(node),
        _ => inline(node),
    }
}

fn text(node: &Value) -> String {
    let text = node.get("text").and_then(Value::as_str).unwrap_or_default();
    let marks: Vec<&Value> = node.get("marks").and_then(Value::as_array).into_iter().flatten().collect();
    let has = |name: &str| marks.iter().any(|mark| kind(mark) == name);
    // Markdown wants the marks against the words: the spaces go around them
    let words = text.trim();
    if words.is_empty() {
        return text.into();
    }
    let mut marked = words.to_string();
    if has("code") {
        marked = format!("`{marked}`");
    }
    for (name, sign) in [("strike", "~~"), ("em", "*"), ("strong", "**")] {
        if has(name) {
            marked = format!("{sign}{marked}{sign}");
        }
    }
    if let Some(url) = marks.iter().find(|mark| kind(mark) == "link").map(|mark| attr(mark, "href")).filter(|url| !url.is_empty() && *url != words) {
        marked = format!("[{marked}]({url})");
    }
    let start = text.len() - text.trim_start().len();
    format!("{}{marked}{}", &text[..start], &text[start + words.len()..])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn doc(content: Value) -> String {
        markdown(&json!({ "type": "doc", "version": 1, "content": content }))
    }

    fn line(text: &str) -> Value {
        json!({ "type": "paragraph", "content": [{ "type": "text", "text": text }] })
    }

    fn item(content: Value) -> Value {
        json!({ "type": "listItem", "content": content })
    }

    #[test]
    fn text_keeps_its_marks() {
        let text = |text: &str, marks: Value| json!({ "type": "text", "text": text, "marks": marks });
        let paragraph = json!({ "type": "paragraph", "content": [
            text("The ", json!([])),
            text("login ", json!([{ "type": "strong" }])),
            text("calls", json!([{ "type": "underline" }])),
            text(" ", json!([{ "type": "strong" }])),
            text("auth()", json!([{ "type": "code" }])),
            { "type": "hardBreak" },
            text("docs", json!([{ "type": "link", "attrs": { "href": "https://acme.nl/a" } }])),
            text(" https://acme.nl", json!([{ "type": "link", "attrs": { "href": "https://acme.nl" } }])),
            { "type": "text", "text": " " },
            { "type": "mention", "attrs": { "id": "1", "text": "@Ann" } },
            { "type": "text", "text": " " },
            { "type": "date", "attrs": { "timestamp": "1798329600000" } },
        ] });
        assert_eq!(doc(json!([paragraph])), "The **login** calls `auth()`\n[docs](https://acme.nl/a) https://acme.nl @Ann 2026-12-27");
    }

    #[test]
    fn lists_go_in_each_other() {
        let inner = json!({ "type": "bulletList", "content": [item(json!([line("deep")]))] });
        let list = json!({ "type": "orderedList", "attrs": { "order": 9 }, "content": [item(json!([line("nine"), inner])), item(json!([line("ten")]))] });
        assert_eq!(doc(json!([line("Steps:"), list])), "Steps:\n\n9. nine\n   - deep\n10. ten");
        let task = |text: &str, state: &str| json!({ "type": "taskItem", "attrs": { "state": state }, "content": [{ "type": "text", "text": text }] });
        let tasks = json!({ "type": "taskList", "content": [task("a", "DONE"), { "type": "taskList", "content": [task("b", "TODO")] }] });
        assert_eq!(doc(json!([tasks])), "- [x] a\n  - [ ] b");
    }

    #[test]
    fn the_other_blocks() {
        let cell = |kind: &str, text: &str| json!({ "type": kind, "content": [line(text)] });
        let blocks = json!([
            { "type": "heading", "attrs": { "level": 2 }, "content": [{ "type": "text", "text": "Why" }] },
            { "type": "paragraph" },
            { "type": "codeBlock", "attrs": { "language": "php" }, "content": [{ "type": "text", "text": "a();\n```\nb();" }] },
            { "type": "panel", "attrs": { "panelType": "info" }, "content": [line("one"), line("two")] },
            { "type": "table", "content": [
                { "type": "tableRow", "content": [cell("tableHeader", "In"), cell("tableHeader", "Out")] },
                { "type": "tableRow", "content": [cell("tableCell", "a|b"), cell("tableCell", "c")] }] },
            { "type": "mediaSingle", "content": [{ "type": "media", "attrs": { "id": "1", "alt": "form.png" } }] },
            { "type": "somethingNew", "content": [line("still read")] },
        ]);
        assert_eq!(
            doc(blocks),
            "## Why\n\n````php\na();\n```\nb();\n````\n\n> one\n>\n> two\n\n| In | Out |\n| --- | --- |\n| a\\|b | c |\n\n(attachment in Jira: form.png)\n\nstill read"
        );
        assert_eq!(doc(json!([{ "type": "paragraph" }])), "");
        assert_eq!(markdown(&Value::Null), "");
    }
}

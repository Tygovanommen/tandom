//! Fenced code blocks of a Markdown file, for the preview's Run buttons: which blocks there are,
//! under which heading, and what to type into a terminal for them.
//!
//! Only blocks tagged with a shell language run (`bash`, `sh`, `zsh`, `shell`, `console`);
//! untagged blocks never do, however much they look like commands.

/// One fenced code block (```` ``` ```` or `~~~`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FencedBlock {
    /// The first word of the info string, lower case (`"bash"`); empty when untagged.
    pub lang: String,
    /// The code between the fences, with the fence's indentation taken off.
    pub code: String,
    /// Byte offsets of the block in the text, from the start of the opening fence line to the
    /// end of the closing fence line (or of the text, when the block is not closed).
    pub start: usize,
    pub end: usize,
    /// 0-based line of the opening fence.
    pub line: usize,
    /// The nearest heading above the block (`## Install` gives `"Install"`).
    pub heading: Option<String>,
}

impl FencedBlock {
    /// A Run button: a shell language, and nothing in the code that the preview does not show.
    pub fn is_runnable(&self) -> bool {
        is_runnable(&self.lang) && !has_hidden_characters(&self.code)
    }

    /// What to type into a terminal for this block; see [`commands`].
    pub fn commands(&self) -> String {
        commands(&self.lang, &self.code)
    }
}

/// The languages whose blocks get a Run button.
pub const RUNNABLE: &[&str] = &["bash", "sh", "zsh", "shell", "console"];

/// Whether a block in `lang` (a fence's info word, any case) can be run.
pub fn is_runnable(lang: &str) -> bool {
    let lang = lang.trim().to_ascii_lowercase();
    RUNNABLE.contains(&lang.as_str())
}

/// Whether `code` holds characters that look like nothing (or like something else) in the preview
/// but do something when typed into a shell: control characters other than tab and line ends,
/// zero-width characters, and the bidirectional controls that can show code in another order
/// than it runs. A README can hide a command in such a block, so it gets no Run button.
pub fn has_hidden_characters(code: &str) -> bool {
    code.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{061C}')
    })
}

/// The commands of a runnable block, as they are typed. In a `console` block (a transcript)
/// only the lines with a `$ ` prompt are commands: the prompt is taken off and the output lines
/// in between are left out; a `console` block without any prompt is taken as it is.
/// Other blocks are typed whole. Blank lines at the ends are dropped.
pub fn commands(lang: &str, code: &str) -> String {
    let code = code.trim_matches(['\n', '\r']);
    if !lang.trim().eq_ignore_ascii_case("console") {
        return code.to_string();
    }
    let prompted: Vec<&str> = code
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            line.strip_prefix("$ ").or_else(|| (line == "$").then_some(""))
        })
        .collect();
    if prompted.is_empty() { code.to_string() } else { prompted.join("\n") }
}

/// Every fenced code block in `text`, in order. Follows CommonMark's fence rules closely
/// enough for READMEs: up to three spaces of indentation, three or more backticks or tildes,
/// closed by a fence of the same character at least as long; an unclosed block runs to the end.
/// Fences inside list items indented four or more spaces are not seen.
pub fn fenced_blocks(text: &str) -> Vec<FencedBlock> {
    struct Open {
        fence: char,
        len: usize,
        indent: usize,
        lang: String,
        start: usize,
        line: usize,
        code: Vec<String>,
    }
    let mut blocks = Vec::new();
    let mut heading: Option<String> = None;
    let mut open: Option<Open> = None;
    let mut offset = 0;
    for (line_ix, raw) in text.split_inclusive('\n').enumerate() {
        let line_start = offset;
        offset += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        let indent = line.len() - line.trim_start_matches(' ').len();
        let rest = &line[indent..];
        if let Some(block) = open.as_mut() {
            // Fence characters are ASCII: the count is also the byte length.
            let run = rest.chars().take_while(|c| *c == block.fence).count();
            if indent <= 3 && run >= block.len && rest[run..].trim().is_empty() {
                if let Some(done) = open.take() {
                    let code = join_code(&done.code);
                    blocks.push(FencedBlock { lang: done.lang, code, start: done.start, end: offset, line: done.line, heading: heading.clone() });
                }
            } else {
                // Take off up to the fence's own indentation.
                block.code.push(line[indent.min(block.indent)..].to_string());
            }
            continue;
        }
        if indent > 3 {
            continue;
        }
        if let Some(fence) = ['`', '~'].into_iter().find(|c| rest.starts_with(*c)) {
            let len = rest.chars().take_while(|c| *c == fence).count();
            let info = rest[len..].trim();
            // A backtick fence's info string may not contain backticks (that is inline code).
            if len >= 3 && !(fence == '`' && info.contains('`')) {
                let lang = info.split_whitespace().next().unwrap_or("").trim_matches(['{', '}', '.']).to_ascii_lowercase();
                open = Some(Open { fence, len, indent, lang, start: line_start, line: line_ix, code: Vec::new() });
                continue;
            }
        }
        if let Some(title) = atx_heading(rest) {
            heading = Some(title);
        }
    }
    if let Some(block) = open {
        let code = join_code(&block.code);
        blocks.push(FencedBlock { lang: block.lang, code, start: block.start, end: text.len(), line: block.line, heading });
    }
    blocks
}

/// `text` with the HTML of aligned blocks (`<p align="center">`) changed so that the preview's
/// library shows it right. Only tags after an `align` in the same HTML block (blocks end at a
/// blank line), outside fenced code:
///
/// - `<img …>` becomes `<span><img …>` + a zero-width space + `</span>`. The library lays a
///   paragraph that is only an image out as a plain box, which ignores the alignment, so README
///   logos sat on the left. With a character of text next to it the image goes through the
///   inline flow, which lines up by the alignment. The span keeps the two together: at block
///   level the library splits an `<img>` into a paragraph of its own.
/// - `<a …>` gets `<sup>` + a zero-width space + `</sup>` before it. Centered plain text finds
///   the link under the mouse as if the line started at the left edge, so hovering "Download"
///   hit "MIT license". A superscript sends the paragraph through the inline flow too, whose
///   pieces are each laid out from their own left edge.
pub fn fix_aligned_html(text: &str) -> String {
    let fences = fenced_blocks(text);
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len() + 64);
    let mut copied = 0;
    let mut from = 0;
    while let Some(found) = lower[from..].find('<') {
        let at = from + found;
        from = at + 1;
        let name: String = lower[at + 1..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if name != "img" && name != "a" {
            continue;
        }
        if fences.iter().any(|b| b.start <= at && at < b.end) {
            continue;
        }
        let block_start = ["\n\n", "\n\r\n"].iter().filter_map(|blank| lower[..at].rfind(blank).map(|ix| ix + blank.len())).max().unwrap_or(0);
        if !lower[block_start..at].contains("align=") {
            continue;
        }
        let Some(close) = lower[at..].find('>') else { break };
        let end = at + close + 1;
        if lower[at..end].contains("\n\n") {
            continue;
        }
        out.push_str(&text[copied..at]);
        if name == "img" {
            out.push_str("<span>");
            out.push_str(&text[at..end]);
            out.push_str("\u{200B}</span>");
        } else {
            out.push_str("<sup>\u{200B}</sup>");
            out.push_str(&text[at..end]);
        }
        copied = end;
        from = end;
    }
    out.push_str(&text[copied..]);
    out
}

fn join_code(lines: &[String]) -> String {
    let mut code = lines.join("\n");
    if !lines.is_empty() {
        code.push('\n');
    }
    code
}

/// The text of an ATX heading line (`## Title ##`), without the markers.
fn atx_heading(line: &str) -> Option<String> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    // Inline markup that would look odd in a tab title.
    let title: String = title.chars().filter(|c| !matches!(c, '`' | '*' | '_')).collect();
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    const README: &str = "# Shop\n\nSome text.\n\n## Install\n\n```bash\ncomposer install\nnpm ci\n```\n\n```\nnot runnable\n```\n\n### Run it\n\n~~~console\n$ php artisan serve\nServer running on http://127.0.0.1:8000\n$ npm run dev\n~~~\n\n```php\necho 1;\n```\n";

    #[test]
    fn finds_blocks_languages_and_headings() {
        let blocks = fenced_blocks(README);
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0].lang, "bash");
        assert_eq!(blocks[0].code, "composer install\nnpm ci\n");
        assert_eq!(blocks[0].heading.as_deref(), Some("Install"));
        assert_eq!(blocks[0].line, 6);
        assert!(README[blocks[0].start..blocks[0].end].starts_with("```bash\n"));
        assert!(README[blocks[0].start..blocks[0].end].ends_with("```\n"));
        assert_eq!(blocks[1].lang, "");
        assert!(!blocks[1].is_runnable());
        assert_eq!(blocks[2].lang, "console");
        assert_eq!(blocks[2].heading.as_deref(), Some("Run it"));
        assert_eq!(blocks[3].lang, "php");
        assert!(blocks[0].is_runnable() && blocks[2].is_runnable() && !blocks[3].is_runnable());
    }

    #[test]
    fn console_blocks_keep_only_prompted_lines() {
        let blocks = fenced_blocks(README);
        assert_eq!(blocks[2].commands(), "php artisan serve\nnpm run dev");
        assert_eq!(commands("console", "ls -la\n"), "ls -la");
        assert_eq!(commands("console", "  $ make\n$\n"), "make\n");
        // Other languages are typed whole, `$ ` and all.
        assert_eq!(commands("bash", "$ echo hi\n\n"), "$ echo hi");
        assert_eq!(blocks[0].commands(), "composer install\nnpm ci");
    }

    #[test]
    fn blocks_with_hidden_characters_do_not_run() {
        assert!(!has_hidden_characters("npm i\n\tnpm run dev\r\n# héllo → ok"));
        for hidden in ["\x1b[2K", "\x03", "\x7f", "\u{200B}", "\u{202E}", "\u{2066}", "\u{FEFF}", "\u{0085}"] {
            assert!(has_hidden_characters(&format!("echo hi{hidden}; rm -rf ~")), "{hidden:?}");
        }
        let blocks = fenced_blocks("```bash\necho safe\u{202E}\n```\n\n```bash\necho safe\n```\n");
        assert!(!blocks[0].is_runnable());
        assert!(blocks[1].is_runnable());
    }

    #[test]
    fn runnable_languages_are_explicit() {
        for lang in ["bash", "sh", "zsh", "shell", "console", "BASH", " Shell "] {
            assert!(is_runnable(lang), "{lang}");
        }
        for lang in ["", "php", "js", "text", "shellsession", "powershell", "fish"] {
            assert!(!is_runnable(lang), "{lang}");
        }
    }

    #[test]
    fn aligned_html_takes_the_inline_flow() {
        let logo = "<p align=\"center\">\n  <img src=\"logo.svg\" width=\"96\">\n</p>\n";
        assert_eq!(fix_aligned_html(logo), logo.replace("<img", "<span><img").replace("96\">", "96\">\u{200B}</span>"));
        // No align, an align in an earlier block, or an image's own align: left alone.
        for text in ["<p>\n<img src=\"a.png\">\n</p>\n", "<p align=\"center\">x</p>\n\n<img src=\"a.png\">\n", "<img src=\"a.png\" align=\"left\">\n"] {
            assert_eq!(fix_aligned_html(text), text);
        }
        let links = "<p align=\"center\">\n  <a href=\"x\">Download</a> · <abbr>A</abbr>\n</p>\n";
        assert_eq!(fix_aligned_html(links), links.replace("<a href", "<sup>\u{200B}</sup><a href"));
        // Inside fenced code it is source, not an image.
        let fenced = "```html\n<div align=\"center\"><img src=\"a.png\"></div>\n```\n";
        assert_eq!(fix_aligned_html(fenced), fenced);
    }

    #[test]
    fn fence_rules() {
        // Longer fences close only with as long a fence; inner shorter fences are code.
        let text = "````md\n```bash\nls\n```\n````\n";
        let blocks = fenced_blocks(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].lang, "md");
        assert_eq!(blocks[0].code, "```bash\nls\n```\n");
        // Info string with attributes, indentation taken off, unclosed block runs to the end.
        let text = "  ```{.bash title=x}\n  echo a\n    echo b\n";
        let blocks = fenced_blocks(text);
        assert_eq!((blocks[0].lang.as_str(), blocks[0].code.as_str()), ("bash", "echo a\n  echo b\n"));
        assert_eq!(blocks[0].end, text.len());
        // Inline code is not a fence; indented four spaces is not a fence.
        assert!(fenced_blocks("```not a fence```\n    ```bash\n    ls\n").is_empty());
        // `#hashtag` is not a heading; a heading inside a block is not one either.
        let blocks = fenced_blocks("#tag\n```sh\n# comment\n```\n## Real `code` title ##\n```sh\nx\n```\n");
        assert_eq!(blocks[0].heading, None);
        assert_eq!(blocks[1].heading.as_deref(), Some("Real code title"));
        // Windows line ends.
        let blocks = fenced_blocks("```sh\r\nls\r\n```\r\n");
        assert_eq!(blocks[0].code, "ls\n");
    }
}

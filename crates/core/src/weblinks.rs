//! Web addresses in plain text, so they can be made clickable: `https://…` and `www.…`, and local
//! addresses written without a scheme (`localhost:3000`, `127.0.0.1:8000/api`, `klant-x.test`),
//! the way dev servers and Claude name them.
//!
//! [`find`] gives the addresses in a piece of text (the terminal uses it per line);
//! [`linkify_markdown`] turns the ones GFM does not link by itself into Markdown links (Claude's
//! answers).

use std::net::Ipv4Addr;

/// One address found in text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebLink {
    /// Byte range of the address in the text.
    pub start: usize,
    pub end: usize,
    /// What to open: the address with a scheme (`http://` for local hosts, else `https://`).
    pub url: String,
}

/// The web addresses in `text`, in order.
pub fn find(text: &str) -> Vec<WebLink> {
    let mut found = Vec::new();
    let mut previous: Option<char> = None;
    let mut skip_to = 0;
    for (ix, c) in text.char_indices() {
        if ix < skip_to {
            previous = Some(c);
            continue;
        }
        // an address starts a word: not inside a path, an e-mail address or another word
        let boundary = previous.is_none_or(|p| !(p.is_alphanumeric() || ".-/:@%#?&=~+\\".contains(p)));
        if boundary && (c.is_ascii_alphanumeric() || c == '[') {
            if let Some(link) = address_at(text, ix) {
                skip_to = link.end;
                found.push(link);
            }
        }
        previous = Some(c);
    }
    found
}

/// The address starting at byte `start` of `text`, if one does.
fn address_at(text: &str, start: usize) -> Option<WebLink> {
    let rest = &text[start..];
    let lower = rest.get(..8).unwrap_or(rest).to_ascii_lowercase();
    let (body_start, scheme) = if lower.starts_with("https://") {
        (start + 8, Some("https"))
    } else if lower.starts_with("http://") {
        (start + 7, Some("http"))
    } else {
        (start, None)
    };
    let end = address_end(text, body_start);
    let address = &text[start..end];
    let body = &text[body_start..end];
    if body.is_empty() {
        return None;
    }
    let authority = body.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = split_host_port(authority)?;
    if host.is_empty() || !host.chars().all(|c| c.is_alphanumeric() || ".-_:".contains(c)) {
        return None;
    }
    if scheme.is_some() {
        return Some(WebLink { start, end, url: address.to_string() });
    }
    let lower_host = host.to_ascii_lowercase();
    // `www.example.com`, as GFM links it
    if lower_host.starts_with("www.") && lower_host.len() > 4 && lower_host[4..].contains('.') {
        return Some(WebLink { start, end, url: format!("https://{address}") });
    }
    // Without a scheme only local hosts count. `localhost` and IPs need a port, so prose
    // ("runs on localhost") and version numbers stay text.
    let loopback = lower_host == "localhost"
        || lower_host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    // Herd and Valet sites are written in lower case; `UserTest.test` is a name, not a site
    let named = host == lower_host
        && ((lower_host.ends_with(".localhost") && lower_host.len() > 10)
            || (lower_host.ends_with(".test") && lower_host.len() > 5 && !lower_host.starts_with('.')));
    if (loopback && port.is_some()) || named {
        return Some(WebLink { start, end, url: format!("http://{address}") });
    }
    None
}

/// Where an address starting at `from` ends: at whitespace, a quote, an angle bracket or a
/// backtick, at a `)` or `]` it did not open, and before trailing punctuation.
fn address_end(text: &str, from: usize) -> usize {
    let mut end = from;
    let mut parens = 0usize;
    let mut brackets = 0usize;
    for (ix, c) in text[from..].char_indices() {
        let stop = match c {
            c if c.is_whitespace() || c.is_control() => true,
            '"' | '\'' | '`' | '<' | '>' | '{' | '}' | '|' | '\\' | '^' => true,
            '(' => {
                parens += 1;
                false
            }
            ')' if parens == 0 => true,
            ')' => {
                parens -= 1;
                false
            }
            // `[::1]:8000`: an IPv6 host is bracketed
            '[' if ix == 0 => {
                brackets += 1;
                false
            }
            '[' => true,
            ']' if brackets == 0 => true,
            ']' => {
                brackets -= 1;
                false
            }
            _ => false,
        };
        if stop {
            break;
        }
        end = from + ix + c.len_utf8();
    }
    while end > from && text[..end].ends_with(['.', ',', ';', ':', '!', '?', '*', '_', '~']) {
        end -= 1;
    }
    end
}

/// `localhost:3000` gives `("localhost", Some("3000"))`, `[::1]:8000` gives `("::1", Some("8000"))`.
/// `None` when the port is not a number.
fn split_host_port(authority: &str) -> Option<(&str, Option<&str>)> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        (host, after.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if let Some(port) = port {
        port.parse::<u16>().ok()?;
    }
    Some((host, port))
}

/// `markdown` with the addresses GFM leaves as text turned into links: local addresses without a
/// scheme (`localhost:5173` becomes `[localhost:5173](http://localhost:5173)`) and inline code
/// that is just an address (`` `http://localhost:3000` `` becomes a link around the code).
/// Fenced code, links and autolinks are left alone; `https://…` and `www.…` in prose are linked
/// by GFM itself.
pub fn linkify_markdown(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len() + 32);
    let mut fence: Option<(char, usize)> = None;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        let run = marker.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        match fence {
            Some((m, n)) => {
                if marker == Some(m) && run >= n && trimmed[run..].trim().is_empty() {
                    fence = None;
                }
                out.push_str(line);
                continue;
            }
            None if indent < 4 && run >= 3 => {
                fence = marker.map(|m| (m, run));
                out.push_str(line);
                continue;
            }
            None => {}
        }
        linkify_line(line, &mut out);
    }
    out
}

/// One line of prose: code spans, links, autolinks and HTML tags are copied; plain text between
/// them gets its local addresses linked.
fn linkify_line(line: &str, out: &mut String) {
    let bytes = line.as_bytes();
    let mut plain_start = 0;
    let mut ix = 0;
    while ix < bytes.len() {
        let copied_to = match bytes[ix] {
            b'\\' => Some((ix + 2).min(line.len())),
            b'`' => code_span_end(line, ix),
            b'[' => link_end(line, ix),
            b'<' => line[ix..].find('>').map(|close| ix + close + 1).filter(|end| !line[ix..*end].contains(' ')),
            _ => None,
        };
        let Some(end) = copied_to else {
            ix += 1;
            continue;
        };
        // `\` and multi-byte characters: stay on a character boundary
        let end = (end..=line.len()).find(|e| line.is_char_boundary(*e)).unwrap_or(line.len());
        link_plain(&line[plain_start..ix], out);
        let piece = &line[ix..end];
        if bytes[ix] == b'`' {
            out.push_str(&linked_code_span(piece).unwrap_or_else(|| piece.to_string()));
        } else {
            out.push_str(piece);
        }
        ix = end;
        plain_start = end;
    }
    link_plain(&line[plain_start..], out);
}

/// Plain text: local addresses without a scheme become Markdown links.
fn link_plain(text: &str, out: &mut String) {
    let mut from = 0;
    for link in find(text) {
        let address = &text[link.start..link.end];
        if link.url == address || address.to_ascii_lowercase().starts_with("www.") {
            continue; // GFM links these itself
        }
        out.push_str(&text[from..link.start]);
        out.push_str(&format!("[{address}]({})", link.url));
        from = link.end;
    }
    out.push_str(&text[from..]);
}

/// The end of the code span opening at `start` (a run of backticks), or `None` when it is not
/// closed on this line.
fn code_span_end(line: &str, start: usize) -> Option<usize> {
    let ticks = line[start..].bytes().take_while(|b| *b == b'`').count();
    let mut ix = start + ticks;
    while ix < line.len() {
        let rel = line[ix..].find('`')?;
        let at = ix + rel;
        let run = line[at..].bytes().take_while(|b| *b == b'`').count();
        if run == ticks {
            return Some(at + run);
        }
        ix = at + run;
    }
    None
}

/// A code span that holds only an address, as a link around that code span.
fn linked_code_span(span: &str) -> Option<String> {
    let inner = span.trim_matches('`').trim();
    let links = find(inner);
    let [link] = links.as_slice() else {
        return None;
    };
    (link.start == 0 && link.end == inner.len()).then(|| format!("[{span}]({})", link.url))
}

/// The end of the link (`[text](dest)`, `[text][ref]`) or image opening with the `[` at `start`;
/// `None` when the bracket does not open one.
fn link_end(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut depth = 0usize;
    let mut ix = start;
    let close = loop {
        match bytes.get(ix)? {
            b'\\' => ix += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break ix;
                }
            }
            _ => {}
        }
        ix += 1;
    };
    let (open, shut) = match bytes.get(close + 1) {
        Some(b'(') => (b'(', b')'),
        Some(b'[') => (b'[', b']'),
        _ => return None,
    };
    let mut depth = 0usize;
    for (offset, b) in bytes[close + 1..].iter().enumerate() {
        if *b == open {
            depth += 1;
        } else if *b == shut {
            depth -= 1;
            if depth == 0 {
                return Some(close + 1 + offset + 1);
            }
        }
    }
    None
}

/// Whether a link may go to the system without asking: web pages and e-mail. Anything else
/// (`file:`, `vscode:`, an app's own scheme) starts some other app, which a link in a README or in
/// Claude's answer should not do with one click.
pub fn opens_without_asking(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    ["http://", "https://", "mailto:"].iter().any(|scheme| lower.starts_with(scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_and_mail_links_open_without_asking() {
        assert!(opens_without_asking("https://example.com"));
        assert!(opens_without_asking("HTTP://localhost:3000"));
        assert!(opens_without_asking("mailto:a@b.test"));
        assert!(!opens_without_asking("file:///Applications/Calculator.app"));
        assert!(!opens_without_asking("vscode://file/etc/passwd"));
        assert!(!opens_without_asking("x-apple.systempreferences:"));
        assert!(!opens_without_asking("javascript:alert(1)"));
    }

    fn urls(text: &str) -> Vec<String> {
        find(text).into_iter().map(|link| link.url).collect()
    }

    #[test]
    fn finds_web_and_local_addresses() {
        assert_eq!(urls("See https://example.com/a?b=1, then www.rust-lang.org."), ["https://example.com/a?b=1", "https://www.rust-lang.org"]);
        assert_eq!(urls("  ➜  Local:   http://localhost:5173/"), ["http://localhost:5173/"]);
        assert_eq!(urls("Server running on [http://127.0.0.1:8000]."), ["http://127.0.0.1:8000"]);
        assert_eq!(urls("open localhost:3000/login or 127.0.0.1:8000"), ["http://localhost:3000/login", "http://127.0.0.1:8000"]);
        assert_eq!(urls("Herd serves klant-x.test (and api.klant-x.test/v1)"), ["http://klant-x.test", "http://api.klant-x.test/v1"]);
        assert_eq!(urls("Nuxt ➜ Local: http://[::1]:3000/"), ["http://[::1]:3000/"]);
        assert_eq!(urls("(https://en.wikipedia.org/wiki/Rust_(programming_language))"), ["https://en.wikipedia.org/wiki/Rust_(programming_language)"]);
        assert_eq!(urls("app at app.localhost:8080!"), ["http://app.localhost:8080"]);
    }

    #[test]
    fn leaves_lookalikes_alone() {
        for text in [
            "runs on localhost",
            "version 127.0.0.1",
            "ssh git@localhost:22",
            "src/user.test.ts and /etc/hosts.test",
            "UserTest.test",
            "foo.test.js",
            "localhost:abc",
            "http://",
            "e-mail me@example.com",
            "www.",
        ] {
            assert_eq!(urls(text), Vec::<String>::new(), "{text}");
        }
    }

    #[test]
    fn byte_ranges_cover_the_address() {
        let text = "Ga naar → localhost:5173.";
        let link = &find(text)[0];
        assert_eq!(&text[link.start..link.end], "localhost:5173");
    }

    #[test]
    fn markdown_links_local_addresses_and_code() {
        assert_eq!(linkify_markdown("Running at localhost:5173."), "Running at [localhost:5173](http://localhost:5173).");
        assert_eq!(linkify_markdown("Open `http://localhost:3000` now"), "Open [`http://localhost:3000`](http://localhost:3000) now");
        assert_eq!(linkify_markdown("Try `klant-x.test/login`"), "Try [`klant-x.test/login`](http://klant-x.test/login)");
        assert_eq!(linkify_markdown("- **Local:** 127.0.0.1:8000\n"), "- **Local:** [127.0.0.1:8000](http://127.0.0.1:8000)\n");
    }

    #[test]
    fn markdown_leaves_links_code_and_gfm_autolinks() {
        for text in [
            "See https://example.com and http://localhost:3000",
            "[the app](http://localhost:3000) and [localhost:3000](http://localhost:3000)",
            "[ref][localhost:3000]",
            "<http://localhost:3000> or <span>",
            "`npm run dev -- --host localhost:3000`",
            "```sh\ncurl localhost:3000\n```\n",
            "~~~\nlocalhost:3000\n~~~",
            "\\`localhost` text",
            "plain text without addresses",
        ] {
            assert_eq!(linkify_markdown(text), text, "{text}");
        }
    }

    #[test]
    fn markdown_after_a_fence_links_again() {
        let text = "```\nlocalhost:1\n```\nthen localhost:2";
        assert_eq!(linkify_markdown(text), "```\nlocalhost:1\n```\nthen [localhost:2](http://localhost:2)");
    }
}

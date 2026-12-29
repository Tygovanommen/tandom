//! Spotting a local dev server that Claude started, so the app can open it in a browser tab.
//!
//! Two signs are used:
//!
//! - The output of a command announces it: Vite's `➜  Local:   http://localhost:5173/`,
//!   Laravel's `Server running on [http://127.0.0.1:8000].`, Next's `- Local: http://localhost:3000`,
//!   Django's `Starting development server at http://127.0.0.1:8000/` ([`announced_url`]).
//! - Claude ran a command that starts a server ([`starts_server`]) and then names a local
//!   address in its answer ("The dev server runs at http://localhost:5173") ([`local_url`]).
//!   With a background command, Claude often does not read the output, so the first sign alone
//!   would miss it.
//!
//! Only local addresses count: `localhost` (and `*.localhost`), loopback IPs, `0.0.0.0`, and
//! `*.test` (Herd, Valet). `0.0.0.0` and `[::]` (listen on every interface) become `localhost`.

use std::net::{Ipv4Addr, Ipv6Addr};

/// Words that, on the same line as a local address, say that a server is up.
const ANNOUNCE_WORDS: &[&str] =
    &["local", "listen", "running", "server", "serving", "started", "ready", "available", "loopback", "browser"];

/// The local address a server announced in a command's output, if any: the first one on a line
/// that also says something like "Local", "listening" or "running". Addresses written as a value
/// (`APP_URL=http://localhost`, `"url": "http://localhost"`) are skipped: that is a config file
/// being shown, not a server starting.
pub fn announced_url(output: &str) -> Option<String> {
    let plain = strip_ansi(output);
    for line in plain.lines() {
        let mut rest_of_line = line.to_string();
        let mut found = None;
        for (start, end) in url_spans(line) {
            let before = line[..start].trim_end_matches(' ').chars().next_back();
            if matches!(before, Some('=' | '"' | '\'')) {
                continue;
            }
            if found.is_none() {
                found = local(&line[start..end]);
            }
            rest_of_line = rest_of_line.replace(&line[start..end], " ");
        }
        let Some(url) = found else {
            continue;
        };
        let words = rest_of_line.to_lowercase();
        if ANNOUNCE_WORDS.iter().any(|word| words.contains(word)) {
            return Some(url);
        }
    }
    None
}

/// The first local address in `text` (Claude's answer), if any.
pub fn local_url(text: &str) -> Option<String> {
    url_spans(text).into_iter().find_map(|(start, end)| local(&text[start..end]))
}

/// Whether the shell command `command` starts a dev server: `npm run dev`, `yarn start`,
/// `php artisan serve`, `symfony server:start`, `php -S`, `python -m http.server`,
/// `manage.py runserver`, `rails s`, `bin/dev`, `sail up`, ...
pub fn starts_server(command: &str) -> bool {
    let words: Vec<&str> = command.split(|c: char| c.is_whitespace() || ";&|()".contains(c)).filter(|w| !w.is_empty()).collect();
    let has = |name: &str| words.iter().any(|w| w.rsplit('/').next() == Some(name));
    let package_manager = has("npm") || has("yarn") || has("pnpm") || has("bun") || has("npx");
    words.iter().enumerate().any(|(ix, word)| {
        let lower = word.to_lowercase();
        // `dev:frontend`, `server:start`: the part before the colon
        let head = lower.split(':').next().unwrap_or("");
        let previous = ix.checked_sub(1).map(|p| words[p].rsplit('/').next().unwrap_or("").to_lowercase());
        matches!(head, "dev" | "serve" | "server" | "runserver" | "http.server" | "preview" | "storybook" | "vite" | "nodemon" | "uvicorn")
            || matches!(lower.as_str(), "bin/dev" | "./bin/dev")
            || (lower == "start" && package_manager)
            || (*word == "-S" && has("php"))
            || (lower == "s" && previous.as_deref() == Some("rails"))
            || (lower == "up" && matches!(previous.as_deref(), Some("compose" | "sail" | "docker-compose")))
            || (lower == "run" && previous.as_deref() == Some("flask"))
    })
}

/// Whether the result of tool `name` (with the one-line `summary` the parser made of its input)
/// shows what a command printed, so it may hold a server's announcement: a shell command, the
/// output of a background command, or a read of its output file.
pub fn shows_command_output(name: &str, summary: &str) -> bool {
    match name {
        "Bash" | "BashOutput" | "TaskOutput" | "Monitor" => true,
        "Read" => {
            let path = summary.trim();
            path.ends_with(".output") || path.ends_with(".log")
        }
        _ => false,
    }
}

/// Whether `a` and `b` are addresses of the same server: same port, and the same host, where
/// `localhost` and the loopback IPs count as one.
pub fn same_server(a: &str, b: &str) -> bool {
    match (origin(a), origin(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// The port of an address on this machine.
pub fn local_port(url: &str) -> Option<u16> {
    origin(url).filter(|(host, _)| host == "localhost").map(|(_, port)| port)
}

/// Whether something accepts connections at the host and port of `url`. An address that only
/// looks like an announcement (a source file or README with `Local: http://localhost:5173`
/// printed by Claude) has nothing behind it, and a tab for it would stay empty. Blocks for up to
/// `timeout` per address the host resolves to: call it off the UI thread.
pub fn answers(url: &str, timeout: std::time::Duration) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let Some((host, port)) = origin(url) else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs.into_iter().any(|addr| TcpStream::connect_timeout(&addr, timeout).is_ok())
}

/// The scheme of `url`, when it has one, and the rest. In `localhost:5173/login?next=http://…`
/// the `://` is not the address's own.
pub fn split_scheme(url: &str) -> Option<(&str, &str)> {
    url.split_once("://").filter(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

/// `(host, port)` of an address, with the loopback names as `localhost` and the scheme's
/// default port filled in.
fn origin(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = split_scheme(url).unwrap_or(("http", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = split_host_port(authority)?;
    let host = host.to_lowercase();
    let host = if is_loopback(&host) { "localhost".to_string() } else { host };
    let port = match port {
        Some(port) => port,
        None if scheme.eq_ignore_ascii_case("https") => 443,
        None => 80,
    };
    Some((host, port))
}

/// `url` with its host checked: `Some` (with `0.0.0.0` and `[::]` as `localhost`) when it is a
/// local address.
fn local(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let (host, port) = split_host_port(authority)?;
    let lower = host.to_lowercase();
    let is_local = is_loopback(&lower) || lower.ends_with(".localhost") || (lower.ends_with(".test") && lower.len() > 5);
    if !is_local {
        return None;
    }
    let host = if matches!(lower.as_str(), "0.0.0.0" | "::") { "localhost".to_string() } else { host.to_string() };
    let host = if host.contains(':') { format!("[{host}]") } else { host };
    let port = port.map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port}{path}", scheme.to_lowercase()))
}

/// `localhost`, `127.x.x.x`, `0.0.0.0`, `::1`, `::`.
fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
        || host.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// `localhost:3000` gives `("localhost", Some(3000))`, `[::1]:8000` gives `("::1", Some(8000))`.
/// `None` when there is no host or the port is not a number.
fn split_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    // user info is never part of a dev server's address
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        (host, after.strip_prefix(':'))
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some(port) => Some(port.parse::<u16>().ok()?),
        None => None,
    };
    Some((host, port))
}

/// Byte ranges of the `http://` and `https://` addresses in `text`. An address ends at
/// whitespace, a quote, a bracket or a backtick; trailing punctuation is not part of it.
fn url_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find("http") {
        let start = from + found;
        let after_scheme = if lower[start..].starts_with("https://") {
            start + 8
        } else if lower[start..].starts_with("http://") {
            start + 7
        } else {
            from = start + 4;
            continue;
        };
        let mut end = text[after_scheme..]
            .find(|c: char| c.is_whitespace() || "\"'`<>()]|{}".contains(c))
            .map_or(text.len(), |ix| after_scheme + ix);
        // `[::1]:8000`: the bracket of an IPv6 host is part of the address
        if text[after_scheme..].starts_with('[') {
            if let Some(close) = text[after_scheme..].find(']') {
                let past = after_scheme + close + 1;
                end = text[past..].find(|c: char| c.is_whitespace() || "\"'`<>()]|{}".contains(c)).map_or(text.len(), |ix| past + ix);
            }
        }
        while end > after_scheme && text[..end].ends_with(['.', ',', ';', ':', '!', '?', '*']) {
            end -= 1;
        }
        if end > after_scheme {
            spans.push((start, end));
        }
        from = end.max(start + 4);
    }
    spans
}

/// `text` without terminal colour codes (`ESC [ ... letter`).
pub(crate) fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcements_of_common_dev_servers() {
        let cases = [
            ("  VITE v5.0.0  ready in 300 ms\n\n  ➜  Local:   http://localhost:5173/\n  ➜  Network: use --host to expose", "http://localhost:5173/"),
            ("   INFO  Server running on [http://127.0.0.1:8000].\n\n  Press Ctrl+C to stop the server", "http://127.0.0.1:8000"),
            ("   ▲ Next.js 14.1.0\n   - Local:        http://localhost:3000\n", "http://localhost:3000"),
            ("Starting development server at http://127.0.0.1:8000/\nQuit the server with CONTROL-C.", "http://127.0.0.1:8000/"),
            ("Serving HTTP on 0.0.0.0 port 8000 (http://0.0.0.0:8000/) ...", "http://localhost:8000/"),
            ("* Listening on http://127.0.0.1:3000", "http://127.0.0.1:3000"),
            ("[Wed Dec 17 10:00:00 2026] PHP 8.3.0 Development Server (http://localhost:8080) started", "http://localhost:8080"),
            ("** Angular Live Development Server is listening on localhost:4200, open your browser on http://localhost:4200/ **", "http://localhost:4200/"),
            ("<i> [webpack-dev-server] Loopback: http://localhost:8080/", "http://localhost:8080/"),
            ("Nuxt 3.9  ➜ Local:    http://[::1]:3000/", "http://[::1]:3000/"),
        ];
        for (output, url) in cases {
            assert_eq!(announced_url(output).as_deref(), Some(url), "{output}");
        }
    }

    #[test]
    fn colour_codes_are_ignored() {
        let vite = "  \u{1b}[32m➜\u{1b}[39m  \u{1b}[1mLocal\u{1b}[22m:   \u{1b}[36mhttp://localhost:\u{1b}[1m5173\u{1b}[22m/\u{1b}[39m";
        assert_eq!(announced_url(vite).as_deref(), Some("http://localhost:5173/"));
    }

    #[test]
    fn config_values_and_remote_addresses_are_not_announcements() {
        for output in [
            "APP_URL=http://localhost:8000\nAPP_ENV=local",
            r#"  "url": "http://localhost:3000","#,
            "baseURL: 'http://localhost:3000' // local server",
            "  ➜  Network: http://192.168.1.20:5173/",
            "Server running at https://example.com",
            "HTTP/1.1 302 Found\nLocation: http://localhost:3000/login",
            "no address here, but a local server is running",
        ] {
            assert_eq!(announced_url(output), None, "{output}");
        }
    }

    #[test]
    fn local_addresses_in_text() {
        assert_eq!(local_url("The dev server runs at `http://localhost:5173`.").as_deref(), Some("http://localhost:5173"));
        assert_eq!(local_url("Open [the app](http://klant-x.test/login) to try it").as_deref(), Some("http://klant-x.test/login"));
        assert_eq!(local_url("Docs: https://vitejs.dev, app: http://0.0.0.0:4321/.").as_deref(), Some("http://localhost:4321/"));
        assert_eq!(local_url("See https://example.com and http://.test"), None);
        assert_eq!(local_url("no links"), None);
    }

    #[test]
    fn server_commands() {
        for command in [
            "npm run dev",
            "cd frontend && npm run dev -- --port 3001",
            "yarn dev",
            "pnpm run dev:frontend",
            "npm start",
            "bun run start",
            "npx vite --host",
            "php artisan serve",
            "symfony server:start -d",
            "php -S localhost:8000 -t public",
            "python3 -m http.server 8000",
            "python manage.py runserver",
            "bin/rails s",
            "rails s -p 3001",
            "./bin/dev",
            "./vendor/bin/sail up -d",
            "docker compose up",
            "flask run",
            "npm run preview",
            "npm run storybook",
        ] {
            assert!(starts_server(command), "{command}");
        }
        for command in [
            "git status",
            "npm install -D vite-plugin-x",
            "composer install --no-dev",
            "cargo test",
            "php artisan migrate",
            "git stash",
            "ls src/server.ts",
        ] {
            assert!(!starts_server(command), "{command}");
        }
    }

    #[test]
    fn which_results_show_command_output() {
        assert!(shows_command_output("Bash", "npm run dev"));
        assert!(shows_command_output("BashOutput", ""));
        assert!(shows_command_output("TaskOutput", ""));
        assert!(shows_command_output("Read", "/private/tmp/claude-501/tasks/b1.output"));
        assert!(shows_command_output("Read", "storage/logs/vite.log"));
        assert!(!shows_command_output("Read", "README.md"));
        assert!(!shows_command_output("Grep", "localhost"));
        assert!(!shows_command_output("WebFetch", "http://localhost:3000"));
    }

    #[test]
    fn same_server_compares_host_and_port() {
        assert!(same_server("http://localhost:5173/", "http://localhost:5173/about"));
        assert!(same_server("http://127.0.0.1:8000", "http://localhost:8000/"));
        assert!(same_server("http://0.0.0.0:8000", "localhost:8000"));
        assert!(same_server("http://klant-x.test", "http://KLANT-X.test:80/x"));
        assert!(!same_server("http://localhost:5173", "http://localhost:3000"));
        assert!(same_server("localhost:5173/login?next=http://a.test/", "http://localhost:5173"));
        assert!(!same_server("http://a.test", "https://a.test"));
        assert!(!same_server("", "http://localhost"));
    }

    #[test]
    fn answers_only_when_something_listens() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let timeout = std::time::Duration::from_millis(300);
        assert!(answers(&format!("http://127.0.0.1:{port}/"), timeout));
        drop(listener);
        // a program another test starts right now can hold on to the socket for a moment
        let closed = (0..20).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            !answers(&format!("http://127.0.0.1:{port}/"), timeout)
        });
        assert!(closed);
        assert!(!answers("not an address", timeout));
    }
}

//! HTTPS requests to the code hosts, through the system's `curl`. Everything, secrets included,
//! goes to it in a config read from stdin: never on the command line, where `ps` would show it.

use std::time::Duration;

use crate::env;

const TIMEOUT: Duration = Duration::from_secs(30);

/// An answer: its HTTP status and body. Status 0: there was no answer, and the body says why.
#[derive(Debug)]
pub(crate) struct Answer {
    pub status: u16,
    pub body: String,
}

/// `text` for a URL path or query: all but unreserved characters percent-encoded.
pub(crate) fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// *blocking*. A request with any method. Redirects are followed over HTTPS only (a build log is
/// on another host; curl does not send the `Authorization` header along to that one).
pub(crate) fn request(method: &str, url: &str, headers: &[String], body: Option<&str>) -> Answer {
    let failed = |body: String| Answer { status: 0, body };
    let Some(curl) = env::find("curl") else {
        return failed("curl is not installed.".into());
    };
    let host = crate::forge::host_of(url);
    let mut config = String::new();
    let mut line = |key: &str, value: &str| config.push_str(&format!("{key} = \"{}\"\n", quote(value)));
    line("url", url);
    // the tests talk to a server of their own on 127.0.0.1
    line("proto", if cfg!(test) { "=http,https" } else { "=https" });
    line("proto-redir", "=https");
    line("user-agent", "Tandom");
    line("header", "Accept: application/json");
    for header in headers {
        line("header", header);
    }
    line("max-time", &TIMEOUT.as_secs().to_string());
    line("write-out", "\n%{http_code}");
    if method != "GET" {
        line("request", method);
    } else {
        // curl would repeat another method on the redirect's target
        config.push_str("location\n");
    }
    let mut line = |key: &str, value: &str| config.push_str(&format!("{key} = \"{}\"\n", quote(value)));
    if let Some(body) = body {
        line("header", "Content-Type: application/json");
        line("data-raw", body);
    }
    let mut cmd = env::command(curl);
    cmd.args(["--silent", "--show-error", "--config", "-"]);
    let finished = match crate::proc::run(cmd, Some(config.into_bytes()), TIMEOUT + Duration::from_secs(5)) {
        Ok(finished) => finished,
        Err(e) => return failed(format!("could not run curl: {e}")),
    };
    let (done, out, err) = (finished.status.is_some(), finished.out(), finished.err());
    let (body, code) = out.rsplit_once('\n').unwrap_or(("", out.as_str()));
    match code.trim().parse::<u16>() {
        Ok(status) if done && status != 0 => Answer { status, body: body.to_string() },
        _ if !done => failed(format!("No answer from {host} within {} seconds", TIMEOUT.as_secs())),
        _ => match crate::forge::first_line(&err) {
            why if why.is_empty() => failed(format!("Could not reach {host}.")),
            why => failed(format!("Could not reach {host}: {why}")),
        },
    }
}

/// A value inside a double-quoted string of a curl config file.
pub(crate) fn quote(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
}

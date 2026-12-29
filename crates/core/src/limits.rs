//! The usage limits of the agents that do not tell them during a conversation. Claude Code does
//! ([`ClaudeEvent::RateLimits`](crate::agent::ClaudeEvent::RateLimits)); the others are asked
//! through their own CLI, which uses its own login: Tandom never reads their tokens.
//!
//! - Codex: `codex app-server`, JSON lines, `account/rateLimits/read`
//!   (<https://learn.chatgpt.com/docs/app-server>).
//! - Copilot: `copilot --headless --stdio`, the server the Copilot SDK talks to: JSON-RPC with
//!   `Content-Length` headers, `account.getQuota`. The protocol it runs conversations in (ACP)
//!   has no limits.
//! - Antigravity: `agy usage --json` (<https://antigravity.google/docs/plans/>).
//!
//! Written on 2026-12-29 after the published sources and documentation of these CLIs, and tested
//! with pretend ones. Not checked: any of them with a real account. The shape of Antigravity's
//! answer comes from other people's reports, as Google does not document it.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::acp::unix_time;
use crate::agent::{Provider, RateWindow};
use crate::proc::{terminate, TERM_GRACE};
use crate::text::str_field;

/// How long an agent gets to start and answer.
const TIMEOUT: Duration = Duration::from_secs(20);

/// An answer over this size is not one of these.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

/// How the limits of an agent get known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    /// Its sessions report them.
    Sessions,
    /// [`read`] asks for them.
    Asked,
    /// Not at all, and why.
    Never(&'static str),
}

pub fn source(provider: Provider) -> LimitSource {
    match provider {
        Provider::Claude => LimitSource::Sessions,
        Provider::Codex | Provider::Copilot | Provider::Antigravity => LimitSource::Asked,
        Provider::DeepSeek => LimitSource::Never("DeepSeek has no usage limits: you pay for what you use."),
        Provider::Kimi => LimitSource::Never("Kimi Code does not share its limits with Tandom. Type /usage in kimi in a terminal to see them."),
    }
}

/// *blocking* (starts the agent's CLI). The limits of the account it is signed in with; empty
/// when that has none.
pub fn read(provider: Provider) -> Result<Vec<RateWindow>, String> {
    if source(provider) != LimitSource::Asked {
        return Ok(Vec::new());
    }
    let program = provider.find_program().ok_or_else(|| provider.not_found())?;
    read_with(provider, &program, TIMEOUT)
}

fn read_with(provider: Provider, program: &Path, timeout: Duration) -> Result<Vec<RateWindow>, String> {
    let mut command = crate::env::command(program);
    command.current_dir(dirs::home_dir().unwrap_or_else(std::env::temp_dir));
    let name = provider.name();
    match provider {
        Provider::Codex => {
            command.arg("app-server");
            let hello = json!({ "clientInfo": { "name": "tandom", "title": "Tandom", "version": crate::update::CURRENT } });
            let mut server = Server::start(name, command, false, timeout)?;
            server.request(1, "initialize", hello)?;
            server.send(&json!({ "method": "initialized", "params": {} }))?;
            Ok(codex_windows(&server.request(2, "account/rateLimits/read", Value::Null)?))
        }
        Provider::Copilot => {
            command.args(["--headless", "--no-auto-update", "--stdio"]);
            let mut server = Server::start(name, command, true, timeout)?;
            // an older one does not know `connect`, and does without
            let greeted = server.request(1, "connect", json!({}));
            server.request(2, "account.getQuota", json!({})).map(|answer| copilot_windows(&answer)).map_err(|e| greeted.err().unwrap_or(e))
        }
        Provider::Antigravity => {
            command.args(["usage", "--json"]);
            let done = crate::proc::run(command, None, timeout).map_err(|e| format!("Could not start {name}: {e}"))?;
            if !done.ok() {
                let why = crate::forge::first_line(&done.err());
                return Err(if why.is_empty() { format!("{name} did not report its limits") } else { why });
            }
            let answer = serde_json::from_slice(&done.stdout).map_err(|_| format!("{name} did not report its limits"))?;
            Ok(antigravity_windows(&answer))
        }
        Provider::Claude | Provider::DeepSeek | Provider::Kimi => Ok(Vec::new()),
    }
}

// ---------------------------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------------------------

/// A window of which `used` is used (0.0 to 1.0), of only `part` of the agent when named.
fn window(kind: &str, part: Option<&str>, used: f64, resets_at: Option<u64>) -> RateWindow {
    RateWindow {
        kind: part.map_or_else(|| kind.to_string(), |part| format!("{kind}_{part}")),
        utilization: Some(used),
        resets_at: resets_at.filter(|at| *at > 0),
        status: Some(if used >= 1. { "rejected" } else { "allowed" }.to_string()),
    }
}

/// The name of a window by its length, as Claude Code names its own.
fn kind_of(minutes: u64) -> String {
    match minutes {
        300 => "five_hour".into(),
        10_080 => "seven_day".into(),
        40_000..=45_000 => "month".into(),
        0..=1_439 => format!("{}-hour limit", minutes.div_ceil(60)),
        _ => format!("{}-day limit", minutes.div_ceil(1_440)),
    }
}

fn codex_windows(answer: &Value) -> Vec<RateWindow> {
    let of = |limits: &Value, part: Option<&str>| -> Vec<RateWindow> {
        ["primary", "secondary"]
            .iter()
            .filter_map(|key| {
                let limit = limits.get(key)?;
                let used = limit.get("usedPercent")?.as_f64()? / 100.;
                let minutes = limit.get("windowDurationMins")?.as_u64()?;
                Some(window(&kind_of(minutes), part, used, limit.get("resetsAt").and_then(Value::as_u64)))
            })
            .collect()
    };
    let main = answer.get("rateLimits").unwrap_or(&Value::Null);
    let main_id = str_field(main, "limitId").unwrap_or("codex");
    let mut windows = of(main, None);
    // some models have limits of their own
    for (id, limits) in answer.get("rateLimitsByLimitId").and_then(Value::as_object).into_iter().flatten() {
        if id != main_id {
            windows.extend(of(limits, Some(str_field(limits, "limitName").unwrap_or(id))));
        }
    }
    windows
}

fn copilot_windows(answer: &Value) -> Vec<RateWindow> {
    let Some(quotas) = answer.get("quotaSnapshots").and_then(Value::as_object) else {
        return Vec::new();
    };
    quotas
        .iter()
        .filter_map(|(id, quota)| {
            // -1: unlimited; 0: not in the plan
            let included = quota.get("entitlementRequests")?.as_f64()?;
            if included <= 0. || quota.get("isUnlimitedEntitlement").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let used = 1. - quota.get("remainingPercentage")?.as_f64()? / 100.;
            let part = if id == "premium_interactions" { "premium requests" } else { id };
            Some(window("month", Some(part), used, str_field(quota, "resetDate").and_then(unix_time)))
        })
        .collect()
}

fn antigravity_windows(answer: &Value) -> Vec<RateWindow> {
    let list = |value: &Value, key: &str| value.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let groups = answer.pointer("/command/data").map(|data| list(data, "groups")).unwrap_or_default();
    let mut windows = Vec::new();
    for group in &groups {
        let name = str_field(group, "name").unwrap_or_default();
        let part = name.strip_suffix(" Models").or_else(|| name.strip_suffix(" models")).unwrap_or(name);
        for bucket in list(group, "buckets") {
            let kind = match str_field(&bucket, "window") {
                Some("5h") => "five_hour",
                Some("weekly") => "seven_day",
                _ => continue,
            };
            let Some(left) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            let resets_at = str_field(&bucket, "reset_time").and_then(unix_time);
            windows.push(window(kind, Some(part).filter(|part| !part.is_empty()), 1. - left, resets_at));
        }
    }
    windows
}

// ---------------------------------------------------------------------------------------------
// Asking
// ---------------------------------------------------------------------------------------------

/// A CLI that answers JSON-RPC on its stdin and stdout; stopped when dropped.
struct Server {
    name: &'static str,
    child: Mutex<Option<std::process::Child>>,
    stdin: ChildStdin,
    messages: Receiver<Value>,
    /// Messages go with a `Content-Length` header instead of on a line each.
    headers: bool,
    deadline: Instant,
}

impl Server {
    fn start(name: &'static str, mut command: Command, headers: bool, timeout: Duration) -> Result<Server, String> {
        let failed = |e: String| format!("Could not start {name}: {e}");
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| failed(e.to_string()))?;
        let pipes = (child.stdin.take(), child.stdout.take());
        let child = Mutex::new(Some(child));
        let (Some(stdin), Some(stdout)) = pipes else {
            terminate(&child, Duration::ZERO, true);
            return Err(failed("no pipes to the process".into()));
        };
        let (sender, messages) = channel();
        let server = Server { name, child, stdin, messages, headers, deadline: Instant::now() + timeout };
        std::thread::Builder::new()
            .name("limits-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                while let Some(message) = next_message(&mut reader) {
                    if sender.send(message).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| failed(e.to_string()))?;
        Ok(server)
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        let text = message.to_string();
        let framed = if self.headers { format!("Content-Length: {}\r\n\r\n{text}", text.len()) } else { format!("{text}\n") };
        let sent = self.stdin.write_all(framed.as_bytes()).and_then(|_| self.stdin.flush());
        sent.map_err(|_| format!("{} stopped before it reported its limits", self.name))
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value, String> {
        let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.send(&message)?;
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            let answer = self.messages.recv_timeout(left).map_err(|_| format!("{} did not report its limits", self.name))?;
            // it has notifications and questions of its own
            if answer.get("method").is_some() || answer.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            return match answer.get("error") {
                Some(error) => Err(str_field(error, "message").map_or_else(|| format!("{} did not report its limits", self.name), String::from)),
                None => Ok(answer.get("result").cloned().unwrap_or_default()),
            };
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // installed with npm, the program itself is a child of the one started here
        terminate(&self.child, TERM_GRACE, true);
        if let Some(mut child) = self.child.get_mut().ok().and_then(Option::take) {
            let _ = child.wait();
        }
    }
}

/// The next message, on a line of its own or after a `Content-Length` header; `None` at the end.
fn next_message(reader: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        let line = String::from_utf8_lossy(&line);
        let line = line.trim();
        if let Some((_, value)) = line.split_once(':').filter(|(key, _)| key.eq_ignore_ascii_case("content-length")) {
            length = value.trim().parse::<usize>().ok();
        } else if line.is_empty() {
            if let Some(length) = length.take() {
                if length > MAX_MESSAGE {
                    return None;
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).ok()?;
                if let Ok(message) = serde_json::from_slice(&body) {
                    return Some(message);
                }
            }
        } else if let Ok(message @ Value::Object(_)) = serde_json::from_str(line) {
            return Some(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(windows: &[RateWindow]) -> Vec<(&str, u64, Option<u64>)> {
        windows.iter().map(|w| (w.kind.as_str(), (w.utilization.unwrap() * 100.).round() as u64, w.resets_at)).collect()
    }

    #[test]
    fn codex_answers() {
        let main = json!({"limitId":"codex","primary":{"usedPercent":76,"windowDurationMins":300,"resetsAt":1797542400},"secondary":{"usedPercent":100,"windowDurationMins":10080,"resetsAt":null}});
        let spark = json!({"limitName":"Spark","primary":{"usedPercent":5,"windowDurationMins":300},"secondary":null});
        let windows = codex_windows(&json!({"rateLimits":main,"rateLimitsByLimitId":{"codex":main,"codex_other":spark}}));
        assert_eq!(short(&windows), [("five_hour", 76, Some(1_797_542_400)), ("seven_day", 100, None), ("five_hour_Spark", 5, None)]);
        assert_eq!(windows[1].status.as_deref(), Some("rejected"));
        assert!(codex_windows(&json!({"rateLimits":{"primary":null,"secondary":null}})).is_empty());
        assert_eq!([kind_of(43_200), kind_of(60), kind_of(2_880)], ["month", "1-hour limit", "2-day limit"]);
    }

    #[test]
    fn copilot_answers() {
        let quota = |included: i64, left: f64| json!({"isUnlimitedEntitlement":included < 0,"entitlementRequests":included,"remainingPercentage":left,"resetDate":"2027-01-01T00:00:00Z"});
        let windows = copilot_windows(&json!({"meters":[],"quotaSnapshots":{"chat":quota(-1, 100.),"completions":quota(0, 0.),"premium_interactions":quota(300, 9.5)}}));
        assert_eq!(short(&windows), [("month_premium requests", 91, Some(1_798_761_600))]);
        assert!(copilot_windows(&json!({})).is_empty());
    }

    #[test]
    fn antigravity_answers() {
        let windows = antigravity_windows(&json!({"command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"window":"weekly","remaining_fraction":0.25,"reset_time":"2027-01-01T00:00:00Z"},
                {"window":"5h","remaining_fraction":1.0,"reset_time":"1970-01-01T00:00:00Z"},
                {"window":"5h"}]},
            {"name":"Claude and GPT models","buckets":[{"window":"weekly","remaining_fraction":0.0}]},
            {"name":"About"}]}}}));
        assert_eq!(short(&windows), [("seven_day_Gemini", 75, Some(1_798_761_600)), ("five_hour_Gemini", 0, None), ("seven_day_Claude and GPT", 100, None)]);
        assert!(antigravity_windows(&json!({"groups":3})).is_empty());
    }

    #[test]
    fn messages_on_lines_and_after_headers() {
        let text = "log line\n{\"id\":1}\nContent-Length: 8\r\nX: y\r\n\r\n{\"id\":2}Content-Length: 8\r\n\r\n{\"id\":3}";
        let mut reader = BufReader::new(text.as_bytes());
        let ids: Vec<Value> = std::iter::from_fn(|| next_message(&mut reader)).map(|m| m["id"].clone()).collect();
        assert_eq!(ids, [1, 2, 3]);
    }

    #[cfg(unix)]
    fn fake(dir: &Path, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("cli");
        std::fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn it_asks_codex() {
        let tmp = tempfile::tempdir().unwrap();
        let program = fake(
            tmp.path(),
            r#"[ "$1" = app-server ] || exit 1
while read -r line; do case "$line" in
  *'"initialize"'*) echo '{"method":"note"}'; echo '{"id":1,"result":{}}';;
  *'account/rateLimits/read'*) echo '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":90,"windowDurationMins":300}}}}';;
esac; done"#,
        );
        assert_eq!(short(&read_with(Provider::Codex, &program, TIMEOUT).unwrap()), [("five_hour", 90, None)]);
        let program = fake(tmp.path(), r#"while read -r line; do echo '{"id":1,"error":{"code":1,"message":"Not signed in"}}'; done"#);
        assert_eq!(read_with(Provider::Codex, &program, TIMEOUT), Err("Not signed in".into()));
        let program = fake(tmp.path(), "sleep 30");
        assert_eq!(read_with(Provider::Codex, &program, Duration::from_millis(200)), Err("Codex did not report its limits".into()));
    }

    #[cfg(unix)]
    #[test]
    fn it_asks_copilot_with_headers() {
        let tmp = tempfile::tempdir().unwrap();
        // `connect` is unknown to it; it answers once each request has come in whole
        let program = fake(
            tmp.path(),
            r#"[ "$1" = --headless ] || exit 1
say() { printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"; }
ask() { read -r header; read -r blank; length=$(printf %s "$header" | tr -dc 0-9); dd bs=1 count="$length" 2>/dev/null; }
case "$(ask)" in *'"connect"'*) say '{"id":1,"error":{"code":-32601,"message":"Unhandled method connect"}}';; esac
case "$(ask)" in *'"account.getQuota"'*) say '{"id":2,"result":{"quotaSnapshots":{"premium_interactions":{"entitlementRequests":300,"remainingPercentage":20}}}}';; esac"#,
        );
        assert_eq!(short(&read_with(Provider::Copilot, &program, TIMEOUT).unwrap()), [("month_premium requests", 80, None)]);
    }
}

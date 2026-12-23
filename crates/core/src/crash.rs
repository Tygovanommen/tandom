//! What a crash report needs beyond the panic message: which build ran and where it was loaded,
//! so `scripts/symbolicate.py` can name the functions in it, and the reports macOS itself writes
//! for crashes that are no Rust panic (an exception in AppKit, a bad memory access), which the
//! panic hook of [`crate::log`] never sees.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Where macOS puts crash reports, below the home folder.
const REPORTS: &str = "Library/Logs/DiagnosticReports";
/// How many frames of a thread are shown.
const FRAMES: usize = 40;

/// The line of a crash report with the number of the process.
const PROCESS: &str = "Process: ";

/// "Process: 123", "Build: <uuid>" and "Load address: 0x…" of the running program, a line each;
/// the last two only where they are known. The symbols of a release carry the same UUID.
pub(crate) fn process_lines() -> String {
    let process = format!("{PROCESS}{}\n", std::process::id());
    #[cfg(target_os = "macos")]
    if let Some((base, uuid)) = image() {
        return process + &lines_for(&uuid, base);
    }
    process
}

fn lines_for(uuid: &str, base: u64) -> String {
    format!("Build: {}\nLoad address: {base:#x}\n", uuid.to_uppercase())
}

/// The address the program is loaded at and the UUID the linker gave it.
#[cfg(target_os = "macos")]
fn image() -> Option<(u64, String)> {
    const MAGIC_64: u32 = 0xfeed_facf;
    const HEADER_BYTES: usize = 32;
    const LC_UUID: u32 = 0x1b;
    extern "C" {
        fn _dyld_get_image_header(index: u32) -> *const u8;
    }
    // SAFETY: image 0 is the program itself, which stays mapped. Its header gives the number of
    // load commands that follow it, and every command its own length.
    unsafe {
        let base = _dyld_get_image_header(0);
        let u32_at = |offset: usize| base.add(offset).cast::<u32>().read_unaligned();
        if base.is_null() || u32_at(0) != MAGIC_64 {
            return None;
        }
        let mut at = HEADER_BYTES;
        for _ in 0..u32_at(16) {
            if u32_at(at) == LC_UUID {
                let hex: String = (0..16).map(|ix| format!("{:02x}", *base.add(at + 8 + ix))).collect();
                let uuid = format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);
                return Some((base as u64, uuid));
            }
            at += u32_at(at + 4) as usize;
        }
    }
    None
}

/// *blocking*. The newest report macOS wrote about a crash of this program since the last call,
/// as text. `seen` is the file that remembers up to when they were looked at; without it (the
/// first start that does this) older crashes are left alone.
pub(crate) fn system_report(seen: &Path) -> Option<String> {
    let program = std::env::current_exe().ok()?;
    newest_report(&dirs::home_dir()?.join(REPORTS), seen, &program.to_string_lossy())
}

/// Leaves out macOS's report of the crash in `ours`, a report with [`process_lines`]: it is about
/// the same crash, and macOS may still be writing it.
pub(crate) fn skip_report_of(ours: &str, seen: &Path) {
    let process = ours.lines().find_map(|line| line.strip_prefix(PROCESS)?.parse().ok());
    let since = read_seen(seen).map_or_else(|| unix(SystemTime::now()), |(since, _)| since);
    write_seen(seen, since, process);
}

/// What the `seen` file holds: the time of the newest report that was looked at, and the process
/// whose report is left out.
fn read_seen(seen: &Path) -> Option<(u64, Option<u64>)> {
    let text = fs::read_to_string(seen).ok()?;
    let mut numbers = text.split_whitespace().map(|part| part.parse::<u64>().ok());
    Some((numbers.next()??, numbers.next().flatten()))
}

fn write_seen(seen: &Path, since: u64, process: Option<u64>) {
    let process = process.map(|process| format!(" {process}")).unwrap_or_default();
    let _ = fs::write(seen, format!("{since}{process}"));
}

fn unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn newest_report(folder: &Path, seen: &Path, program: &str) -> Option<String> {
    let Some((since, known)) = read_seen(seen) else {
        write_seen(seen, unix(SystemTime::now()), None);
        return None;
    };
    let name = Path::new(program).file_name()?.to_string_lossy().into_owned();
    let mut new: Vec<_> = fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| {
            let file = entry.file_name();
            let file = file.to_string_lossy();
            file.starts_with(&format!("{name}-")) && file.ends_with(".ips")
        })
        .filter_map(|entry| Some((unix(entry.metadata().ok()?.modified().ok()?), entry.path())))
        .filter(|(time, _)| *time > since)
        .collect();
    new.sort();
    let (time, report) = new.iter().rev().find_map(|(time, path)| {
        let text = fs::read_to_string(path).ok()?;
        Some((time, describe(&text, program, known)?))
    })?;
    write_seen(seen, *time, known);
    Some(report)
}

/// Whether `path` in a report is `program`. macOS writes `/Users/USER/…` for the user's name and
/// one `*` for the folders it does not want to name.
fn same_program(path: &str, program: &str) -> bool {
    let parts = |path: &str| -> Vec<String> { path.strip_prefix("/private").unwrap_or(path).split('/').map(str::to_string).collect() };
    let (path, program) = (parts(path), parts(program));
    let same = |path: &[String], program: &[String]| path.len() == program.len() && path.iter().zip(program).all(|(a, b)| a == b || a == "USER");
    match path.iter().position(|part| part == "*") {
        Some(at) => {
            let after = path.len() - at - 1;
            program.len() >= path.len() && same(&path[..at], &program[..at]) && same(&path[at + 1..], &program[program.len() - after..])
        }
        None => same(&path, &program),
    }
}

/// The part of an `.ips` report (a line of JSON, then a JSON object) that says what went wrong;
/// `None` when it is about another program or process `known`, or not a crash.
fn describe(ips: &str, program: &str, known: Option<u64>) -> Option<String> {
    let body: Value = serde_json::from_str(ips.split_once('\n')?.1).ok()?;
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    if !same_program(&text(&body, "procPath"), program) || (known.is_some() && body.get("pid").and_then(Value::as_u64) == known) {
        return None;
    }
    let exception = body.get("exception")?;
    let images = body.get("usedImages").and_then(Value::as_array)?;
    let mut out = format!(
        "macOS crash report of Tandom {}, {}\n",
        text(body.get("bundleInfo").unwrap_or(&Value::Null), "CFBundleShortVersionString"),
        text(&body, "captureTime"),
    );
    out.push_str(&format!("{} {} {}\n", text(exception, "type"), text(exception, "signal"), text(exception, "subtype")));
    if let Some(ended) = body.get("termination") {
        out.push_str(&format!("{}\n", text(ended, "indicator")));
        for reason in ended.get("reasons").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            out.push_str(&format!("{reason}\n"));
        }
    }
    // What the frameworks had to say about it.
    for said in body.get("asi").and_then(Value::as_object).into_iter().flat_map(|asi| asi.values()).filter_map(Value::as_array).flatten() {
        out.push_str(&format!("{}\n", said.as_str().unwrap_or_default().trim_end()));
    }
    let own = images.iter().position(|image| same_program(&text(image, "path"), program));
    if let Some(image) = own.map(|ix| &images[ix]) {
        out.push_str(&lines_for(&text(image, "uuid"), image.get("base").and_then(Value::as_u64).unwrap_or(0)));
    }

    let frames = |title: &str, frames: &Value| {
        let mut out = format!("\n{title}:\n");
        for (ix, frame) in frames.as_array().into_iter().flatten().take(FRAMES).enumerate() {
            let number = |key: &str| frame.get(key).and_then(Value::as_u64);
            let image = number("imageIndex").map(|ix| ix as usize);
            let found = image.and_then(|ix| images.get(ix)).unwrap_or(&Value::Null);
            let address = found.get("base").and_then(Value::as_u64).unwrap_or(0) + number("imageOffset").unwrap_or(0);
            // A stripped program has hardly any names, and the nearest one says nothing.
            let symbol = text(frame, "symbol");
            let symbol = if symbol.is_empty() || symbol == "_mh_execute_header" { "<unknown>".into() } else { symbol };
            // Our own frames as a backtrace of Rust has them, for `scripts/symbolicate.py`.
            let library = if image.is_some() && image == own { String::new() } else { format!(" ({})", text(found, "name")) };
            out.push_str(&format!("{ix:4}: {address:#18x} - {symbol}{library}\n"));
        }
        out
    };
    // Of an Objective-C exception the crashed thread only shows who gave up on it.
    if let Some(thrown) = body.get("lastExceptionBacktrace") {
        out.push_str(&frames("Exception thrown at", thrown));
    }
    let crashed = body.get("faultingThread").and_then(Value::as_u64).unwrap_or(0) as usize;
    if let Some(thread) = body.get("threads").and_then(|threads| threads.get(crashed)) {
        out.push_str(&frames(&format!("Thread {crashed} '{}'", text(thread, "name")), thread.get("frames").unwrap_or(&Value::Null)));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const PROGRAM: &str = "/Applications/Tandom.app/Contents/MacOS/tandom";

    fn ips(path: &str) -> String {
        let body = serde_json::json!({
            "procPath": path,
            "pid": 77,
            "captureTime": "2026-12-18 18:52:04.6503 +0100",
            "bundleInfo": { "CFBundleShortVersionString": "0.5.3" },
            "exception": { "type": "EXC_BREAKPOINT", "signal": "SIGTRAP" },
            "termination": { "indicator": "Trace/BPT trap: 5" },
            "asi": { "CoreFoundation": ["*** Terminating app\n"] },
            "faultingThread": 1,
            "threads": [{ "frames": [] }, { "name": "main", "frames": [
                { "imageOffset": 16, "symbol": "+[NSApplication _crashOnException:]", "imageIndex": 1 },
                { "imageOffset": 32, "imageIndex": 0 },
            ] }],
            "lastExceptionBacktrace": [{ "imageOffset": 48, "symbol": "_mh_execute_header", "imageIndex": 0 }],
            "usedImages": [
                { "base": 4096, "uuid": "6d767900-aa", "path": path, "name": "tandom" },
                { "base": 8192, "path": "/System/AppKit", "name": "AppKit" },
            ],
        });
        format!("{{\"app_name\":\"tandom\"}}\n{body}")
    }

    #[test]
    fn describes_a_report() {
        let text = describe(&ips(PROGRAM), PROGRAM, None).unwrap();
        for part in [
            "of Tandom 0.5.3, 2026-12-18 18:52:04",
            "EXC_BREAKPOINT SIGTRAP",
            "*** Terminating app\n",
            "Build: 6D767900-AA\nLoad address: 0x1000\n",
            "Exception thrown at:\n   0:             0x1030 - <unknown>\n",
            "Thread 1 'main':\n   0:             0x2010 - +[NSApplication _crashOnException:] (AppKit)\n   1:             0x1020 - <unknown>\n",
        ] {
            assert!(text.contains(part), "no {part:?} in\n{text}");
        }
        assert_eq!(describe("", PROGRAM, None), None);
        assert_eq!(describe("{}\nnot json", PROGRAM, None), None);
        assert_eq!(describe("{}\n{}", PROGRAM, None), None);
    }

    #[test]
    fn only_this_program_counts() {
        assert!(same_program(PROGRAM, PROGRAM));
        assert!(same_program("/Users/USER/Applications/Tandom.app/x", "/Users/jan/Applications/Tandom.app/x"));
        assert!(same_program("/private/tmp/*/tandom", "/tmp/a/tandom"));
        assert!(same_program("/private/tmp/*/Tandom.app/x", "/tmp/a/b/c/Tandom.app/x"));
        assert!(!same_program("/tmp/*/tandom", "/tmp/tandom"));
        assert!(!same_program("/tmp/*/tandom", PROGRAM));
        assert_eq!(describe(&ips("/tmp/*/Tandom.app/Contents/MacOS/tandom"), PROGRAM, None), None);
    }

    #[test]
    fn every_report_is_told_once() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, seen) = (dir.path(), dir.path().join("seen"));
        let write = |name: &str, path: &str, age: u64| {
            let file = fs::File::create(folder.join(name)).unwrap();
            fs::write(folder.join(name), ips(path)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        write("tandom-1.ips", PROGRAM, 100);
        // the first look only takes note of the time
        assert_eq!(newest_report(folder, &seen, PROGRAM), None);
        assert_eq!(newest_report(folder, &seen, PROGRAM), None);
        fs::write(&seen, (unix(SystemTime::now()) - 50).to_string()).unwrap();
        write("tandom-2.ips", PROGRAM, 20);
        write("tandom-3.ips", "/tmp/*/tandom", 10);
        write("other-4.ips", PROGRAM, 5);
        assert!(newest_report(folder, &seen, PROGRAM).is_some());
        assert_eq!(newest_report(folder, &seen, PROGRAM), None);
        // a crash that is known already, and then another one
        skip_report_of("Tandom crashed\nProcess: 77\nBuild: x", &seen);
        write("tandom-5.ips", PROGRAM, 0);
        assert_eq!(newest_report(folder, &seen, PROGRAM), None);
        skip_report_of("Tandom crashed\nProcess: 78\n", &seen);
        assert!(newest_report(folder, &seen, PROGRAM).is_some());
        assert_eq!(newest_report(folder, &seen, PROGRAM), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn knows_its_own_build() {
        let (base, uuid) = image().unwrap();
        let out = std::process::Command::new("dwarfdump").arg("--uuid").arg(std::env::current_exe().unwrap()).output();
        assert!(base > 0 && uuid.len() == 36);
        // only with Xcode's tools
        if let Some(out) = out.ok().filter(|out| out.status.success()) {
            assert!(String::from_utf8_lossy(&out.stdout).contains(&uuid.to_uppercase()));
        }
    }
}

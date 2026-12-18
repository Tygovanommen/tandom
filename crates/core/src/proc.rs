//! Child processes of the agent CLIs: stopping them (and what they started), their stderr, and
//! the threads that read them.

use std::io::Read;
use std::process::{Child, ChildStderr, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a process gets to exit after SIGTERM before it is killed.
pub(crate) const TERM_GRACE: Duration = Duration::from_secs(2);

/// At most this much of stderr is kept for the error message.
pub(crate) const STDERR_BYTES: usize = 8 * 1024;

/// Ends a process, politely first: SIGTERM, then a kill when it is still there after `grace` (at
/// once when `grace` is zero, or when the signal could not be sent). `child` is shared with
/// whoever reaps it; `None` in it means that already happened, and then nothing is done. This
/// does not wait for the process after the kill.
///
/// With `tree`, the processes it had started are ended too: Codex runs each command in a session
/// of its own, so they would outlive it. Without, the CLI is trusted to stop its own commands.
pub(crate) fn terminate(child: &Mutex<Option<Child>>, grace: Duration, tree: bool) {
    let Some(pid) = lock(child).as_ref().map(Child::id) else {
        return;
    };
    // before it dies: afterwards they are no longer its children
    let started = if tree { descendants(pid) } else { Vec::new() };
    let running = lock(child).as_mut().is_some_and(|process| matches!(process.try_wait(), Ok(None)));
    let asked = running && !grace.is_zero() && signal(pid, "TERM");
    let deadline = Instant::now() + if asked { grace } else { Duration::ZERO };
    loop {
        {
            let mut guard = lock(child);
            let Some(process) = guard.as_mut() else {
                break;
            };
            if matches!(process.try_wait(), Ok(Some(_))) {
                break;
            }
            if Instant::now() >= deadline {
                let _ = process.kill();
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    end_all(&started);
}

/// [`terminate`] for a process nobody else reaps, with [`TERM_GRACE`]; reaps it.
pub(crate) fn terminate_owned(child: Child) {
    let child = Mutex::new(Some(child));
    terminate(&child, TERM_GRACE, false);
    if let Some(mut child) = child.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner()) {
        let _ = child.wait();
    }
}

/// The processes below `pid` (children, their children, …). Empty where that can not be asked.
fn descendants(pid: u32) -> Vec<u32> {
    let Ok(out) = crate::env::command("ps").args(["-A", "-o", "pid=,ppid="]).stdin(Stdio::null()).stderr(Stdio::null()).output()
    else {
        return Vec::new();
    };
    let pairs: Vec<(u32, u32)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        })
        .collect();
    tree_below(pid, &pairs)
}

/// The pids below `root` in a list of `(pid, parent pid)`, parents before their children.
fn tree_below(root: u32, pairs: &[(u32, u32)]) -> Vec<u32> {
    let mut found = Vec::new();
    let mut next = vec![root];
    while let Some(parent) = next.pop() {
        for &(pid, ppid) in pairs {
            if ppid == parent && pid != root && !found.contains(&pid) {
                found.push(pid);
                next.push(pid);
            }
        }
    }
    found
}

/// SIGTERM to each of `pids`, and a moment later SIGKILL to those still there.
fn end_all(pids: &[u32]) {
    if pids.is_empty() {
        return;
    }
    for pid in pids {
        signal(*pid, "TERM");
    }
    std::thread::sleep(Duration::from_millis(300));
    for pid in pids {
        if alive(*pid) {
            signal(*pid, "KILL");
        }
    }
}

/// Whether process `pid` still exists.
pub(crate) fn alive(pid: u32) -> bool {
    kill(&["-0".to_string(), pid.to_string()])
}

/// Sends a signal (`INT`, `TERM`, `KILL`) to a process. False when that did not work (then the
/// caller kills it).
pub(crate) fn signal(pid: u32, name: &str) -> bool {
    kill(&[format!("-{name}"), pid.to_string()])
}

fn kill(args: &[String]) -> bool {
    crate::env::command("kill")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Keeps the last [`STDERR_BYTES`] of stderr.
pub(crate) fn collect_stderr(mut stderr: ChildStderr, buffer: &Mutex<Vec<u8>>) {
    let mut chunk = [0u8; 4096];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                let mut buffer = lock(buffer);
                buffer.extend_from_slice(&chunk[..n]);
                if buffer.len() > STDERR_BYTES {
                    let cut = buffer.len() - STDERR_BYTES;
                    buffer.drain(..cut);
                }
            }
        }
    }
}

/// Joins a thread if it ends within `limit`; otherwise lets it finish on its own. Never joins
/// the current thread.
pub(crate) fn join_within(handle: JoinHandle<()>, limit: Duration) {
    if handle.thread().id() == std::thread::current().id() {
        return;
    }
    let deadline = Instant::now() + limit;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = handle.join();
}

/// Locks a mutex; a panic in another thread (for example in the callback) does not spread.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_trees() {
        let pairs = [(10, 1), (11, 10), (12, 11), (13, 1), (14, 12), (15, 13)];
        assert_eq!(tree_below(10, &pairs), vec![11, 12, 14]);
        assert!(tree_below(99, &pairs).is_empty());
    }
}

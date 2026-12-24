//! Child processes: running a program to its end ([`run`]: git, gh, curl, ...), and for the agent
//! CLIs stopping them (and what they started), their stderr, and the threads that read them.

use std::io::{Read, Write};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wait_timeout::ChildExt as _;

/// How long a process gets to exit after SIGTERM before it is killed.
pub(crate) const TERM_GRACE: Duration = Duration::from_secs(2);

/// At most this much of stderr is kept for the error message.
pub(crate) const STDERR_BYTES: usize = 8 * 1024;

/// How long the output of a process that has ended is waited for. What it wrote itself is in the
/// pipes already; only something it left running can keep them open longer.
const DRAIN: Duration = Duration::from_secs(2);

/// What a program that ran to its end (or was stopped) gave.
pub(crate) struct Finished {
    /// `None`: it did not finish in time and was stopped.
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Finished {
    pub fn ok(&self) -> bool {
        self.status.is_some_and(|status| status.success())
    }
    pub fn out(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub fn err(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// *blocking*. Runs `command` with `input` on its stdin (nothing: an empty stdin) and collects
/// what it prints, for at most `timeout`. The error is that it could not be started.
///
/// The program gets a session, and so a process group, of its own. When the time is up the whole group is stopped,
/// SIGTERM first, so git takes its lock files along; ending only the program would leave the ssh,
/// hook or credential helper it started behind. Such a helper may also outlive a program that
/// did finish, with the pipes still open: this returns [`DRAIN`] later all the same.
pub(crate) fn run(command: Command, input: Option<Vec<u8>>, timeout: Duration) -> std::io::Result<Finished> {
    run_until(command, input, timeout, None)
}

/// How often [`run_until`] looks whether it has to stop.
const CANCEL_POLL: Duration = Duration::from_millis(100);

/// [`run`] that also stops the program (as when the time is up) once `cancel` is set.
pub(crate) fn run_until(
    mut command: Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<Finished> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Not just a process group: when Tandom was started from a terminal that is a background
        // job there, and whatever wants the terminal (an interactive zsh, ssh that asks for a
        // passphrase) is stopped until the time is up. Without a terminal it goes on or fails.
        // SAFETY: `setsid` is async-signal-safe.
        unsafe {
            command.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
        }
    }
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    // Written from a thread: more than fits in the pipe would block this one while the program
    // blocks on a full stdout.
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let stdout = child.stdout.take().map(Collected::from);
    let stderr = child.stderr.take().map(Collected::from);
    let ends = Instant::now() + timeout;
    let status = loop {
        let left = ends.saturating_duration_since(Instant::now());
        let step = if cancel.is_some() { left.min(CANCEL_POLL) } else { left };
        match child.wait_timeout(step) {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < ends && !cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) => {}
            _ => {
                stop_group(&mut child);
                break None;
            }
        }
    };
    let deadline = Instant::now() + DRAIN;
    let take = |pipe: Option<Collected>| pipe.map(|pipe| pipe.take(deadline)).unwrap_or_default();
    Ok(Finished { status, stdout: take(stdout), stderr: take(stderr) })
}

/// Stops `child` and the rest of its process group, and reaps it.
fn stop_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let group = child.id() as libc::pid_t;
        // SAFETY: plain system calls. `child` is not reaped yet, so the group is still its own.
        unsafe { libc::killpg(group, libc::SIGTERM) };
        let deadline = Instant::now() + TERM_GRACE;
        // Not `try_wait`: that reaps the child, after which the number may be another's.
        while !exited(group) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: as above. Also when the program itself is gone: a helper may ignore SIGTERM.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Whether child `pid` has ended, leaving it to be reaped.
#[cfg(unix)]
fn exited(pid: libc::pid_t) -> bool {
    // SAFETY: `info` is plain data that waitid fills in; WNOWAIT leaves the child as it is.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let result = libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT);
        result != 0 || info.si_pid() != 0
    }
}

/// A pipe that is read to its end on a thread of its own.
struct Collected {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl Collected {
    fn from(mut pipe: impl Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let into = bytes.clone();
        let reader = std::thread::spawn(move || {
            let mut chunk = vec![0u8; 64 * 1024];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(n) => lock(&into).extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            }
        });
        Collected { bytes, reader }
    }

    /// What was read, once the pipe is closed or `deadline` has passed.
    fn take(self, deadline: Instant) -> Vec<u8> {
        while !self.reader.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::mem::take(&mut lock(&self.bytes))
    }
}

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

    fn sh(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_program_gets_its_input_and_gives_its_output() {
        // more than a pipe holds, both ways
        let input = vec![b'x'; 300_000];
        let done = run(sh("cat; echo oops >&2; exit 3"), Some(input.clone()), Duration::from_secs(20)).unwrap();
        assert_eq!(done.stdout, input);
        assert_eq!(done.err(), "oops\n");
        assert_eq!(done.status.and_then(|s| s.code()), Some(3));
        assert!(!done.ok());
        assert!(run(Command::new("/no/such/program"), None, Duration::from_secs(1)).is_err());
    }

    #[test]
    fn a_timeout_ends_what_the_program_started_too() {
        let started = Instant::now();
        let done = run(sh("echo $$; sleep 30 & echo $!; wait"), None, Duration::from_millis(500)).unwrap();
        assert!(done.status.is_none());
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        let out = done.out();
        let pids: Vec<u32> = out.lines().map(|pid| pid.parse().unwrap()).collect();
        assert_eq!(pids.len(), 2, "{out}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while pids.iter().any(|pid| alive(*pid)) {
            assert!(Instant::now() < deadline, "still running: {pids:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn something_left_running_does_not_hold_up_the_answer() {
        let started = Instant::now();
        let done = run(sh("sleep 20 & echo $!"), None, Duration::from_secs(15)).unwrap();
        assert!(done.ok());
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        signal(done.out().trim().parse().unwrap(), "KILL");
    }

    /// Says something only when the tests run in a terminal.
    #[test]
    fn a_program_has_no_terminal_to_wait_for() {
        let done = run(sh("(: </dev/tty) 2>/dev/null && echo terminal; exit 0"), None, Duration::from_secs(10)).unwrap();
        assert!(done.ok());
        assert_eq!(done.out(), "");
    }

    #[test]
    fn process_trees() {
        let pairs = [(10, 1), (11, 10), (12, 11), (13, 1), (14, 12), (15, 13)];
        assert_eq!(tree_below(10, &pairs), vec![11, 12, 14]);
        assert!(tree_below(99, &pairs).is_empty());
    }
}

//! Notes in the log when the interface stood still: the main thread was busy with one thing for
//! longer than a user notices, so nothing was drawn and no key or click arrived. With where it was.
//!
//! The run loop of the main thread tells of every step it takes: it wakes, looks at its timers,
//! at its sources, goes to sleep. The time between two of those is one piece of work. (Not the time
//! from waking to sleeping: with enough small work waiting the loop goes on without sleeping, and
//! draws and takes clicks all the while.)
//!
//! A second thread looks at the clock while the main thread works, and notes the stack of a piece
//! of work that takes too long. It sleeps while the app is idle.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// Work of the main thread that takes this long is a stall.
const STALL: Duration = Duration::from_millis(250);
/// At most one line in this time; stalls in between are counted in the next one.
const LOG_EVERY: Duration = Duration::from_secs(10);
/// How often the second thread looks while the main thread works.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// How much of a stack is noted.
const FRAMES: usize = 48;

/// Return addresses, the innermost first.
type Stack = Vec<u64>;

#[derive(Default)]
struct Stalls {
    logged: Option<Instant>,
    /// Those not in the log yet.
    count: u32,
    longest: Duration,
    /// Where the longest was.
    stack: Stack,
}

impl Stalls {
    /// A piece of work ended: the line for the log and the stack for it, when there is one.
    fn ended(&mut self, now: Instant, took: Duration, stack: impl FnOnce() -> Stack) -> Option<(String, Stack)> {
        if took < STALL {
            return None;
        }
        self.count += 1;
        if took >= self.longest {
            (self.longest, self.stack) = (took, stack());
        }
        if self.logged.is_some_and(|at| now.saturating_duration_since(at) < LOG_EVERY) {
            return None;
        }
        let Stalls { count, longest, stack, .. } = std::mem::replace(self, Stalls { logged: Some(now), ..Stalls::default() });
        let longest = longest.as_millis();
        let line = match count {
            1 => format!("slow: the interface stood still for {longest} ms"),
            _ => format!("slow: the interface stood still {count} times, for {longest} ms at most"),
        };
        Some((line, stack))
    }
}

/// When the main thread began what it does now, in [`clock`] time; 0 while it sleeps.
static BUSY_SINCE: AtomicU64 = AtomicU64::new(0);
/// The second thread sleeps until it is woken.
static WATCHER_SLEEPS: AtomicBool = AtomicBool::new(false);
/// The stack of the work that began at this time.
static CAUGHT: Mutex<(u64, Stack)> = Mutex::new((0, Vec::new()));

/// Nanoseconds since the first call, never 0.
fn clock(now: Instant) -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    now.saturating_duration_since(*START.get_or_init(|| now)).as_nanos() as u64 + 1
}

/// Starts listening. Call once, on the main thread.
pub fn watch() {
    use block2::RcBlock;
    use objc2_core_foundation::{kCFRunLoopCommonModes, CFRunLoop, CFRunLoopActivity, CFRunLoopObserver};
    use std::cell::RefCell;

    clock(Instant::now());
    let main = stack::Target::this_thread();
    let Ok(watcher) = std::thread::Builder::new().name("stalls".into()).spawn(move || look(&main)) else {
        return;
    };
    let watcher: Thread = watcher.thread().clone();
    let stalls = RefCell::new(Stalls::default());
    let block = RcBlock::new(move |_: *mut CFRunLoopObserver, activity: CFRunLoopActivity| {
        let now = Instant::now();
        let time = clock(now);
        let sleeps = activity == CFRunLoopActivity::BeforeWaiting;
        let began = BUSY_SINCE.swap(if sleeps { 0 } else { time }, SeqCst);
        if !sleeps && WATCHER_SLEEPS.swap(false, SeqCst) {
            watcher.unpark();
        }
        // asleep until now: that was no work
        if began == 0 {
            return;
        }
        let caught = || CAUGHT.lock().ok().filter(|caught| caught.0 == began).map(|caught| caught.1.clone()).unwrap_or_default();
        let ended = stalls.try_borrow_mut().ok().and_then(|mut stalls| stalls.ended(now, Duration::from_nanos(time.saturating_sub(began)), caught));
        if let Some((line, stack)) = ended {
            // names and the log file are not for this thread
            std::thread::spawn(move || tandom_core::log::warn(&(line + &stack::describe(&stack))));
        }
    });
    // SAFETY: the block takes what the run loop gives it, and is only called on this thread, whose
    // run loop it is added to. The run loop keeps the observer, and that the block.
    unsafe {
        // Of those that listen for it going to sleep, this one comes last: macOS draws in another.
        let sleep = CFRunLoopActivity::BeforeWaiting.0;
        for (activities, order) in [(CFRunLoopActivity::AllActivities.0 & !sleep, isize::MIN), (sleep, isize::MAX)] {
            let observer = CFRunLoopObserver::with_handler(None, activities, true, order, Some(&block));
            if let Some(run_loop) = CFRunLoop::main() {
                run_loop.add_observer(observer.as_deref(), kCFRunLoopCommonModes);
            }
        }
    }
}

/// The second thread.
fn look(main: &stack::Target) {
    let mut noted = 0;
    loop {
        if BUSY_SINCE.load(SeqCst) == 0 {
            WATCHER_SLEEPS.store(true, SeqCst);
            // it may have woken just before that
            while BUSY_SINCE.load(SeqCst) == 0 && WATCHER_SLEEPS.load(SeqCst) {
                std::thread::park();
            }
            WATCHER_SLEEPS.store(false, SeqCst);
        }
        std::thread::sleep(LOOK_EVERY);
        let since = BUSY_SINCE.load(SeqCst);
        let long = since != 0 && clock(Instant::now()).saturating_sub(since) >= STALL.as_nanos() as u64;
        if !long || since == noted {
            continue;
        }
        noted = since;
        let stack = main.stack(|| BUSY_SINCE.load(SeqCst) == since);
        if let Ok(mut caught) = CAUGHT.lock() {
            *caught = (since, stack);
        }
    }
}

/// The stack of another thread of this program.
mod stack {
    use std::ffi::{c_char, c_int, c_void, CStr};

    use super::{Stack, FRAMES};

    extern "C" {
        fn pthread_mach_thread_np(thread: libc::pthread_t) -> u32;
        fn pthread_get_stackaddr_np(thread: libc::pthread_t) -> *mut c_void;
        fn pthread_get_stacksize_np(thread: libc::pthread_t) -> usize;
        #[cfg(target_arch = "aarch64")]
        fn thread_suspend(thread: u32) -> c_int;
        #[cfg(target_arch = "aarch64")]
        fn thread_resume(thread: u32) -> c_int;
        #[cfg(target_arch = "aarch64")]
        fn thread_get_state(thread: u32, flavor: c_int, state: *mut u64, count: *mut u32) -> c_int;
    }

    pub struct Target {
        port: u32,
        /// The addresses its stack lies between.
        low: u64,
        high: u64,
    }

    impl Target {
        pub fn this_thread() -> Target {
            // SAFETY: these only read what the system knows of the calling thread.
            unsafe {
                let me = libc::pthread_self();
                // the stack grows down from the address it is said to be at
                let high = pthread_get_stackaddr_np(me) as u64;
                Target { port: pthread_mach_thread_np(me), low: high - pthread_get_stacksize_np(me) as u64, high }
            }
        }

        /// Stops the thread for as long as reading takes (microseconds) and notes where it is, when
        /// `still` it does what this is about.
        #[cfg(target_arch = "aarch64")]
        pub fn stack(&self, still: impl Fn() -> bool) -> Stack {
            /// `ARM_THREAD_STATE64`: x0-x28, fp, lr, sp, pc and the flags.
            const STATE: c_int = 6;
            const WORDS: usize = 34;
            const FP: usize = 29;
            const LR: usize = 30;
            const PC: usize = 32;
            /// Above these bits an address can carry a signature.
            const ADDRESS: u64 = 0x7fff_ffff_ffff;

            let mut found = [0u64; FRAMES];
            let mut count = 0;
            let mut state = [0u64; WORDS];
            let mut size = (WORDS * 2) as u32;
            // SAFETY: until it goes on, the thread may hold any lock, the one of the allocator too: so
            // nothing here allocates or locks. Every frame starts with the address of the one before
            // it and the return address; only addresses in the thread's own stack are read, which
            // stays there while the thread is stopped, and each is above the last, so it ends.
            unsafe {
                if thread_suspend(self.port) != 0 {
                    return Vec::new();
                }
                if still() && thread_get_state(self.port, STATE, state.as_mut_ptr(), &mut size) == 0 {
                    found[0] = state[PC] & ADDRESS;
                    count = 1;
                    let mut frame = state[FP] & ADDRESS;
                    let mut above = self.low;
                    // a function that calls nothing may not have made a frame
                    let caller = state[LR] & ADDRESS;
                    while count < FRAMES && frame >= above && frame + 16 <= self.high && frame.is_multiple_of(8) {
                        let back = *((frame + 8) as *const u64) & ADDRESS;
                        if count == 1 && caller != back && caller != 0 {
                            found[count] = caller;
                            count += 1;
                        }
                        if back == 0 || count == FRAMES {
                            break;
                        }
                        found[count] = back;
                        count += 1;
                        above = frame + 16;
                        frame = *(frame as *const u64) & ADDRESS;
                    }
                }
                thread_resume(self.port);
            }
            found[..count].to_vec()
        }

        #[cfg(not(target_arch = "aarch64"))]
        pub fn stack(&self, _still: impl Fn() -> bool) -> Stack {
            let _ = (self.port, self.low, self.high);
            Vec::new()
        }
    }

    /// The lines under the one in the log. A release has no names of its own functions:
    /// `scripts/symbolicate.py --slow` puts those in.
    pub fn describe(stack: &[u64]) -> String {
        if stack.is_empty() {
            return String::new();
        }
        let build = tandom_core::log::build_id().map(|id| format!(" (build {id})")).unwrap_or_default();
        let lines: String = stack.iter().map(|address| format!("\n{}", name(*address))).collect();
        format!(", in{build}:{lines}")
    }

    fn name(address: u64) -> String {
        // SAFETY: `dladdr` fills in the struct, or says that it did not; the names it points to
        // belong to a loaded library.
        let (image, base, symbol) = unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(address as *const c_void, &mut info) == 0 {
                return format!("{address:#x}");
            }
            (text(info.dli_fname), info.dli_fbase as u64, text(info.dli_sname))
        };
        let image = image.rsplit('/').next().unwrap_or_default();
        // the only name left in a release is the one of the file's start
        if symbol.is_empty() || symbol.ends_with("mh_execute_header") {
            return format!("{image}+{:#x}", address - base);
        }
        format!("{symbol} ({image})")
    }

    unsafe fn text(name: *const c_char) -> String {
        if name.is_null() { String::new() } else { CStr::from_ptr(name).to_string_lossy().into_owned() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_limits_the_lines() {
        let start = Instant::now();
        let mut stalls = Stalls::default();
        let mut work = |from: u64, to: u64| stalls.ended(start + Duration::from_millis(to), Duration::from_millis(to - from), || vec![from]);
        let line = |text: &str, stack: u64| Some((text.to_string(), vec![stack]));
        assert_eq!(work(0, 249), None);
        assert_eq!(work(1000, 1300), line("slow: the interface stood still for 300 ms", 1000));
        // within ten seconds of that line
        assert_eq!(work(2000, 2900), None);
        assert_eq!(work(3000, 3010), None);
        // the stack is the one of the longest
        assert_eq!(work(12_000, 12_400), line("slow: the interface stood still 2 times, for 900 ms at most", 2000));
        assert_eq!(work(30_000, 30_500), line("slow: the interface stood still for 500 ms", 30_000));
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn finds_where_a_busy_thread_is() {
        #[inline(never)]
        #[no_mangle]
        fn stalls_test_busy_work(stop: &AtomicBool) {
            while !stop.load(SeqCst) {
                std::hint::spin_loop();
            }
        }
        static STOP: AtomicBool = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        let busy = std::thread::spawn(move || {
            tx.send(stack::Target::this_thread()).unwrap();
            stalls_test_busy_work(&STOP);
        });
        let target = rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(target.stack(|| false).is_empty(), "it does something else by now");
        let stack = target.stack(|| true);
        STOP.store(true, SeqCst);
        busy.join().unwrap();
        let text = stack::describe(&stack);
        assert!(stack.len() > 3 && text.contains("stalls_test_busy_work"), "{text}");
    }
}

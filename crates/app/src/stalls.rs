//! Notes in the log when the interface stood still: the main thread was busy for longer than a
//! user notices, so nothing was drawn and no key or click arrived.
//!
//! The run loop of the main thread says when it wakes and when it goes back to sleep; the time in
//! between is work. Only listening to that costs nothing while the app is idle, where asking the
//! main thread every so often would keep waking it.

use std::time::{Duration, Instant};

/// Work of the main thread that takes this long is a stall.
const STALL: Duration = Duration::from_millis(250);
/// At most one line in this time; stalls in between are counted in the next one.
const LOG_EVERY: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Stalls {
    woke: Option<Instant>,
    logged: Option<Instant>,
    /// Those not in the log yet.
    count: u32,
    longest: Duration,
}

impl Stalls {
    fn wakes(&mut self, now: Instant) {
        self.woke = Some(now);
    }

    /// The main thread goes to sleep: the line for the log, when there is one.
    fn sleeps(&mut self, now: Instant) -> Option<String> {
        let took = now.saturating_duration_since(self.woke.take()?);
        if took < STALL {
            return None;
        }
        self.count += 1;
        self.longest = self.longest.max(took);
        if self.logged.is_some_and(|at| now.saturating_duration_since(at) < LOG_EVERY) {
            return None;
        }
        self.logged = Some(now);
        let (count, longest) = (std::mem::take(&mut self.count), std::mem::take(&mut self.longest).as_millis());
        Some(match count {
            1 => format!("slow: the interface stood still for {longest} ms"),
            _ => format!("slow: the interface stood still {count} times, for {longest} ms at most"),
        })
    }
}

/// Starts listening. Call once, on the main thread.
#[cfg(target_os = "macos")]
pub fn watch() {
    use block2::RcBlock;
    use objc2_core_foundation::{kCFRunLoopCommonModes, CFRunLoop, CFRunLoopActivity, CFRunLoopObserver};
    use std::cell::RefCell;

    let stalls = RefCell::new(Stalls::default());
    let block = RcBlock::new(move |_: *mut CFRunLoopObserver, activity: CFRunLoopActivity| {
        let now = Instant::now();
        let line = match stalls.try_borrow_mut() {
            Ok(mut stalls) if activity == CFRunLoopActivity::AfterWaiting => {
                stalls.wakes(now);
                None
            }
            Ok(mut stalls) => stalls.sleeps(now),
            Err(_) => None,
        };
        if let Some(line) = line {
            tandom_core::log::warn(&line);
        }
    });
    let activities = (CFRunLoopActivity::AfterWaiting | CFRunLoopActivity::BeforeWaiting).0;
    // SAFETY: the block takes what the run loop gives it, and is only called on this thread, whose
    // run loop it is added to. The run loop keeps the observer, and that the block.
    unsafe {
        let observer = CFRunLoopObserver::with_handler(None, activities, true, 0, Some(&block));
        if let Some(run_loop) = CFRunLoop::main() {
            run_loop.add_observer(observer.as_deref(), kCFRunLoopCommonModes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_limits_the_lines() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut stalls = Stalls::default();
        let mut work = |from: u64, to: u64| {
            stalls.wakes(at(from));
            stalls.sleeps(at(to))
        };
        assert_eq!(work(0, 249), None);
        assert_eq!(work(1000, 1300).as_deref(), Some("slow: the interface stood still for 300 ms"));
        // within ten seconds of that line
        assert_eq!(work(2000, 2900), None);
        assert_eq!(work(3000, 3010), None);
        assert_eq!(work(12_000, 12_400).as_deref(), Some("slow: the interface stood still 2 times, for 900 ms at most"));
        assert_eq!(work(30_000, 30_500).as_deref(), Some("slow: the interface stood still for 500 ms"));
        // asleep already: a loop inside a loop
        assert_eq!(stalls.sleeps(at(90_000)), None);
    }
}

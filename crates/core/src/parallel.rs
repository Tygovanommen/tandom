//! Doing the same slow thing (a git command, a fetch) for several repos at the same time.

use std::sync::atomic::{AtomicUsize, Ordering};

/// At most this many at once: they are processes that all read the same disk.
const AT_ONCE: usize = 6;

/// *blocking*. `f` of every item, several at a time, in the order of `items`.
pub fn map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if items.len() < 2 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let ix = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(ix) else {
                return done;
            };
            done.push((ix, f(item)));
        }
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..items.len().min(AT_ONCE)).map(|_| scope.spawn(work)).collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    });
    done.sort_by_key(|(ix, _)| *ix);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_every_answer_in_order_and_runs_side_by_side() {
        let items: Vec<u64> = (0..20).collect();
        let started = std::time::Instant::now();
        let out = map(&items, |n| {
            std::thread::sleep(std::time::Duration::from_millis(20 + (20 - n)));
            n * 2
        });
        assert_eq!(out, items.iter().map(|n| n * 2).collect::<Vec<_>>());
        // one after the other: over 600 ms
        assert!(started.elapsed().as_millis() < 500, "{:?}", started.elapsed());
        assert_eq!(map(&[] as &[u64], |n| *n), Vec::<u64>::new());
        assert_eq!(map(&[7], |n| *n), vec![7]);
    }
}

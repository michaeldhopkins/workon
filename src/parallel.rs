//! Bounded parallel map over a slice, preserving input order.

use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_WORKERS: usize = 8;

/// Applies `f` to every item in `items`, returning results in the same order.
/// Runs sequentially when at most one worker would be used.
pub(crate) fn par_map<T: Sync, U: Send>(items: &[T], f: impl Fn(&T) -> U + Sync) -> Vec<U> {
    par_map_on(items, std::thread::available_parallelism().map_or(1, usize::from).min(MAX_WORKERS), f)
}

/// [`par_map`] on `threads` threads, for work that mostly waits.
pub(crate) fn par_map_on<T: Sync, U: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> U + Sync) -> Vec<U> {
    let workers = threads.min(items.len());
    if workers <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, U)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut chunk = Vec::new();
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(idx) else { break };
                        chunk.push((idx, f(item)));
                    }
                    chunk
                })
            })
            .collect();
        handles.into_iter().flat_map(|handle| handle.join().expect("worker thread panicked")).collect()
    });
    results.sort_by_key(|(idx, _)| *idx);
    results.into_iter().map(|(_, value)| value).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    proptest::proptest! {
        #[test]
        fn par_map_matches_sequential_map_and_preserves_order(
            items in proptest::collection::vec(-1000i32..1000, 0..64),
        ) {
            let expected: Vec<i64> = items.iter().map(|&x| i64::from(x) * 3 + 7).collect();
            let got = par_map(&items, |&x| i64::from(x) * 3 + 7);
            proptest::prop_assert_eq!(got, expected);
        }
    }
}

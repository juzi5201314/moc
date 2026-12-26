//! Lightweight, thread-safe bounded LRU cache used to replace the `cached` proc-macro.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

/// A thread-safe bounded LRU cache with a fixed maximum capacity `N`.
pub(crate) struct BoundedCache<K, V, const N: usize> {
    entries: Mutex<VecDeque<(K, V)>>,
}

impl<K, V, const N: usize> BoundedCache<K, V, N>
where
    V: Clone,
{
    /// Creates an empty bounded cache.
    pub(crate) const fn new() -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
        }
    }

    /// Looks up an entry matching `matches`, returning a cloned value on hit.
    ///
    /// On miss, invokes `compute` without holding the mutex. Only `Ok` results
    /// are inserted into the cache, evicting the least recently used entry if
    /// the cache has reached its capacity `N`.
    pub(crate) fn get_or_try_insert<E>(
        &self,
        matches: impl Fn(&K) -> bool,
        make_key: impl FnOnce() -> K,
        compute: impl FnOnce() -> Result<V, E>,
    ) -> Result<V, E> {
        if N == 0 {
            return compute();
        }

        {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(index) = entries.iter().position(|(key, _)| matches(key)) {
                if let Some(entry) = entries.remove(index) {
                    let value = entry.1.clone();
                    entries.push_back(entry);
                    return Ok(value);
                }
            }
        }

        let value = compute()?;

        {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(index) = entries.iter().position(|(key, _)| matches(key)) {
                let _ = entries.remove(index);
            }
            while entries.len() >= N {
                let _ = entries.pop_front();
            }
            entries.push_back((make_key(), value.clone()));
        }

        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::BoundedCache;

    #[test]
    fn caches_ok_results_and_skips_errors() {
        let cache: BoundedCache<String, usize, 4> = BoundedCache::new();
        let calls = AtomicUsize::new(0);

        let err = cache.get_or_try_insert(
            |k| k == "bad",
            || String::from("bad"),
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<usize, &'static str>("boom")
            },
        );
        assert_eq!(err, Err("boom"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Errors must not be cached.
        let ok_after_err = cache.get_or_try_insert(
            |k| k == "bad",
            || String::from("bad"),
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<usize, &'static str>(42)
            },
        );
        assert_eq!(ok_after_err, Ok(42));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Subsequent lookup hits the cache without recomputing.
        let cached = cache.get_or_try_insert(
            |k| k == "bad",
            || String::from("bad"),
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<usize, &'static str>(99)
            },
        );
        assert_eq!(cached, Ok(42));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn enforces_capacity_bound_with_lru_eviction() {
        let cache: BoundedCache<usize, usize, 64> = BoundedCache::new();
        let calls = AtomicUsize::new(0);

        for i in 0..64 {
            let val = cache.get_or_try_insert(
                |k| *k == i,
                || i,
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<usize, ()>(i * 10)
                },
            );
            assert_eq!(val, Ok(i * 10));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 64);

        // Touch key 0 so key 1 becomes the least recently used.
        let touched = cache.get_or_try_insert(
            |k| *k == 0,
            || 0,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<usize, ()>(999)
            },
        );
        assert_eq!(touched, Ok(0));
        assert_eq!(calls.load(Ordering::SeqCst), 64);

        // Insert key 64 -> should evict key 1, keeping key 0.
        let inserted = cache.get_or_try_insert(
            |k| *k == 64,
            || 64,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<usize, ()>(640)
            },
        );
        assert_eq!(inserted, Ok(640));
        assert_eq!(calls.load(Ordering::SeqCst), 65);

        // Key 0 should still hit.
        let zero = cache.get_or_try_insert(
            |k| *k == 0,
            || 0,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<usize, ()>(999)
            },
        );
        assert_eq!(zero, Ok(0));
        assert_eq!(calls.load(Ordering::SeqCst), 65);

        // Key 1 should have been evicted and recomputed.
        let one = cache.get_or_try_insert(
            |k| *k == 1,
            || 1,
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<usize, ()>(10)
            },
        );
        assert_eq!(one, Ok(10));
        assert_eq!(calls.load(Ordering::SeqCst), 66);

        let entries = cache
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(entries.len(), 64);
    }

    #[test]
    fn supports_concurrent_access() {
        let cache = Arc::new(BoundedCache::<usize, usize, 64>::new());
        let mut handles = Vec::new();
        for t in 0..4 {
            let cache = Arc::clone(&cache);
            handles.push(thread::spawn(move || {
                for i in 0..128 {
                    let key = (i + t * 7) % 80;
                    let val =
                        cache.get_or_try_insert(|k| *k == key, || key, || Ok::<usize, ()>(key * 2));
                    assert_eq!(val, Ok(key * 2));
                }
            }));
        }
        for handle in handles {
            assert!(handle.join().is_ok());
        }
        let entries = cache
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(entries.len() <= 64);
    }
}

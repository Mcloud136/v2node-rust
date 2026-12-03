//! Process-wide connection admission limiter with a live-adjustable maximum.
//!
//! Replaces the previous `tokio::sync::Semaphore`, whose `forget_permits`
//! shrink only reclaimed *idle* permits: with all permits held, a 4→2 shrink
//! reclaimed nothing and capacity returned to 4 as sessions ended (review M1).
//!
//! Semantics:
//! * admission is try-only (accept loops drop the connection when over cap);
//! * `max` changes take effect immediately for new connections and never cut
//!   existing sessions;
//! * a shrink is strict: admission is allowed only while `active < max`, so
//!   once sessions above the new cap drain, capacity converges to `max` and
//!   never returns to the old limit;
//! * `max == 0` means unlimited (`MaxConnections=0` keeps its old meaning).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Debug)]
pub struct ConnectionLimiter {
    max: AtomicUsize,
    active: AtomicUsize,
}

impl ConnectionLimiter {
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self {
            max: AtomicUsize::new(max),
            active: AtomicUsize::new(0),
        }
    }

    /// Change the cap in place. Shrinking below the current active count is
    /// allowed; no existing connection is closed.
    pub fn set_max(&self, max: usize) {
        self.max.store(max, Ordering::Release);
    }

    #[must_use]
    pub fn max(&self) -> usize {
        self.max.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// Try to admit one connection. Returns `None` when the live cap is hit.
    #[must_use]
    pub fn try_acquire(self: &Arc<Self>) -> Option<ConnectionPermit> {
        loop {
            let max = self.max.load(Ordering::Acquire);
            let active = self.active.load(Ordering::Acquire);
            if max != 0 && active >= max {
                return None;
            }
            if self
                .active
                .compare_exchange_weak(
                    active,
                    active.saturating_add(1),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return Some(ConnectionPermit {
                    limiter: Arc::clone(self),
                });
            }
        }
    }
}

/// RAII permit; dropping it frees one slot for new admissions.
#[derive(Debug)]
pub struct ConnectionPermit {
    limiter: Arc<ConnectionLimiter>,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.limiter.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_up_to_max_and_releases() {
        let limiter = Arc::new(ConnectionLimiter::new(2));
        let first = limiter.try_acquire().expect("first");
        let second = limiter.try_acquire().expect("second");
        assert_eq!(limiter.active(), 2);
        assert!(limiter.try_acquire().is_none());
        drop(first);
        assert!(limiter.try_acquire().is_some());
        drop(second);
    }

    #[test]
    fn shrink_is_immediate_and_converges_to_the_new_cap() {
        let limiter = Arc::new(ConnectionLimiter::new(4));
        let mut held: Vec<_> = (0..4)
            .map(|_| limiter.try_acquire().expect("permit"))
            .collect();
        limiter.set_max(2);
        // Existing sessions are left alone; new admissions are refused while
        // still above the new cap.
        assert_eq!(limiter.active(), 4);
        assert!(limiter.try_acquire().is_none());

        // Releasing down to the cap still leaves no room.
        drop(held.remove(0));
        drop(held.remove(0));
        assert_eq!(limiter.active(), 2);
        assert!(limiter.try_acquire().is_none());

        // Once every session above the cap has drained, capacity converges to
        // exactly the new limit (never back to the old 4).
        drop(held.remove(0));
        drop(held.remove(0));
        assert_eq!(limiter.active(), 0);
        let first = limiter.try_acquire().expect("under new cap");
        let second = limiter.try_acquire().expect("at new cap");
        assert!(limiter.try_acquire().is_none(), "third must be rejected");
        drop(first);
        drop(second);

        // After the churn the limiter still never exceeds 2.
        let a = limiter.try_acquire().expect("one");
        let b = limiter.try_acquire().expect("two");
        assert!(limiter.try_acquire().is_none());
        drop(a);
        drop(b);
    }

    #[test]
    fn expand_takes_effect_immediately() {
        let limiter = Arc::new(ConnectionLimiter::new(2));
        let first = limiter.try_acquire().expect("first");
        let second = limiter.try_acquire().expect("second");
        assert!(limiter.try_acquire().is_none());
        limiter.set_max(5);
        let third = limiter.try_acquire().expect("third");
        let fourth = limiter.try_acquire().expect("fourth");
        let fifth = limiter.try_acquire().expect("fifth");
        assert!(limiter.try_acquire().is_none());
        drop((first, second, third, fourth, fifth));
        assert_eq!(limiter.active(), 0);
    }

    #[test]
    fn zero_means_unlimited() {
        let limiter = Arc::new(ConnectionLimiter::new(0));
        let permits: Vec<_> = (0..8)
            .map(|_| limiter.try_acquire().expect("permit"))
            .collect();
        assert_eq!(permits.len(), 8);
        limiter.set_max(2);
        assert!(limiter.try_acquire().is_none());
        drop(permits);
        assert!(limiter.try_acquire().is_some());
    }
}

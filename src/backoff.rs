//! Shared helpers for data-plane entry points: accept() error backoff and
//! window-based log rate limiting.
//!
//! The accept loops of the WS listener, the XHTTP bridge and the standalone
//! gateway must never exit on a transient `accept()` error (EMFILE,
//! ECONNABORTED, ...). Go's `net/http` reference implementation retries with an
//! exponential delay starting at 5 ms and capped at 1 s; both loops use the
//! same shape here.

use std::time::{Duration, Instant};

/// Exponential backoff for `accept()` errors.
///
/// The first delay is 5 ms and doubles up to 1 s. Call [`AcceptBackoff::reset`]
/// after a successful accept so sporadic errors do not accumulate delay.
#[derive(Debug)]
pub struct AcceptBackoff {
    current: Duration,
}

impl AcceptBackoff {
    pub const INITIAL: Duration = Duration::from_millis(5);
    pub const MAX: Duration = Duration::from_secs(1);

    #[must_use]
    pub const fn new() -> Self {
        Self {
            current: Duration::ZERO,
        }
    }

    /// Reset the sequence after a successful accept.
    pub fn reset(&mut self) {
        self.current = Duration::ZERO;
    }

    /// Return the delay to sleep before the next accept attempt.
    pub fn next_delay(&mut self) -> Duration {
        self.current = if self.current.is_zero() {
            Self::INITIAL
        } else {
            self.current.saturating_mul(2).min(Self::MAX)
        };
        self.current
    }
}

impl Default for AcceptBackoff {
    fn default() -> Self {
        Self::new()
    }
}

/// Log rate limiter with a fixed window (5 s in the call sites).
///
/// [`LogLimiter::allow`] returns `None` for suppressed lines and
/// `Some(suppressed)` once per window, where `suppressed` is the number of
/// lines dropped since the previous emitted line. Entries are cheap to build
/// and can live in `static` storage.
pub struct LogLimiter {
    window: Duration,
    state: parking_lot::Mutex<Option<(Instant, u64)>>,
}

impl LogLimiter {
    #[must_use]
    pub const fn new(window: Duration) -> Self {
        Self {
            window,
            state: parking_lot::Mutex::new(None),
        }
    }

    /// Whether the caller may emit a log line now.
    #[must_use]
    pub fn allow(&self) -> Option<u64> {
        let now = Instant::now();
        let mut state = self.state.lock();
        match state.as_mut() {
            Some((start, suppressed)) if now.duration_since(*start) < self.window => {
                *suppressed = suppressed.saturating_add(1);
                None
            }
            _ => {
                let previous = state.map(|(_, suppressed)| suppressed).unwrap_or(0);
                *state = Some((now, 0));
                Some(previous)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_backoff_doubles_and_caps() {
        let mut backoff = AcceptBackoff::new();
        let mut delays = Vec::new();
        for _ in 0..12 {
            delays.push(backoff.next_delay());
        }
        let millis: Vec<u128> = delays.iter().map(Duration::as_millis).collect();
        assert_eq!(
            millis,
            vec![5, 10, 20, 40, 80, 160, 320, 640, 1000, 1000, 1000, 1000]
        );
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(5));
    }

    #[test]
    fn log_limiter_emits_once_per_window_with_count() {
        let limiter = LogLimiter::new(Duration::from_millis(40));
        assert_eq!(limiter.allow(), Some(0));
        assert_eq!(limiter.allow(), None);
        assert_eq!(limiter.allow(), None);
        std::thread::sleep(Duration::from_millis(60));
        // The window elapsed: one line is emitted carrying the suppressed count.
        assert_eq!(limiter.allow(), Some(2));
        assert_eq!(limiter.allow(), None);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(limiter.allow(), Some(1));
    }
}

//! Login rate limiter (`FR-4`, `EC-12`).
//!
//! Failed logins are counted per email address **and** per client IP inside
//! a sliding window. A request is blocked as soon as either counter reaches
//! the configured maximum; the error carries the number of seconds the caller
//! has to wait (`Retry-After`).
//!
//! Email addresses are normalized with [`crate::normalize_email`] so that
//! case or whitespace variants cannot be used to bypass the limit
//! (`Review Focus #2`).

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use crate::normalize_email;

/// Mutable limiter state, guarded by a single mutex.
#[derive(Debug, Default)]
struct RateState {
    by_email: HashMap<String, VecDeque<Instant>>,
    by_ip: HashMap<IpAddr, VecDeque<Instant>>,
}

/// Login attempt limiter.
///
/// The mutex is only held for short critical sections (map lookups and
/// deque updates), so the type is safe to share between async handlers.
#[derive(Debug)]
pub struct LoginRateLimiter {
    max_failures: usize,
    window_secs: u64,
    state: Mutex<RateState>,
}

impl LoginRateLimiter {
    /// Create a limiter that blocks after `max_failures` failures inside a
    /// `window_secs` sliding window.
    pub fn new(max_failures: usize, window_secs: u64) -> Self {
        Self {
            max_failures,
            window_secs,
            state: Mutex::new(RateState::default()),
        }
    }

    /// Check whether a login attempt for `email` from `ip` is allowed.
    ///
    /// Returns `Err(retry_after_secs)` when the email or the IP is blocked,
    /// `Ok(())` otherwise.
    pub fn check(&self, email: &str, ip: IpAddr, now: Instant) -> Result<(), u64> {
        let email_key = normalize_email(email);
        let mut state = self.lock();

        prune(&mut state.by_email, now, self.window_secs);
        prune(&mut state.by_ip, now, self.window_secs);

        let email_retry = state
            .by_email
            .get(&email_key)
            .filter(|deque| deque.len() >= self.max_failures)
            .and_then(|deque| retry_after(deque, now, self.window_secs));
        let ip_retry = state
            .by_ip
            .get(&ip)
            .filter(|deque| deque.len() >= self.max_failures)
            .and_then(|deque| retry_after(deque, now, self.window_secs));

        match (email_retry, ip_retry) {
            (Some(email), Some(ip)) => Err(email.max(ip)),
            (Some(email), None) => Err(email),
            (None, Some(ip)) => Err(ip),
            (None, None) => Ok(()),
        }
    }

    /// Record a failed login for `email` from `ip`.
    pub fn record_failure(&self, email: &str, ip: IpAddr, now: Instant) {
        let email_key = normalize_email(email);
        let mut state = self.lock();

        prune(&mut state.by_email, now, self.window_secs);
        prune(&mut state.by_ip, now, self.window_secs);

        state.by_email.entry(email_key).or_default().push_back(now);
        state.by_ip.entry(ip).or_default().push_back(now);
    }

    /// Reset the failure counter of `email` (used after a successful login).
    pub fn clear_email(&self, email: &str) {
        let email_key = normalize_email(email);
        let mut state = self.lock();
        state.by_email.remove(&email_key);
    }

    /// Lock the state, recovering from a poisoned mutex instead of panicking.
    fn lock(&self) -> MutexGuard<'_, RateState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// Drop timestamps that fell out of the sliding window and empty buckets.
///
/// An entry is expired as soon as it is `window_secs` old, so the effective
/// window is exactly `window_secs` and not `window_secs + 1`.
fn prune<K: std::hash::Hash + Eq>(
    buckets: &mut HashMap<K, VecDeque<Instant>>,
    now: Instant,
    window_secs: u64,
) {
    let window = std::time::Duration::from_secs(window_secs);
    buckets.retain(|_, deque| {
        while let Some(oldest) = deque.front() {
            if now.saturating_duration_since(*oldest) >= window {
                deque.pop_front();
            } else {
                break;
            }
        }
        !deque.is_empty()
    });
}

/// Seconds until the oldest recorded failure leaves the window (at least 1).
fn retry_after(deque: &VecDeque<Instant>, now: Instant, window_secs: u64) -> Option<u64> {
    deque.front().map(|oldest| {
        let elapsed = now.saturating_duration_since(*oldest);
        let remaining = std::time::Duration::from_secs(window_secs).saturating_sub(elapsed);
        let secs = remaining.as_secs_f64().ceil();
        if secs < 1.0 {
            1
        } else {
            secs as u64
        }
    })
}

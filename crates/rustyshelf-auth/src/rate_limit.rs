use dashmap::DashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Sliding-window failure rate limiter matching upstream `rateLimiterFactory`:
/// - Never consumes a slot on success (caller only calls `record_failure` on failure).
/// - Can be disabled cleanly with `max_failures == 0`.
#[derive(Clone)]
pub struct FailureRateLimiter {
    max_failures: u32,
    window: Duration,
    buckets: Arc<DashMap<String, VecDeque<Instant>>>,
}

impl FailureRateLimiter {
    pub fn new(max_failures: u32, window: Duration) -> Self {
        Self {
            max_failures,
            window,
            buckets: Arc::new(DashMap::new()),
        }
    }

    /// Check whether `key` is currently rate-limited (returns `true` if blocked -> HTTP 429).
    pub fn is_limited(&self, key: &str) -> bool {
        if self.max_failures == 0 {
            return false;
        }
        let now = Instant::now();
        if let Some(mut q) = self.buckets.get_mut(key) {
            while q
                .front()
                .map(|t| now.duration_since(*t) > self.window)
                .unwrap_or(false)
            {
                q.pop_front();
            }
            return q.len() >= self.max_failures as usize;
        }
        false
    }

    /// Record a failed attempt for `key`.
    pub fn record_failure(&self, key: &str) {
        if self.max_failures == 0 {
            return;
        }
        let now = Instant::now();
        let mut entry = self.buckets.entry(key.to_string()).or_default();
        while entry
            .front()
            .map(|t| now.duration_since(*t) > self.window)
            .unwrap_or(false)
        {
            entry.pop_front();
        }
        entry.push_back(now);
    }

    /// Clear failures for `key` (optional reset on success).
    pub fn clear(&self, key: &str) {
        self.buckets.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_max_failures_and_respects_disable_flag() {
        let limiter = FailureRateLimiter::new(3, Duration::from_secs(60));
        assert!(!limiter.is_limited("10.0.0.5"));
        limiter.record_failure("10.0.0.5");
        limiter.record_failure("10.0.0.5");
        assert!(!limiter.is_limited("10.0.0.5"));
        limiter.record_failure("10.0.0.5");
        assert!(limiter.is_limited("10.0.0.5"));

        // Disabled mode (RATE_LIMIT_AUTH_MAX=0)
        let disabled = FailureRateLimiter::new(0, Duration::from_secs(60));
        for _ in 0..10 {
            disabled.record_failure("10.0.0.5");
        }
        assert!(!disabled.is_limited("10.0.0.5"));
    }
}

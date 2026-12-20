//! Sliding-window login rate limiter matching `app/login_rate_limit.py`.
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

pub const WINDOW_SECONDS: u64 = 300;
pub const MAX_TRACKED_KEYS: usize = 10_000;
const MAX_ATTEMPTS_PER_ACCOUNT: usize = 5;
const MAX_ATTEMPTS_PER_IP: usize = 30;
const LOCKED_ATTEMPTS: usize = 5;
const MAX_USERNAME_IN_KEY: usize = 64;

#[derive(Debug, Default)]
struct Buckets {
    per_account: HashMap<(String, String), VecDeque<Instant>>,
    per_ip: HashMap<String, VecDeque<Instant>>,
    last_sweep: Option<Instant>,
}

/// Thread-safe login rate limiter.
pub struct LoginRateLimiter {
    window: Duration,
    max_per_account: usize,
    max_per_ip: usize,
    max_tracked_keys: usize,
    buckets: Mutex<Buckets>,
}

impl Default for LoginRateLimiter {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(WINDOW_SECONDS),
            MAX_ATTEMPTS_PER_ACCOUNT,
            MAX_ATTEMPTS_PER_IP,
        )
    }
}

impl LoginRateLimiter {
    pub fn new(window: Duration, max_per_account: usize, max_per_ip: usize) -> Self {
        Self::with_cap(window, max_per_account, max_per_ip, MAX_TRACKED_KEYS)
    }

    pub fn with_cap(
        window: Duration,
        max_per_account: usize,
        max_per_ip: usize,
        max_tracked_keys: usize,
    ) -> Self {
        Self {
            window,
            max_per_account,
            max_per_ip,
            max_tracked_keys,
            buckets: Mutex::new(Buckets::default()),
        }
    }

    /// Number of currently tracked buckets (per-account + per-IP).
    pub fn tracked_keys(&self) -> usize {
        let guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        guard.per_account.len() + guard.per_ip.len()
    }

    /// Drop stale/empty buckets once per window, and evict oldest unlocked buckets
    /// past `max_tracked_keys` down to 90% of the cap (`app/login_rate_limit.py:_sweep`).
    fn sweep(&self, guard: &mut Buckets, now: Instant, needed_room: usize) {
        let total = guard.per_account.len() + guard.per_ip.len();
        let due = guard
            .last_sweep
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.window);
        if total.saturating_add(needed_room) <= self.max_tracked_keys && !due {
            return;
        }
        guard.last_sweep = Some(now);
        guard.per_account.retain(|_, v| {
            prune(v, now, self.window);
            !v.is_empty()
        });
        guard.per_ip.retain(|_, v| {
            prune(v, now, self.window);
            !v.is_empty()
        });

        let total = guard.per_account.len() + guard.per_ip.len();
        let overflow = total
            .saturating_add(needed_room)
            .saturating_sub(self.max_tracked_keys);
        if overflow > 0 {
            let mut to_drop = overflow + (self.max_tracked_keys / 10).max(1);
            enum BucketRef {
                Account((String, String)),
                Ip(String),
            }
            let mut evictable: Vec<(Instant, BucketRef)> = Vec::new();
            // 3.x `_is_locked` locks every bucket at MAX_ATTEMPTS = 5
            // (`app/login_rate_limit.py:61-62,77`). A bucket that already refuses at a lower
            // configured limit is locked too: evicting it would reset its owner's budget.
            let account_locked_at = LOCKED_ATTEMPTS.min(self.max_per_account);
            let ip_locked_at = LOCKED_ATTEMPTS.min(self.max_per_ip);
            for (k, v) in &guard.per_account {
                if v.len() < account_locked_at
                    && let Some(&last) = v.back()
                {
                    evictable.push((last, BucketRef::Account(k.clone())));
                }
            }
            for (k, v) in &guard.per_ip {
                if v.len() < ip_locked_at
                    && let Some(&last) = v.back()
                {
                    evictable.push((last, BucketRef::Ip(k.clone())));
                }
            }
            evictable.sort_by_key(|(ts, _)| *ts);
            for (_, bucket) in evictable.into_iter().take(to_drop) {
                match bucket {
                    BucketRef::Account(k) => {
                        guard.per_account.remove(&k);
                    }
                    BucketRef::Ip(k) => {
                        guard.per_ip.remove(&k);
                    }
                }
                to_drop = to_drop.saturating_sub(1);
                if to_drop == 0 {
                    break;
                }
            }
        }
    }

    /// Reserve one login attempt. Returns `Err(retry_after_secs)` if rate-limited.
    ///
    /// Matches `app/login_rate_limit.py`:
    /// - 300s sliding window, 5 attempts per `(ip, username)` (case-sensitive), 30 per `ip`.
    /// - Both buckets are checked before either is counted.
    /// - When both are full, returns the longer of the two waits.
    /// - Empty buckets are dropped and unlocked buckets are evicted near `MAX_TRACKED_KEYS`.
    ///   New keys are admitted past the cap when all existing buckets are locked.
    pub fn reserve_attempt(&self, ip: &str, username: &str) -> Result<(), u64> {
        let mut guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let uname: String = username.chars().take(MAX_USERNAME_IN_KEY).collect();
        let key = (ip.to_owned(), uname);

        let ip_wait = if let Some(ip_bucket) = guard.per_ip.get_mut(ip) {
            prune(ip_bucket, now, self.window);
            if ip_bucket.is_empty() {
                guard.per_ip.remove(ip);
                None
            } else if ip_bucket.len() >= self.max_per_ip {
                Some(retry_after(ip_bucket.front().copied(), now, self.window))
            } else {
                None
            }
        } else {
            None
        };

        let acct_wait = if let Some(acct_bucket) = guard.per_account.get_mut(&key) {
            prune(acct_bucket, now, self.window);
            if acct_bucket.is_empty() {
                guard.per_account.remove(&key);
                None
            } else if acct_bucket.len() >= self.max_per_account {
                Some(retry_after(acct_bucket.front().copied(), now, self.window))
            } else {
                None
            }
        } else {
            None
        };

        if ip_wait.is_some() || acct_wait.is_some() {
            let wait = ip_wait.unwrap_or(0).max(acct_wait.unwrap_or(0));
            return Err(wait.max(1));
        }

        // Make room while holding the same lock used for all bucket checks. Unlocked buckets are
        // evicted oldest-first. Locked buckets are never evicted, and 3.x admits new keys when
        // they fill the table beyond the cap.
        let adds = usize::from(!guard.per_ip.contains_key(ip))
            + usize::from(!guard.per_account.contains_key(&key));
        self.sweep(&mut guard, now, adds);
        guard
            .per_ip
            .entry(ip.to_owned())
            .or_default()
            .push_back(now);
        guard.per_account.entry(key).or_default().push_back(now);
        Ok(())
    }

    /// Clear the per-account bucket after a successful sign-in (leaves per-IP untouched).
    pub fn clear(&self, ip: &str, username: &str) {
        let mut guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let uname: String = username.chars().take(MAX_USERNAME_IN_KEY).collect();
        guard.per_account.remove(&(ip.to_owned(), uname));
    }
}

fn prune(bucket: &mut VecDeque<Instant>, now: Instant, window: Duration) {
    while let Some(&oldest) = bucket.front() {
        if now.saturating_duration_since(oldest) >= window {
            bucket.pop_front();
        } else {
            break;
        }
    }
}

fn retry_after(oldest: Option<Instant>, now: Instant, window: Duration) -> u64 {
    let Some(first) = oldest else {
        return window.as_secs().max(1);
    };
    let elapsed = now.saturating_duration_since(first);
    let remaining = window.saturating_sub(elapsed);
    let ceil_secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
    ceil_secs.max(1)
}

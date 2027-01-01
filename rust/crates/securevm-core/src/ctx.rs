//! A small, synchronous stand-in for Go's `context.Context` and wall clock.
//!
//! The Go roles thread a context through every step (`signal.NotifyContext`,
//! `context.WithTimeout`, `context.WithoutCancel`). The port keeps the same
//! shape: a [`Ctx`] carries a shared cancel flag and an optional deadline, and
//! every wait goes through [`Clock::sleep`], which returns the context's error
//! as Go's `sleep` helper does. Tests use a fake clock that advances on sleep,
//! so a five-minute wait in Go costs nothing in a test.

use chrono::{DateTime, FixedOffset, Local};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Go's `context.Canceled` and `context.DeadlineExceeded`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CtxError {
    Canceled,
    DeadlineExceeded,
}

impl fmt::Display for CtxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Canceled => "context canceled",
            Self::DeadlineExceeded => "context deadline exceeded",
        })
    }
}

impl std::error::Error for CtxError {}

/// A cancel flag shared by a context and its children, plus a deadline.
#[derive(Clone, Debug)]
pub struct Ctx {
    cancel: Arc<AtomicBool>,
    parent: Option<Box<Ctx>>,
    deadline: Option<Instant>,
}

impl Ctx {
    /// Go's `context.Background()`.
    pub fn background() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            parent: None,
            deadline: None,
        }
    }

    /// A child that also ends after `d` (Go's `context.WithTimeout`).
    pub fn with_timeout(&self, d: Duration) -> Self {
        let deadline = Instant::now() + d;
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            parent: Some(Box::new(self.clone())),
            deadline: Some(self.deadline.map_or(deadline, |p| p.min(deadline))),
        }
    }

    /// Go's `context.WithoutCancel`: same values, never done.
    pub fn without_cancel(&self) -> Self {
        Self::background()
    }

    /// Cancels this context and every child made from it after this call's
    /// clone (children share the flag through their parent chain).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// The flag a signal handler sets to cancel this context.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Go's `ctx.Err()`: `None` while the context is live.
    pub fn err(&self) -> Option<CtxError> {
        if self.cancel.load(Ordering::SeqCst) {
            return Some(CtxError::Canceled);
        }
        if let Some(p) = &self.parent
            && let Some(e) = p.err()
        {
            return Some(e);
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Some(CtxError::DeadlineExceeded);
        }
        None
    }

    /// When this context ends, if it has a limit. Two contexts with the same
    /// moment share one limit.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// The time left before the deadline, if one is set.
    pub fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
    }
}

/// Go's `time.Time` as the roles use it: a wall clock with a zone offset.
pub type WallTime = DateTime<FixedOffset>;

/// The wall clock and the sleeps of a role.
pub trait Clock {
    /// Go's `time.Now()`: the local time with its offset.
    fn now(&self) -> WallTime;
    /// Go's `sleep(ctx, d)`: waits `d`, or returns the context's error.
    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), CtxError>;
}

/// The real clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> WallTime {
        Local::now().fixed_offset()
    }

    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), CtxError> {
        let end = Instant::now() + d;
        loop {
            if let Some(e) = ctx.err() {
                return Err(e);
            }
            let now = Instant::now();
            if now >= end {
                return Ok(());
            }
            std::thread::sleep((end - now).min(Duration::from_millis(50)));
        }
    }
}

/// A test clock: `now` starts at a fixed time and every sleep moves it on.
#[derive(Debug)]
pub struct FakeClock {
    now: std::sync::Mutex<WallTime>,
}

impl FakeClock {
    pub fn at(t: WallTime) -> Self {
        Self {
            now: std::sync::Mutex::new(t),
        }
    }

    pub fn advance(&self, d: Duration) {
        let mut n = self.now.lock().unwrap();
        *n += chrono::Duration::from_std(d).unwrap();
    }
}

impl Clock for FakeClock {
    fn now(&self) -> WallTime {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), CtxError> {
        if let Some(e) = ctx.err() {
            return Err(e);
        }
        self.advance(d);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctx_errors_match_go() {
        let c = Ctx::background();
        assert_eq!(c.err(), None);
        let child = c.with_timeout(Duration::from_secs(60));
        c.cancel();
        assert_eq!(child.err(), Some(CtxError::Canceled));
        assert_eq!(CtxError::Canceled.to_string(), "context canceled");
        assert_eq!(c.without_cancel().err(), None);
        let t = Ctx::background().with_timeout(Duration::ZERO);
        assert_eq!(t.err(), Some(CtxError::DeadlineExceeded));
        assert_eq!(
            CtxError::DeadlineExceeded.to_string(),
            "context deadline exceeded"
        );
    }

    #[test]
    fn fake_clock_advances_on_sleep() {
        let t0 = DateTime::parse_from_rfc3339("2026-12-20T10:00:00+01:00").unwrap();
        let c = FakeClock::at(t0);
        c.sleep(&Ctx::background(), Duration::from_secs(300))
            .unwrap();
        assert_eq!(c.now(), t0 + chrono::Duration::seconds(300));
    }
}

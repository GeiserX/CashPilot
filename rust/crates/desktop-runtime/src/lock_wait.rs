//! One deadline for every lock a takeover waits for.
//!
//! The waits happen one after the other, so a limit per lock would add up. Here they share
//! one end time: a holder that never lets go makes the whole start fail in a known time, with
//! the name of the lock. The daemon has the same limit. It is refused and tries again later.

use crate::takeover::Clock;
use std::fs::{self, TryLockError};
use std::path::Path;
use std::time::Duration;

/// Why a lock was not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockWaitError {
    /// Another program still held `name` when the time was over.
    TimedOut { name: String },
    /// The lock could not be opened or taken at all.
    Failed(String),
}

impl std::fmt::Display for LockWaitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut { name } => write!(
                f,
                "another CashPilot Club process holds {name}; quit the other CashPilot Club windows, then open CashPilot Club again"
            ),
            Self::Failed(err) => f.write_str(err),
        }
    }
}

/// A held lock file. It is unlocked when this is dropped.
#[derive(Debug)]
pub struct HeldLock {
    pub(crate) file: fs::File,
}

impl HeldLock {
    /// For a `file` whose lock was just taken.
    pub fn of(file: fs::File) -> Self {
        Self { file }
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        // Closing is not enough: the lock lives on while a child process has the handle.
        let _ = self.file.unlock();
    }
}

/// The end time all waits of one takeover share, on the takeover's monotonic clock.
pub struct LockDeadline<'a> {
    clock: &'a dyn Clock,
    end_ms: u64,
    poll: Duration,
}

impl<'a> LockDeadline<'a> {
    pub fn new(clock: &'a dyn Clock, wait: Duration, poll: Duration) -> Self {
        let wait = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        Self::ending_at(clock, clock.monotonic_ms().saturating_add(wait), poll)
    }

    /// A deadline another wait already started.
    pub fn ending_at(clock: &'a dyn Clock, end_ms: u64, poll: Duration) -> Self {
        Self {
            clock,
            end_ms,
            poll: poll.max(Duration::from_millis(1)),
        }
    }

    /// How long a wait that starts now may take.
    pub fn left(&self) -> Duration {
        Duration::from_millis(self.end_ms.saturating_sub(self.clock.monotonic_ms()))
    }

    /// Ask `attempt` until it gives a lock or the time is over. A free lock is always taken,
    /// also after the deadline: only waiting is limited. One that becomes free while this
    /// process slept past the deadline is given back.
    pub fn take<T>(
        &self,
        name: &str,
        attempt: &mut dyn FnMut() -> Result<Option<T>, String>,
    ) -> Result<T, LockWaitError> {
        let timed_out = || LockWaitError::TimedOut {
            name: name.to_owned(),
        };
        let mut waited = false;
        loop {
            let got = attempt().map_err(LockWaitError::Failed)?;
            let left = self.end_ms.saturating_sub(self.clock.monotonic_ms());
            match got {
                Some(lock) if !waited || left > 0 => return Ok(lock),
                Some(_) => return Err(timed_out()),
                None if left == 0 => return Err(timed_out()),
                None => {
                    waited = true;
                    self.clock.sleep(self.poll.min(Duration::from_millis(left)));
                }
            }
        }
    }

    /// Take the lock on an open file.
    pub fn lock_file(&self, file: &fs::File, name: &str) -> Result<(), LockWaitError> {
        self.take(name, &mut || match file.try_lock() {
            Ok(()) => Ok(Some(UnlockOnDrop(Some(file)))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(format!("cannot lock {name}: {e}")),
        })
        .map(UnlockOnDrop::keep)
    }

    /// Open the lock file `path`, creating it if needed, and take its lock.
    pub fn lock_path(&self, path: &Path) -> Result<HeldLock, LockWaitError> {
        let name = path.display().to_string();
        let file = crate::crypto::open_regular_lock_file(path, true)
            .map_err(|e| LockWaitError::Failed(format!("cannot open {name}: {e}")))?;
        self.lock_file(&file, &name)?;
        Ok(HeldLock::of(file))
    }
}

/// Gives a lock back when it came too late.
struct UnlockOnDrop<'f>(Option<&'f fs::File>);

impl UnlockOnDrop<'_> {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for UnlockOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(file) = self.0 {
            let _ = file.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_id::ClientIdentity;
    use std::cell::RefCell;
    use std::sync::Mutex;

    /// A clock that moves only when somebody sleeps.
    #[derive(Default)]
    struct StepClock(Mutex<u64>);

    impl Clock for StepClock {
        fn now_rfc3339(&self) -> String {
            String::new()
        }
        fn now_ms(&self) -> u64 {
            *self.0.lock().unwrap()
        }
        fn sleep(&self, dur: Duration) {
            *self.0.lock().unwrap() += dur.as_millis() as u64;
        }
    }

    const POLL: Duration = Duration::from_millis(250);

    #[test]
    fn all_waits_share_one_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = StepClock::default();
        let deadline = LockDeadline::new(&clock, Duration::from_secs(10), POLL);
        let (first, second) = (tmp.path().join("a.lock"), tmp.path().join("b.lock"));
        let hold = |path: &Path| {
            let file = fs::File::create(path).unwrap();
            file.lock().unwrap();
            RefCell::new(Some(file))
        };

        // The first holder lets go after 7 seconds.
        let held = hold(&first);
        let waited = deadline.take("a", &mut || {
            // Closing the file is not enough: a process that another test starts at this
            // moment has a copy of the handle, and the lock lives on until that one is gone.
            if clock.now_ms() >= 7_000
                && let Some(file) = held.borrow_mut().take()
            {
                file.unlock().unwrap();
            }
            let file = crate::crypto::open_regular_lock_file(&first, true).unwrap();
            Ok(file.try_lock().is_ok().then_some(file))
        });
        assert!(waited.is_ok(), "{waited:?}");
        assert_eq!(clock.now_ms(), 7_000);

        // The second never does: only the three seconds that are left are waited for.
        let _held = hold(&second);
        let err = deadline.lock_path(&second).unwrap_err();
        assert!(
            matches!(&err, LockWaitError::TimedOut { name } if name.contains("b.lock")),
            "{err:?}"
        );
        assert_eq!(clock.now_ms(), 10_000);

        // A free lock needs no waiting, so it is taken after the deadline too.
        assert!(deadline.lock_path(&tmp.path().join("c.lock")).is_ok());
    }

    #[test]
    fn a_lock_that_comes_too_late_is_given_back() {
        let tmp = tempfile::tempdir().unwrap();
        let clock = StepClock::default();
        let deadline = LockDeadline::new(&clock, Duration::from_millis(100), POLL);
        let path = tmp.path().join("late.lock");
        let file = fs::File::create(&path).unwrap();
        let mut asked = 0;
        let late = deadline.take("late", &mut || {
            asked += 1;
            if asked == 1 {
                return Ok(None);
            }
            file.try_lock().unwrap();
            Ok(Some(UnlockOnDrop(Some(&file))))
        });
        assert!(matches!(late, Err(LockWaitError::TimedOut { .. })));
        assert!(
            fs::File::open(&path).unwrap().try_lock().is_ok(),
            "the late lock is still held"
        );
    }

    #[test]
    fn a_held_identity_lock_ends_the_wait_and_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("data")).unwrap();
        let holder = fs::File::create(tmp.path().join("data/.client_id.lock")).unwrap();
        holder.lock().unwrap();
        let clock = StepClock::default();
        let deadline = LockDeadline::new(&clock, Duration::from_secs(5), POLL);
        let err =
            ClientIdentity::load_or_init_by(tmp.path(), Some("host"), None, &deadline).unwrap_err();
        assert!(matches!(err, LockWaitError::TimedOut { .. }), "{err:?}");
        assert_eq!(clock.now_ms(), 5_000);
        assert!(!ClientIdentity::file_path(tmp.path()).exists());

        holder.unlock().unwrap();
        let made =
            ClientIdentity::load_or_init_by(tmp.path(), Some("host"), None, &deadline).unwrap();
        assert_eq!(made.legacy_hostname.as_deref(), Some("host"));
        assert!(!made.merged);
        // An identity that is there is never replaced.
        let again = ClientIdentity::load_or_init_by(tmp.path(), None, None, &deadline).unwrap();
        assert_eq!(again, made);
        let same = Some("6f1d2c3b-0000-4000-8000-000000000001");
        let kept = ClientIdentity::load_or_init_by(tmp.path(), None, same, &deadline).unwrap();
        assert_eq!(kept, made);
    }
}

//! The work of the app that a shutdown waits for.

use crate::i18n::say;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long a shutdown waits for all of it together.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

/// Counts the steps that change something: commands, deploys, holds, recoveries, the effects of a
/// save. The store closes after them, or a stop that ends then could not be recorded.
///
/// A step takes a [`Work`] before any lock and keeps it to its end. A loop takes one for each
/// round, not while it sleeps, and ends with [`crate::DesktopApp::cancellation_token`]. Nothing is
/// aborted: what takes longer than [`SHUTDOWN_WAIT`] ends with the process.
#[derive(Debug, Clone, Default)]
pub struct RunningWork(Arc<Shared>);

#[derive(Debug, Default)]
struct Shared {
    now: Mutex<Now>,
    ended: Condvar,
}

#[derive(Debug, Default)]
struct Now {
    steps: usize,
    closing: bool,
}

/// One step that runs. It counts until it is dropped.
#[must_use = "the step counts only while this is kept"]
#[derive(Debug)]
pub struct Work(RunningWork);

/// What a save wants from the tasks that change Docker. The save itself does not wait for them,
/// and during the start they wait until what is there was put in order.
#[derive(Debug, Default)]
pub struct Due {
    /// What may run from this computer's own IP can have changed.
    pub hold: tokio::sync::Notify,
    /// The setting of the LAN fence changed.
    pub fence: tokio::sync::Notify,
    /// The IP checks were turned on or off.
    pub ip_checks: tokio::sync::Notify,
}

impl RunningWork {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.0.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begin a step. An error, for the user: the app is closing, so nothing new begins.
    pub fn begin(&self) -> Result<Work, String> {
        let mut now = self.now();
        if now.closing {
            return Err(say("go.runtime.lock.closing", &[]));
        }
        now.steps += 1;
        Ok(Work(self.clone()))
    }

    /// Let nothing new begin.
    pub(crate) fn close(&self) {
        self.now().closing = true;
    }

    /// Let nothing new begin, but only when no step runs now. `false`: one runs, and nothing was
    /// closed.
    pub fn close_when_idle(&self) -> bool {
        let mut now = self.now();
        now.closing |= now.steps == 0;
        now.steps == 0
    }

    /// How many steps run now.
    pub fn count(&self) -> usize {
        self.now().steps
    }

    /// Wait until no step runs, `limit` at most. Answers how many still do. It blocks its thread,
    /// so a step must not call it.
    pub(crate) fn wait(&self, limit: Duration) -> usize {
        let end = Instant::now() + limit;
        let mut now = self.now();
        while now.steps > 0 {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let woken = self.0.ended.wait_timeout(now, left);
            now = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
        now.steps
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.0.now().steps -= 1;
        self.0.0.ended.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_close_leaves_a_step_and_the_door_alone() {
        let running = RunningWork::default();
        let step = running.begin().unwrap();
        assert!(!running.close_when_idle());
        drop(running.begin().unwrap());
        drop(step);
        assert!(running.close_when_idle());
        assert!(running.begin().is_err());
    }

    #[test]
    fn a_wait_ends_with_the_last_step() {
        let running = RunningWork::default();
        assert_eq!(running.wait(Duration::ZERO), 0);
        let (first, second) = (running.begin().unwrap(), running.begin().unwrap());
        running.close();
        let closing = "CashPilot Club Desktop is closing, so this was not done";
        assert_eq!(running.begin().unwrap_err(), closing);
        drop(first);
        assert_eq!(running.wait(Duration::from_millis(20)), 1, "one still runs");
        let waits = running.clone();
        let waits = std::thread::spawn(move || waits.wait(Duration::from_secs(60)));
        drop(second);
        assert_eq!(waits.join().unwrap(), 0);
    }

    /// A step that panics does not hold up the shutdown.
    #[test]
    fn a_step_that_panics_ends() {
        let running = RunningWork::default();
        let step = running.clone();
        let step = std::thread::spawn(move || {
            let _work = step.begin().unwrap();
            panic!("a step");
        });
        step.join().unwrap_err();
        assert_eq!(running.wait(Duration::ZERO), 0);
    }
}

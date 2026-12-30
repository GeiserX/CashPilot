//! One read of the scheduled task for all the questions of one step.
//!
//! On Windows each read starts a PowerShell, and one step asks for the program, the arguments
//! and the settings of the same task. Outside a step every question reads again.

use std::cell::RefCell;
use std::marker::PhantomData;

/// The text of the task, or `None` when there is no such task.
type Task = Option<String>;
/// What one read gave: the task, or why it cannot be read.
type Answer = Result<Task, String>;

thread_local! {
    /// `None`: no step is open on this thread. `Some(None)`: one is, and nothing was read yet.
    /// Each thread has its own, so a step never answers a question of another thread.
    static STEP: RefCell<Option<Option<Answer>>> = const { RefCell::new(None) };
}

/// An open step. The text is forgotten when this is dropped, however the step ends. A step
/// inside another one belongs to it.
#[must_use = "the step ends as soon as this is dropped"]
pub struct Step {
    outermost: bool,
    /// It has to be dropped on the thread that opened it.
    _this_thread: PhantomData<*const ()>,
}

impl Step {
    pub fn open() -> Self {
        let outermost = STEP.with_borrow(Option::is_none);
        if outermost {
            STEP.set(Some(None));
        }
        Self {
            outermost,
            _this_thread: PhantomData,
        }
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        if self.outermost {
            STEP.set(None);
        }
    }
}

/// What this step has read already, or else what `query` reads now. An error is kept as well: a
/// computer that gives no answer takes the whole limit, and one step waits for that only once.
/// Whoever writes calls [`forget`] first, so it never acts on something that was kept.
pub fn read(query: impl FnOnce() -> Answer) -> Answer {
    if let Some(Some(answer)) = STEP.with_borrow(Clone::clone) {
        return answer;
    }
    let answer = query();
    forget_or_keep(Some(answer.clone()));
    answer
}

/// The next question reads again. For a program that is about to change the task.
pub fn forget() {
    forget_or_keep(None);
}

fn forget_or_keep(answer: Option<Answer>) {
    STEP.with_borrow_mut(|step| {
        if let Some(known) = step {
            *known = answer;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(text: &str) -> Task {
        read(|| Ok(Some(text.to_owned()))).unwrap()
    }

    #[test]
    fn a_step_reads_once_and_what_comes_after_it_reads_again() {
        let is = |text: &str| Some(text.to_owned());
        assert_eq!((ask("a"), ask("b")), (is("a"), is("b")), "outside a step");
        let step = Step::open();
        assert_eq!((ask("c"), ask("d")), (is("c"), is("c")));
        drop(Step::open());
        assert_eq!(ask("e"), is("c"), "a step inside this one ended it");
        std::thread::scope(|other| {
            let answer = other.spawn(|| ask("f")).join().unwrap();
            assert_eq!(
                answer,
                is("f"),
                "another thread got the answer of this step"
            );
        });
        forget();
        assert_eq!((ask("g"), ask("h")), (is("g"), is("g")), "after a change");
        drop(step);
        assert_eq!(ask("i"), is("i"));
        let panics = std::panic::catch_unwind(|| {
            let _step = Step::open();
            ask("j");
            panic!("the step does not reach its end");
        });
        assert!(panics.is_err());
        assert_eq!(ask("k"), is("k"));
    }

    #[test]
    fn a_missing_task_and_an_error_are_answers_of_their_step_only() {
        let denied = || Err("access denied".to_owned());
        assert_eq!(read(denied), denied());
        assert_eq!(ask("a").as_deref(), Some("a"), "outside a step");
        let step = Step::open();
        assert_eq!(read(denied), denied());
        let again = read(|| panic!("this step has asked already"));
        assert_eq!(again, denied());
        // Before a write the task is read again, and that answer counts.
        forget();
        assert_eq!(ask("b").as_deref(), Some("b"));
        forget();
        assert_eq!(read(|| Ok(None)), Ok(None));
        assert_eq!(ask("c"), None);
        forget();
        assert_eq!(read(denied), denied());
        drop(step);
        assert_eq!(ask("d").as_deref(), Some("d"), "after the step");
        let _next = Step::open();
        assert_eq!(ask("e").as_deref(), Some("e"), "in the next step");
    }
}

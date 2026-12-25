//! One read of the scheduled task for all the questions of one step.
//!
//! On Windows each read starts a PowerShell, and one step asks for the program, the arguments
//! and the settings of the same task. Outside a step every question reads again.

use std::cell::RefCell;
use std::marker::PhantomData;

/// The text of the task, or `None` when there is no such task.
type Task = Option<String>;

thread_local! {
    /// `None`: no step is open on this thread. `Some(None)`: one is, and nothing was read yet.
    /// Each thread has its own, so a step never answers a question of another thread.
    static STEP: RefCell<Option<Option<Task>>> = const { RefCell::new(None) };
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

/// What this step has read already, or else what `query` reads now. An error is never kept.
pub fn read(query: impl FnOnce() -> Result<Task, String>) -> Result<Task, String> {
    if let Some(Some(task)) = STEP.with_borrow(Clone::clone) {
        return Ok(task);
    }
    let task = query()?;
    forget_or_keep(Some(task.clone()));
    Ok(task)
}

/// The next question reads again. For a program that is about to change the task.
pub fn forget() {
    forget_or_keep(None);
}

fn forget_or_keep(task: Option<Task>) {
    STEP.with_borrow_mut(|step| {
        if let Some(known) = step {
            *known = task;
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
    fn a_missing_task_is_an_answer_and_an_error_is_none() {
        let _step = Step::open();
        assert!(read(|| Err("access denied".to_owned())).is_err());
        assert_eq!(ask("a").as_deref(), Some("a"));
        forget();
        assert_eq!(read(|| Ok(None)), Ok(None));
        assert_eq!(ask("b"), None);
    }
}

//! For the timing probe of this trial branch only: what the takeover read, step by step, on the
//! thread that asked. It never holds the text of an environment, only places and lengths.

use std::cell::RefCell;

thread_local! {
    static STEPS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn note(step: impl Into<String>) {
    STEPS.with_borrow_mut(|steps| steps.push(step.into()));
}

/// Everything noted on this thread since the last call.
pub fn take() -> Vec<String> {
    STEPS.take()
}

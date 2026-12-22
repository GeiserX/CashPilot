//! Test hooks, compiled only into test and `fault-injection` builds. The takeover and every
//! private file write name the points they pass, so a test can copy the folder as a kill at
//! that point would leave it, or make a write fail as a full disk does.

use std::cell::{Cell, RefCell};
use std::io;

type Hook = Box<dyn FnMut(&str) -> io::Result<()>>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    static UNLINKS_UNPROVEN: Cell<bool> = const { Cell::new(false) };
}

/// Run `hook` at every point this thread passes; `None` stops it. An error makes a write
/// fail: at `write <file>` nothing is written, at `written <file>` the file is in place but
/// its folder was not synced. Other points ignore the result.
pub fn set_hook(hook: Option<Hook>) {
    HOOK.with(|h| *h.borrow_mut() = hook);
}

/// Behave on this thread like a platform that cannot sync a folder (Windows).
pub fn set_unlinks_unproven(unproven: bool) {
    UNLINKS_UNPROVEN.with(|u| u.set(unproven));
}

pub(crate) fn unlinks_unproven() -> bool {
    UNLINKS_UNPROVEN.with(Cell::get)
}

pub(crate) fn reached(point: &str) -> io::Result<()> {
    let Some(mut hook) = HOOK.with(|h| h.borrow_mut().take()) else {
        return Ok(());
    };
    let result = hook(point);
    HOOK.with(|h| *h.borrow_mut() = Some(hook));
    result
}

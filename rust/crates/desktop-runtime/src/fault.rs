//! Test hooks, compiled only into test and `fault-injection` builds. The takeover and every
//! private file write name the points they pass, so a test can copy the folder as a kill at
//! that point would leave it, or make a write fail as a full disk does.

use std::cell::RefCell;
use std::io;

type Hook = Box<dyn FnMut(&str) -> io::Result<()>>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Run `hook` at every point this thread passes; `None` stops it. A private file write passes
/// four, and an error makes it fail there as the system would:
/// - `write <file>`: nothing is written;
/// - `rename <file>`: the new bytes are staged, the old file is still in place;
/// - `renamed <file>`: the new file is in place, its folder is not synced;
/// - `written <file>`: both are done.
///
/// Other points ignore the result.
pub fn set_hook(hook: Option<Hook>) {
    HOOK.with(|h| *h.borrow_mut() = hook);
}

pub(crate) fn reached(point: &str) -> io::Result<()> {
    let Some(mut hook) = HOOK.with(|h| h.borrow_mut().take()) else {
        return Ok(());
    };
    let result = hook(point);
    HOOK.with(|h| *h.borrow_mut() = Some(hook));
    result
}

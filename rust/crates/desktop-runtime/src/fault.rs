//! Named points in the steps that write to the disk. In a test build a hook sees every
//! point, so a test can copy the folder as a kill there would leave it, or make the step
//! fail as a full disk would. In every other build a point does nothing, and `build.rs`
//! refuses the feature in a release build.

use std::io;
use std::path::Path;

/// `kind` and the last part of `path` name the point, for example `rename config.json`.
#[cfg(any(test, feature = "fault-injection"))]
pub(crate) fn reached(kind: &str, path: &Path) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    hook::run(&format!("{kind} {name}"))
}

#[cfg(not(any(test, feature = "fault-injection")))]
#[inline]
pub(crate) fn reached(_kind: &str, _path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(any(test, feature = "fault-injection"))]
pub use hook::set_hook;

#[cfg(any(test, feature = "fault-injection"))]
mod hook {
    use std::cell::RefCell;
    use std::io;

    type Hook = Box<dyn FnMut(&str) -> io::Result<()>>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Run `hook` at every point this thread passes; `None` stops it. An error makes the
    /// step fail there, as the system would. A private file write passes these points:
    /// - `write <file>`: nothing is written;
    /// - `rename <file>`: the new bytes are staged, the old file is still in place;
    /// - `renamed <file>`: the new file is in place, its folder is not synced;
    /// - `written <file>`: both are done.
    pub fn set_hook(hook: Option<Hook>) {
        HOOK.with(|h| *h.borrow_mut() = hook);
    }

    pub(super) fn run(point: &str) -> io::Result<()> {
        // The hook is taken out while it runs, so a point it passes itself is not seen.
        let Some(mut hook) = HOOK.with(|h| h.borrow_mut().take()) else {
            return Ok(());
        };
        let result = hook(point);
        HOOK.with(|h| {
            let mut slot = h.borrow_mut();
            if slot.is_none() {
                *slot = Some(hook);
            }
        });
        result
    }
}

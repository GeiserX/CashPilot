//! The work of the background helper in the product: the same app as in the window. And the wait
//! of the window for its turn.

use cashpilot_desktop_app::StartupOptions;
use cashpilot_desktop_runtime::handover::texts;
use cashpilot_desktop_runtime::turn::{HelperLock, TurnError, WORK_WAIT, WorkTurn};
use cashpilot_desktop_services::catalog_view::shipped;
use cashpilot_desktop_start::Parts;
use cashpilot_desktop_start::helper::{
    EndSignal, LOOK, LogEvents, make_room_for_the_new_program, wait_for_the_work, work,
};
use cashpilot_desktop_start::program::OwnProgram;
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Worker {
    signal: EndSignal,
    program: RefCell<OwnProgram>,
}

impl Worker {
    pub fn new(app_dir: &Path) -> io::Result<Self> {
        // The path that the service manager starts. An update may point a link there to another
        // file, and the system would name the old one.
        let started = std::env::args_os().next().map(PathBuf::from);
        let exe = match started.filter(|path| path.is_absolute()) {
            Some(exe) => exe,
            None => std::env::current_exe()?,
        };
        Ok(Self {
            signal: EndSignal::listen()?,
            program: RefCell::new(OwnProgram::new(&exe, app_dir)),
        })
    }

    /// Sleep before the next takeover. A new program may be the one that can do it.
    pub fn pause(&self, long: Duration) {
        let end = Instant::now() + long;
        while Instant::now() < end {
            if self.program.borrow_mut().is_replaced() {
                make_room_for_the_new_program();
            }
            std::thread::sleep(LOOK);
        }
    }

    /// Wait until no window has the folder.
    pub fn turn(&self, app_dir: &Path, lock: &HelperLock) -> io::Result<WorkTurn> {
        wait_for_the_work(app_dir, lock, &self.signal, &mut self.program.borrow_mut())
    }

    /// Run the app until a window wants the folder. An error: it did not start.
    pub fn work(&self, app_dir: &Path, turn: WorkTurn) -> Result<(), String> {
        self.work_with(app_dir, turn, |product| product)
    }

    /// [`Self::work`]. Only a test changes the parts, so that they reach nothing outside of it.
    pub(crate) fn work_with(
        &self,
        app_dir: &Path,
        turn: WorkTurn,
        change: impl FnOnce(Parts) -> Parts,
    ) -> Result<(), String> {
        let mut opts = StartupOptions::new(app_dir);
        opts.env = crate::gui::startup_env(|key| std::env::var_os(key));
        opts.discontinued = shipped().discontinued();
        opts.os_locales = sys_locale::get_locales().collect();
        work(
            turn,
            change(crate::gui::product_parts()),
            opts,
            Arc::new(LogEvents),
            &self.signal,
            &mut self.program.borrow_mut(),
        )
    }
}

/// Take the turn of the window. While the helper stops, `say` gets what the window waits for. An
/// error is a code, and the text for the user.
pub fn turn_of_window(
    app_dir: &Path,
    cancelled: &dyn Fn() -> bool,
    say: impl FnOnce(String),
) -> Result<WorkTurn, (&'static str, String)> {
    let say = std::cell::Cell::new(Some(say));
    let waits = || {
        if let Some(say) = say.take() {
            say(texts::waits_for_the_helper());
        }
        cancelled()
    };
    let turn = WorkTurn::for_window(app_dir, WORK_WAIT, &waits);
    // The folder can become free after the user closed the window. Nothing begins then.
    let turn = turn.and_then(|turn| match cancelled() {
        true => Err(TurnError::Cancelled),
        false => Ok(turn),
    });
    turn.map_err(|why| match why {
        TurnError::AnotherWindow => ("another_window", texts::another_window()),
        TurnError::HelperStays => ("helper_stays", texts::helper_stays()),
        TurnError::Cancelled => ("cancelled", String::new()),
        TurnError::Failed(why) => (
            "lock_failed",
            texts::cause_and_steps(&why, &texts::data_folder_not_written()),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_desktop_runtime::turn::window_is_there;
    use std::cell::Cell;

    /// The helper frees the folder in the moment when the user closes the window. The takeover
    /// would begin with the turn that this gives.
    #[test]
    fn a_window_that_closes_gets_no_turn_on_a_free_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let none = |_: String| panic!("it did not wait");
        let refused = turn_of_window(dir, &|| true, none).err();
        assert_eq!(refused, Some(("cancelled", String::new())));
        assert!(!window_is_there(dir).unwrap(), "it keeps the folder");

        // The user closes the window while it waits, and only then the folder gets free.
        let lock = HelperLock::try_take(dir).unwrap().unwrap();
        let works = WorkTurn::for_helper(dir, &lock).unwrap();
        assert!(works.is_some());
        let works = Cell::new(works);
        let (asked, waits) = (Cell::new(0), Cell::new(false));
        let closes = || {
            asked.set(asked.get() + 1);
            drop(works.take());
            asked.get() > 1
        };
        let refused = turn_of_window(dir, &closes, |_| waits.set(true)).err();
        assert_eq!(refused, Some(("cancelled", String::new())));
        assert!(waits.get() && !window_is_there(dir).unwrap());

        // A window that stays open works.
        assert!(turn_of_window(dir, &|| false, none).is_ok());
    }
}

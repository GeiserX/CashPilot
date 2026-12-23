//! What the user reads when a takeover stops, without the technical cause.
//!
//! Each function is one text of whole sentences, and its parts have names, so a translation
//! can put them in its own order. No text is built from pieces of sentences.

use super::failure::{Earning, Phase};
use crate::helper::{DEFAULT_LABEL, LINUX_UNIT_NAME};
use crate::paths::TargetOs;
use std::path::Path;

pub fn how_far(phase: Phase) -> &'static str {
    match phase {
        Phase::BeforeChange => "CashPilot has not changed anything.",
        Phase::Stopping => {
            "CashPilot could not finish the stop of the old version. Your data is unchanged."
        }
        Phase::OldVersionStopped => "CashPilot stopped the old version. Your data is unchanged.",
        Phase::Updating => "CashPilot did not finish the update of your data. Nothing is lost.",
    }
}

pub fn background_earning(phase: Phase, earning: Earning) -> &'static str {
    match (earning, phase) {
        (Earning::OldVersionRuns, Phase::OldVersionStopped | Phase::Updating) => {
            "The old version was opened again, and background earning runs in it."
        }
        (Earning::OldVersionRuns, _) => "Background earning still runs in the old version.",
        (Earning::Off, _) => "Background earning is off.",
        (Earning::Unknown, _) => "CashPilot cannot tell whether background earning runs.",
    }
}

pub fn why(cause: &str) -> String {
    format!("Why: {cause}.")
}

pub fn what_to_do(steps: &str) -> String {
    format!("What to do: {steps}.")
}

/// A window that shows a refusal does not start again by itself, and a second start only
/// brings it to the front. Closing it quits this version on every system.
pub const TRY_AGAIN: &str = "To try again, close the CashPilot window and open CashPilot again.";

pub const DAEMON_TRIES_AGAIN: &str = "CashPilot also tries again by itself in the background.";

pub fn copy_to_restore(folder: &Path) -> String {
    format!(
        "A checked copy of your data, made before this update, is in {folder}. To use it, quit CashPilot and copy the files from there into an empty folder, but leave out these files: {left_out}. Some file names start with a dot and are hidden; copy them too. Saved passwords open only on this computer account.",
        folder = folder.display(),
        left_out = crate::final_backup::NOT_TO_RESTORE.join(", ")
    )
}

pub fn older_copy(folder: &Path) -> String {
    format!(
        "This try made no new copy of your data. A copy of an earlier try is in {folder}, and later changes are not in it. Your data is still in its place, so do not put this copy over it.",
        folder = folder.display()
    )
}

/// Only for a file that merely notes which CashPilot programs run or ran.
pub fn process_list_unreadable(file: &Path) -> String {
    format!(
        "Quit every CashPilot program. If this stays, delete {file}: it only notes which CashPilot programs run",
        file = file.display()
    )
}

/// The note of an unfinished takeover names programs that must not run any more, so the way
/// out first makes sure that none does.
pub fn unfinished_note_unreadable(file: &Path) -> String {
    format!(
        "An earlier start did not finish, and {file} says which old program must not run any more. Check this disk for errors and put a backup of this file there. Without a backup, restart this computer, do not open the old version, and move the file to another folder",
        file = file.display()
    )
}

/// The setup belongs to the user and to the system. It is never a mere note.
pub fn registration_unreadable(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => format!(
            "Make sure this computer account may read ~/Library/LaunchAgents/{DEFAULT_LABEL}.plist. Keep this file: it holds the setup of background earning. To see what is wrong with it, open Terminal and run: plutil -lint ~/Library/LaunchAgents/{DEFAULT_LABEL}.plist. If it is damaged, put a backup of it there"
        ),
        TargetOs::Windows => {
            "Open Task Scheduler, go to Task Scheduler Library, CashPilot, and look whether Helper opens without an error. Keep this task: it holds the setup of background earning. If Task Scheduler does not open, restart this computer".to_owned()
        }
        TargetOs::Linux => format!(
            "Make sure this computer account may read ~/.config/systemd/user/{LINUX_UNIT_NAME}. Keep this file: it holds the setup of background earning. To see what is wrong with it, open a terminal and run: systemctl --user cat {LINUX_UNIT_NAME}. If it is damaged, put a backup of it there"
        ),
    }
}

/// Nothing says that the process is CashPilot, so the text never tells the user to end it.
pub fn unidentified_process() -> String {
    "Leave this process alone: CashPilot cannot tell which program it is. Restart this computer. If this stays and another account is signed in, sign that account out".to_owned()
}

/// A process with the name of CashPilot that this account may not look into.
pub fn hidden_program(steps: &str) -> String {
    format!(
        "If another account is signed in on this computer, quit CashPilot there or sign that account out. If the program is yours, follow these steps. {steps}"
    )
}

/// The window of an earlier version. It did not have an icon in the tray on every system.
pub fn quit_the_old_window(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => {
            "Go to the window of the earlier version, the one without this message, and press Command-Q"
        }
        TargetOs::Windows | TargetOs::Linux => {
            "Close the window of the earlier version. It is the one without this message"
        }
    }
    .to_owned()
}

pub fn wait_for_the_other_program() -> String {
    "Wait until this program has finished".to_owned()
}

/// The service manager was faster than we were. The next try usually works.
pub fn helper_restarted(steps: &str) -> String {
    format!("Try again. If this stays, follow these steps. {steps}")
}

/// End an old helper without our own window, which is blocked while this is shown. The
/// registration stays, so the takeover sets background earning up again.
pub fn end_the_old_helper(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => format!(
            "If a window of the earlier version is open, go to it and press Command-Q. Then open Terminal and run: launchctl bootout gui/$(id -u)/{DEFAULT_LABEL}. If the named program still runs, end it in Activity Monitor"
        ),
        TargetOs::Windows => {
            "Close the window of the earlier version if one is open. Then open Task Scheduler, go to Task Scheduler Library, CashPilot, right-click Helper and choose End. If the named program still runs, end it in Task Manager".to_owned()
        }
        TargetOs::Linux => format!(
            "Close the window of the earlier version if one is open. Then open a terminal and run: systemctl --user stop {LINUX_UNIT_NAME}. If the named program still runs, end it with: kill <process number>"
        ),
    }
}

/// Take a setup of background earning away that this version cannot judge.
pub fn turn_background_earning_off(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => format!(
            "Open Terminal and run: launchctl bootout gui/$(id -u)/{DEFAULT_LABEL}; rm ~/Library/LaunchAgents/{DEFAULT_LABEL}.plist. Then try again and turn background earning on in Settings"
        ),
        TargetOs::Windows => {
            "Open Task Scheduler, go to Task Scheduler Library, CashPilot, right-click Helper and choose End, then Delete. Then try again and turn background earning on in Settings".to_owned()
        }
        TargetOs::Linux => format!(
            "Open a terminal and run: systemctl --user disable --now {LINUX_UNIT_NAME}; rm ~/.config/systemd/user/{LINUX_UNIT_NAME}. Then try again and turn background earning on in Settings"
        ),
    }
}

/// The private copy of the database has no place in the temporary folder.
pub fn temp_folder_full(folder: &Path) -> String {
    format!(
        "Make room on the disk of the temporary folder {folder}, and make sure this computer account may write there. Then try again",
        folder = folder.display()
    )
}

pub fn old_vm_with_guard() -> String {
    "The Secure VM of an earlier version is on this computer. This version cannot manage it, and nothing was changed. CashPilot has looked, and the old guard is still in place.".to_owned()
}

pub fn old_vm_guard_not_confirmed() -> String {
    "The Secure VM of an earlier version is on this computer. This version cannot manage it, and nothing was changed. CashPilot could not confirm that the old guard is in place.".to_owned()
}

pub fn old_vm_unknown(cause: &str) -> String {
    format!(
        "CashPilot cannot tell whether the Secure VM of an earlier version and its guard are on this computer ({cause}). This version cannot manage them, and nothing was changed."
    )
}

pub fn old_vm_folder_only(folder: &str) -> String {
    format!(
        "The data folder of an earlier version's Secure VM is on this computer ({folder}), but CashPilot cannot find its guard. This version cannot manage it, and nothing was changed."
    )
}

pub fn no_secure_vm() -> String {
    "This version cannot manage a Secure VM on Windows, and nothing was changed.".to_owned()
}

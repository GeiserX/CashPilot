//! What the user reads when a takeover stops, without the technical cause.
//!
//! Each function is one text of whole sentences, and its parts have names, so a translation
//! can put them in its own order. No text is built from pieces of sentences.

use super::failure::{Earning, Phase};
use crate::helper::{DEFAULT_LABEL, LINUX_UNIT_NAME};
use crate::paths::TargetOs;
use std::path::{Path, PathBuf};

/// `text` with each Windows path the way the user knows it. A resolved path starts with
/// `\\?\` there. Only for what is read: the path that is opened stays as it is.
pub fn with_plain_paths(text: &str) -> String {
    text.replace(r"\\?\UNC\", r"\\").replace(r"\\?\", "")
}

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

/// `text` without a line break of any system. SQLite reports a damaged database on several
/// lines, and Windows and old programs end a line with other characters.
pub fn one_line(text: &str) -> String {
    text.split(|c: char| (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}'))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The technical cause, on one line.
pub fn why(cause: &str) -> String {
    format!("Why: {}.", one_line(cause))
}

pub fn what_to_do(steps: &str) -> String {
    format!("What to do: {}.", one_line(steps))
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
        "A checked copy of your data is in {folder}, but later changes may be missing. Your data is still in its place, so do not put this copy over it.",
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

/// The program that background earning starts, as the user sees it: on macOS the app.
fn program_shown(exe: &str) -> &str {
    exe.find(".app/Contents/").map_or(exe, |at| &exe[..at + 4])
}

/// Background earning starts another copy of this version. This build has no switch for it,
/// but the setup names a place, so a copy that is put there is the one it starts.
pub fn earning_uses_another_copy(exe: &str, is_there: bool, own_exe: &str) -> String {
    let (exe, own) = (program_shown(exe), program_shown(own_exe));
    with_plain_paths(&if is_there {
        format!(
            "Background earning is set up to start another copy of CashPilot: {exe}. This copy is {own}. To use this copy for it, close CashPilot, put this copy in the place of the other one with exactly that name, and restart this computer"
        )
    } else {
        format!(
            "Background earning is set up to start CashPilot from {exe}, and it is not there now. This copy is {own}. To repair background earning, close CashPilot, move this copy to that place with exactly that name, and restart this computer"
        )
    })
}

/// Background earning cannot start a program from a place that will be gone.
pub fn move_the_app() -> String {
    "Close CashPilot. In Finder, move it to the Applications folder, and open it from there"
        .to_owned()
}

/// The setup is whole. What the new one needs is missing, and the cause names it.
pub fn registration_not_written(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => {
            "Keep the setup of background earning. Check this disk for room and errors, and make sure this computer account may write in ~/Library/LaunchAgents and in the logs folder of the CashPilot data folder. If this stays, restart this computer".to_owned()
        }
        TargetOs::Windows => {
            "Keep the setup of background earning. Check this disk for room and errors, and make sure Task Scheduler opens without an error. If this stays, restart this computer".to_owned()
        }
        TargetOs::Linux => {
            "Keep the setup of background earning. Check this disk for room and errors, and make sure this computer account may write in ~/.config/systemd/user. If this stays, restart this computer".to_owned()
        }
    }
}

/// `turn_off` takes the setup away.
pub fn setup_with_an_unknown_setting(turn_off: &str) -> String {
    format!(
        "Take the named setting out of the setup of background earning. If you do not need background earning, you can also remove the whole setup. {turn_off}"
    )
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

/// End an old helper without our own window, which is blocked while this is shown. The setup
/// of background earning can belong to another program than the named one, so it is touched
/// only when the named program comes back. It stays, and the takeover sets it up again.
pub fn end_the_old_helper(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => format!(
            "If a window of the earlier version is open, go to it and press Command-Q. If the named program still runs, end it in Activity Monitor. If it starts again by itself, open Terminal and run: launchctl bootout gui/$(id -u)/{DEFAULT_LABEL}"
        ),
        TargetOs::Windows => {
            "Close the window of the earlier version if one is open. If the named program still runs, end it in Task Manager. If it starts again by itself, open Task Scheduler, go to Task Scheduler Library, CashPilot, right-click Helper and choose End".to_owned()
        }
        TargetOs::Linux => format!(
            "Close the window of the earlier version if one is open. If the named program still runs, open a terminal and end it with: kill <process number>. If it starts again by itself, run: systemctl --user stop {LINUX_UNIT_NAME}"
        ),
    }
}

/// The service manager has a job loaded that cannot be judged. Only launchd can.
pub fn unload_the_job() -> String {
    format!(
        "Open Terminal and run: launchctl bootout gui/$(id -u)/{DEFAULT_LABEL}. The setup of background earning stays, and it loads again at the next sign-in"
    )
}

/// A helper from the place of this program that neither version has noted. This version could
/// not write its note when the disk was full.
pub fn helper_without_a_note(steps: &str) -> String {
    format!(
        "Free some room on this disk, because a full disk keeps a helper of this version from noting itself. Then end this helper. {steps}"
    )
}

/// Take a setup of background earning away that this version cannot judge.
pub fn turn_background_earning_off(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => format!(
            "Open Terminal and run: launchctl bootout gui/$(id -u)/{DEFAULT_LABEL}; rm ~/Library/LaunchAgents/{DEFAULT_LABEL}.plist. Then try again"
        ),
        TargetOs::Windows => {
            "Open Task Scheduler, go to Task Scheduler Library, CashPilot, right-click Helper and choose End, then Delete. Then try again".to_owned()
        }
        TargetOs::Linux => format!(
            "Open a terminal and run: systemctl --user disable --now {LINUX_UNIT_NAME}; rm ~/.config/systemd/user/{LINUX_UNIT_NAME}. Then try again"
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

pub fn other_account_runs_it(programs: &str, folder: &Path) -> String {
    format!(
        "Another account of this computer runs CashPilot: {programs}. CashPilot cannot see which data folder it uses, and it has not touched that program. If it uses {folder} too, quit it in that account, because only one CashPilot may work on a folder.",
        folder = folder.display()
    )
}

pub fn old_vm_with_guard() -> String {
    "The guard of an earlier version's Secure VM is still in place on this computer: CashPilot has seen its program and the task that starts it. This version cannot manage the Secure VM, and nothing was changed.".to_owned()
}

pub fn old_vm_guard_not_confirmed() -> String {
    "Files or a task of an earlier version's Secure VM were found on this computer. This version cannot manage it, and nothing was changed. CashPilot could not confirm that the old guard is in place.".to_owned()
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

pub fn finish_the_uninstall() -> String {
    "Run the uninstall again with the deletion of the data. To keep the data, delete the named file"
        .to_owned()
}

pub fn finish_the_restore() -> String {
    "Run the same restore again".to_owned()
}

pub fn data_folder_unreadable() -> String {
    "Make sure this computer account may read the CashPilot data folder".to_owned()
}

pub fn data_folder_not_written() -> String {
    "Check this disk for room and errors, and make sure this computer account may write in the CashPilot data folder".to_owned()
}

pub fn check_the_disk() -> String {
    "Check this disk for room and errors".to_owned()
}

pub fn disk_may_be_damaged() -> String {
    "Check this disk for errors".to_owned()
}

pub fn data_keeps_changing() -> String {
    "Quit every other CashPilot program and every program that syncs or backs up this folder"
        .to_owned()
}

pub fn data_is_busy() -> String {
    "Wait a minute. If this stays, quit every other CashPilot program first".to_owned()
}

pub fn database_not_written() -> String {
    "Quit every other CashPilot program, and check this disk for room and errors".to_owned()
}

pub fn named_file_is_damaged() -> String {
    "Check this disk for errors, or put a backup of the named file there".to_owned()
}

pub fn named_file_unreadable() -> String {
    "Make sure this computer account may read the named file".to_owned()
}

pub fn named_file_not_written() -> String {
    "Make sure this computer account may write the named file, and that no other program locks it"
        .to_owned()
}

pub fn named_file_does_not_fit() -> String {
    "Repair the named file, or move it out of the CashPilot data folder".to_owned()
}

pub fn sign_in_here() -> String {
    "Sign in to this computer and open CashPilot there".to_owned()
}

pub fn unlock_the_keychain() -> String {
    "Unlock the keychain of this computer account and allow CashPilot to use it".to_owned()
}

pub fn folder_of_desktop_1x() -> String {
    "This folder is from CashPilot Desktop 1.x. Open it once with Desktop 2.3, then with this version".to_owned()
}

pub fn database_of_a_newer_version() -> String {
    "Open the folder with the newest CashPilot Desktop, or put a backup of the database there"
        .to_owned()
}

pub fn another_data_folder() -> String {
    "Choose another data folder, then open CashPilot again".to_owned()
}

pub fn file_with_two_names() -> String {
    "Remove the other name, or put a separate copy of the file here, then open CashPilot again"
        .to_owned()
}

pub fn not_the_right_kind() -> String {
    "Move it somewhere else, then open CashPilot again".to_owned()
}

pub fn link_in_the_folder() -> String {
    "Put the real file or folder here instead of the link, then open CashPilot again".to_owned()
}

pub fn path_unreadable() -> String {
    "Make sure this computer account may read and write it, then open CashPilot again".to_owned()
}

pub fn make_some_room() -> String {
    "Free some room on this disk".to_owned()
}

pub fn settings_are_damaged(file: &Path) -> String {
    format!(
        "Repair {file}, or put a backup of it there",
        file = file.display()
    )
}

pub fn identity_is_damaged(file: &Path) -> String {
    format!(
        "Put a backup of {file} there, or move the file somewhere else",
        file = file.display()
    )
}

pub fn database_is_damaged(file: &Path) -> String {
    format!(
        "Quit every CashPilot program. If this stays, put a backup of {file} there",
        file = file.display()
    )
}

pub fn folder_not_written(folder: &Path) -> String {
    format!(
        "Make sure this computer account may write in {folder}, and that no other program locks it",
        folder = folder.display()
    )
}

pub fn have_room(size: &str) -> String {
    format!("Make sure this disk has at least {size} free")
}

/// `unknown` are folders that look like ours and are not proven to be. Each has its own
/// sentence.
pub fn make_room(size: &str, copies: &str, backups: &Path, unknown: &[PathBuf]) -> String {
    let mut sentences = vec![format!(
        "Free {size} on this disk. You can also move the oldest {copies} folders from {backups} to another disk",
        backups = backups.display()
    )];
    sentences.extend(unknown.iter().map(|folder| {
        format!(
            "CashPilot does not know who made {folder}. Look inside it, and remove it if you do not need it",
            folder = folder.display()
        )
    }));
    sentences.join(". ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_shows_windows_paths_the_way_the_user_knows_them() {
        for (path, shown) in [
            (r"\\?\C:\Users\me\data\a.db", r"C:\Users\me\data\a.db"),
            (r"\\?\UNC\server\share\a.db", r"\\server\share\a.db"),
            (r"\\server\share\a.db", r"\\server\share\a.db"),
            ("/home/me/a.db", "/home/me/a.db"),
        ] {
            let text = |path: &str| format!("Cannot read {path}, or write {path}.");
            assert_eq!(with_plain_paths(&text(path)), text(shown));
            let stop = crate::handover::Stop::new("r", text(path), text(path));
            assert_eq!((stop.cause, stop.next), (text(shown), text(shown)));
            let problem = crate::handover::folder::FolderProblem {
                path: path.into(),
                cause: "is a link".to_owned(),
                next: text(path),
            };
            assert_eq!(
                problem.to_string(),
                format!("{shown} is a link. {}", text(shown))
            );
            let message = crate::handover::failure::Failure {
                phase: Phase::Updating,
                earning: Earning::Off,
                daemon_retries: false,
                cause: String::new(),
                next: String::new(),
                copy: Some(path.into()),
                older_copy: None,
            }
            .message();
            assert!(message.contains(&format!(" is in {shown}.")), "{message}");
        }
    }
}

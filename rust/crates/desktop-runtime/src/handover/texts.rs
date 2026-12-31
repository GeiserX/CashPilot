//! What the user reads when a takeover stops, without the technical cause.
//!
//! Each function is one text of whole sentences, and its parts have names, so a translation
//! can put them in its own order. No text is built from pieces of sentences. A cause is not
//! translated: it is what a search or a report of a problem needs.

use super::failure::{Earning, Phase};
use super::folder::check_data_folder;
use crate::config::ConfigSnapshot;
use crate::helper::{DEFAULT_LABEL, LINUX_UNIT_NAME};
use crate::paths::TargetOs;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Every text in every language of CashPilot. English is the source, and each language has all.
const MESSAGES: &str = include_str!("../../locales/takeover_messages.json");

/// The last release of the earlier version. The new ones come from another repository.
const EARLIER_RELEASE: &str = "https://github.com/GeiserX/CashPilot-Desktop/releases/latest";

/// The language of the texts. Only the window sets it: the daemon's log and the command line
/// are English. Tests keep it per thread.
#[cfg(not(test))]
static LANGUAGE: std::sync::RwLock<&str> = std::sync::RwLock::new(cashpilot_i18n::SOURCE);
#[cfg(test)]
thread_local! {
    static LANGUAGE: std::cell::Cell<&'static str> = const { std::cell::Cell::new(cashpilot_i18n::SOURCE) };
}

/// The language that is saved in this folder, "" for none. It only reads. Settings that cannot
/// be read decide nothing, and a folder that the takeover refuses is not opened for them.
pub fn saved_language(app_dir: &Path) -> String {
    check_data_folder(app_dir)
        .ok()
        .and_then(|()| ConfigSnapshot::read(app_dir).ok())
        .map(|settings| settings.config.language)
        .unwrap_or_default()
}

/// Show the texts in the language that is saved in this folder, else in the first one of
/// `system` that CashPilot has.
pub fn use_language_of(app_dir: &Path, system: &[String]) {
    let system: Vec<_> = system.iter().map(String::as_str).collect();
    let language = cashpilot_i18n::resolve_desktop(&saved_language(app_dir), &system, &[]);
    #[cfg(not(test))]
    {
        *LANGUAGE.write().unwrap_or_else(|e| e.into_inner()) = language;
    }
    #[cfg(test)]
    LANGUAGE.set(language);
}

fn language() -> &'static str {
    #[cfg(not(test))]
    {
        *LANGUAGE.read().unwrap_or_else(|e| e.into_inner())
    }
    #[cfg(test)]
    LANGUAGE.get()
}

type Messages = BTreeMap<String, BTreeMap<String, String>>;

fn messages() -> &'static Messages {
    static TABLE: OnceLock<Messages> = OnceLock::new();
    TABLE.get_or_init(|| serde_json::from_str(MESSAGES).expect("the embedded texts are valid"))
}

/// The text `key` in the language of the user.
fn text(key: &str, parts: &[(&str, &str)]) -> String {
    let (all, language) = (messages(), language());
    let message = all[language].get(key).unwrap_or_else(|| &all["en"][key]);
    let parts: serde_json::Map<_, _> = parts
        .iter()
        .map(|(name, part)| ((*name).to_owned(), (*part).into()))
        .collect();
    cashpilot_i18n::format_desktop(language, message, &parts.into())
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn unload_command() -> String {
    format!("launchctl bootout gui/$(id -u)/{DEFAULT_LABEL}")
}

/// `text` with each Windows path the way the user knows it. A resolved path starts with
/// `\\?\` there. Only for what is read: the path that is opened stays as it is.
pub fn with_plain_paths(text: &str) -> String {
    text.replace(r"\\?\UNC\", r"\\").replace(r"\\?\", "")
}

pub fn how_far(phase: Phase) -> String {
    let key = match phase {
        Phase::BeforeChange => "before_change",
        Phase::Stopping => "stopping",
        Phase::OldVersionStopped => "old_version_stopped",
        Phase::Updating => "updating",
    };
    text(key, &[])
}

pub fn background_earning(phase: Phase, earning: Earning) -> String {
    let key = match (earning, phase) {
        (Earning::OldVersionRuns, Phase::OldVersionStopped | Phase::Updating) => {
            "earning_came_back"
        }
        (Earning::OldVersionRuns, _) => "earning_runs",
        (Earning::Off, _) => "earning_is_off",
        (Earning::Unknown, _) => "earning_unknown",
    };
    text(key, &[])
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
    text("why", &[("cause", &one_line(cause))])
}

pub fn what_to_do(steps: &str) -> String {
    text("what_to_do", &[("steps", &one_line(steps))])
}

/// A window that shows a refusal does not start again by itself, and a second start only
/// brings it to the front. Closing it quits this version on every system.
pub fn try_again() -> String {
    text("try_again", &[])
}

pub fn daemon_tries_again() -> String {
    text("daemon_tries_again", &[])
}

pub fn copy_to_restore(folder: &Path) -> String {
    let files = crate::final_backup::NOT_TO_RESTORE.join(", ");
    text(
        "copy_to_restore",
        &[("folder", &shown(folder)), ("files", &files)],
    )
}

pub fn older_copy(folder: &Path) -> String {
    text("older_copy", &[("folder", &shown(folder))])
}

/// Only for a file that merely notes which CashPilot programs run or ran.
pub fn process_list_unreadable(file: &Path) -> String {
    text("process_list_unreadable", &[("file", &shown(file))])
}

/// The note of an unfinished takeover names programs that must not run any more, so the way
/// out first makes sure that none does.
pub fn unfinished_note_unreadable(file: &Path) -> String {
    text("unfinished_note_unreadable", &[("file", &shown(file))])
}

/// The setup belongs to the user and to the system. It is never a mere note.
pub fn registration_unreadable(os: TargetOs) -> String {
    let (key, file, command) = match os {
        TargetOs::MacOs => {
            let plist = format!("~/Library/LaunchAgents/{DEFAULT_LABEL}.plist");
            let command = format!("plutil -lint {plist}");
            ("registration_unreadable_macos", plist, command)
        }
        TargetOs::Windows => {
            return text("registration_unreadable_windows", &[]);
        }
        TargetOs::Linux => (
            "registration_unreadable_linux",
            format!("~/.config/systemd/user/{LINUX_UNIT_NAME}"),
            format!("systemctl --user cat {LINUX_UNIT_NAME}"),
        ),
    };
    text(key, &[("file", &file), ("command", &command)])
}

/// A file beside the systemd unit, which may change what the unit does. The unit is whole.
pub fn registration_changed_by(file: &Path) -> String {
    let command = "systemctl --user daemon-reload";
    text(
        "registration_changed_by",
        &[("file", &shown(file)), ("command", command)],
    )
}

/// The program that background earning starts, as the user sees it: on macOS the app.
fn program_shown(exe: &str) -> &str {
    exe.find(".app/Contents/").map_or(exe, |at| &exe[..at + 4])
}

/// Background earning starts another copy of this version. This build has no switch for it,
/// but the setup names a place, so a copy that is put there is the one it starts.
///
/// Windows does not replace a program that runs, and its helper runs on without a window.
pub fn earning_uses_another_copy(os: TargetOs, exe: &str, is_there: bool, own_exe: &str) -> String {
    let key = match os {
        _ if !is_there => "another_copy_is_gone",
        TargetOs::Windows => "another_copy_windows",
        TargetOs::MacOs | TargetOs::Linux => "another_copy",
    };
    let (other, own) = (program_shown(exe), program_shown(own_exe));
    with_plain_paths(&text(key, &[("other", other), ("own", own)]))
}

/// Background earning cannot start a program from a place that will be gone.
pub fn move_the_app() -> String {
    text("move_the_app", &[])
}

/// The setup is whole. What the new one needs is missing, and the cause names it.
pub fn registration_not_written(os: TargetOs) -> String {
    let key = match os {
        TargetOs::MacOs => "registration_not_written_macos",
        TargetOs::Windows => "registration_not_written_windows",
        TargetOs::Linux => "registration_not_written_linux",
    };
    text(key, &[])
}

/// `turn_off` takes the setup away.
pub fn setup_with_an_unknown_setting(turn_off: &str) -> String {
    text("unknown_setting", &[("steps", turn_off)])
}

/// Nothing says that the process is CashPilot, so the text never tells the user to end it.
pub fn unidentified_process() -> String {
    text("unidentified_process", &[])
}

/// A program of the earlier version that does not end.
pub fn restart_this_computer() -> String {
    text("restart_this_computer", &[])
}

/// A process with the name of CashPilot that this account may not look into.
pub fn hidden_program(steps: &str) -> String {
    text("hidden_program", &[("steps", steps)])
}

/// The window of an earlier version. It did not have an icon in the tray on every system.
pub fn quit_the_old_window(os: TargetOs) -> String {
    let key = match os {
        TargetOs::MacOs => "quit_the_old_window_macos",
        TargetOs::Windows | TargetOs::Linux => "quit_the_old_window",
    };
    text(key, &[])
}

pub fn wait_for_the_other_program() -> String {
    text("wait_for_the_program", &[])
}

/// The service manager was faster than we were. The next try usually works.
pub fn helper_restarted(steps: &str) -> String {
    text("helper_restarted", &[("steps", steps)])
}

/// End an old helper without our own window, which is blocked while this is shown. The setup
/// of background earning can belong to another program than the named one, so it is touched
/// only when the named program comes back. It stays, and the takeover sets it up again.
pub fn end_the_old_helper(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => text("end_the_helper_macos", &[("command", &unload_command())]),
        TargetOs::Windows => text("end_the_helper_windows", &[]),
        TargetOs::Linux => {
            let command = format!("systemctl --user stop {LINUX_UNIT_NAME}");
            text("end_the_helper_linux", &[("command", &command)])
        }
    }
}

/// The service manager has a job loaded that cannot be judged. Only launchd can.
pub fn unload_the_job() -> String {
    text("unload_the_job", &[("command", &unload_command())])
}

/// A helper from the place of this program that neither version has noted. This version could
/// not write its note when the disk was full.
pub fn helper_without_a_note(steps: &str) -> String {
    text("helper_without_a_note", &[("steps", steps)])
}

/// Take a setup of background earning away that this version cannot judge.
pub fn turn_background_earning_off(os: TargetOs) -> String {
    match os {
        TargetOs::MacOs => {
            let unload = unload_command();
            let command = format!("{unload}; rm ~/Library/LaunchAgents/{DEFAULT_LABEL}.plist");
            text("turn_earning_off_macos", &[("command", &command)])
        }
        TargetOs::Windows => text("turn_earning_off_windows", &[]),
        TargetOs::Linux => {
            let command = format!(
                "systemctl --user disable --now {LINUX_UNIT_NAME}; rm ~/.config/systemd/user/{LINUX_UNIT_NAME}"
            );
            text("turn_earning_off_linux", &[("command", &command)])
        }
    }
}

/// The private copy of the database has no place in the temporary folder.
pub fn temp_folder_full(folder: &Path) -> String {
    text("temp_folder_full", &[("folder", &shown(folder))])
}

pub fn other_account_runs_it(programs: &str, folder: &Path) -> String {
    text(
        "other_account_runs_it",
        &[("programs", programs), ("folder", &shown(folder))],
    )
}

pub fn old_vm_with_guard() -> String {
    text("old_vm_with_guard", &[])
}

pub fn old_vm_guard_not_confirmed() -> String {
    text("old_vm_guard_not_confirmed", &[])
}

pub fn old_vm_unknown(cause: &str) -> String {
    text("old_vm_unknown", &[("cause", cause)])
}

pub fn old_vm_folder_only(folder: &str) -> String {
    text("old_vm_folder_only", &[("folder", folder)])
}

pub fn no_secure_vm() -> String {
    text("no_secure_vm", &[])
}

pub fn finish_the_uninstall() -> String {
    text("finish_the_uninstall", &[])
}

pub(crate) fn erased_key_files() -> String {
    text("erased_key_files", &[])
}

pub(crate) fn no_keyring() -> String {
    text("no_keyring", &[])
}

pub(crate) fn unlock_for_cleanup() -> String {
    text("unlock_for_cleanup", &[])
}

pub fn finish_the_restore() -> String {
    text("finish_the_restore", &[])
}

pub fn data_folder_unreadable() -> String {
    text("data_folder_unreadable", &[])
}

pub fn data_folder_not_written() -> String {
    text("data_folder_not_written", &[])
}

pub fn check_the_disk() -> String {
    text("check_the_disk", &[])
}

pub fn disk_may_be_damaged() -> String {
    text("disk_may_be_damaged", &[])
}

pub fn data_keeps_changing() -> String {
    text("data_keeps_changing", &[])
}

pub fn data_is_busy() -> String {
    text("data_is_busy", &[])
}

pub fn database_not_written() -> String {
    text("database_not_written", &[])
}

pub fn named_file_is_damaged() -> String {
    text("named_file_is_damaged", &[])
}

pub fn named_file_unreadable() -> String {
    text("named_file_unreadable", &[])
}

pub fn named_file_not_written() -> String {
    text("named_file_not_written", &[])
}

pub fn named_file_does_not_fit() -> String {
    text("named_file_does_not_fit", &[])
}

pub fn sign_in_here() -> String {
    text("sign_in_here", &[])
}

pub fn unlock_the_keychain() -> String {
    text("unlock_the_keychain", &[])
}

/// The end of a cleanup that was to delete the data of a CashPilot that is open.
pub fn close_it_and_uninstall_again() -> String {
    text("close_it_and_uninstall_again", &[])
}

/// The end of a cleanup that was to delete data which the background helper of another copy uses.
/// It would start again by itself, so closing it is not enough.
pub fn another_copy_uses_the_data(program: &str) -> String {
    let text = text("another_copy_uses_the_data", &[("other", program)]);
    with_plain_paths(&text)
}

pub fn folder_of_desktop_1x() -> String {
    text("folder_of_desktop_1x", &[])
}

pub fn database_of_a_newer_version() -> String {
    text("database_of_a_newer_version", &[])
}

pub fn another_data_folder() -> String {
    text("another_data_folder", &[])
}

pub fn file_with_two_names() -> String {
    text("file_with_two_names", &[])
}

/// The other name may be anything, also a file the user needs, so only the log goes.
pub fn log_with_two_names() -> String {
    text("log_with_two_names", &[])
}

pub fn not_the_right_kind() -> String {
    text("not_the_right_kind", &[])
}

pub fn link_in_the_folder() -> String {
    text("link_in_the_folder", &[])
}

pub fn path_unreadable() -> String {
    text("path_unreadable", &[])
}

pub fn make_some_room() -> String {
    text("make_some_room", &[])
}

pub fn settings_are_damaged(file: &Path) -> String {
    text("settings_are_damaged", &[("file", &shown(file))])
}

pub fn identity_is_damaged(file: &Path) -> String {
    text("identity_is_damaged", &[("file", &shown(file))])
}

pub fn database_is_damaged(file: &Path) -> String {
    text("database_is_damaged", &[("file", &shown(file))])
}

pub fn folder_not_written(folder: &Path) -> String {
    text("folder_not_written", &[("folder", &shown(folder))])
}

pub fn have_room(size: &str) -> String {
    text("have_room", &[("size", size)])
}

/// `unknown` are folders that look like ours and are not proven to be. Each has its own
/// sentence.
pub fn make_room(size: &str, copies: &str, backups: &Path, unknown: &[PathBuf]) -> String {
    let steps = text(
        "make_room",
        &[
            ("size", size),
            ("copies", copies),
            ("backups", &shown(backups)),
        ],
    );
    unknown.iter().fold(steps, |steps, folder| {
        text(
            "unknown_folder",
            &[("steps", &steps), ("folder", &shown(folder))],
        )
    })
}

pub fn uses_the_secure_vm() -> String {
    text("uses_the_secure_vm", &[])
}

pub fn takes_server_commands() -> String {
    text("takes_server_commands", &[])
}

pub fn uses_proxied_copies() -> String {
    text("uses_proxied_copies", &[])
}

pub fn runs_without_docker() -> String {
    text("runs_without_docker", &[])
}

pub fn has_service_backups() -> String {
    text("has_service_backups", &[])
}

pub fn has_an_unfinished_restore() -> String {
    text("has_an_unfinished_restore", &[])
}

/// The earlier version may be gone: a setup or a package manager can have replaced it.
pub fn keep_the_earlier_version() -> String {
    text("keep_the_earlier_version", &[("url", EARLIER_RELEASE)])
}

/// After a cause that the user can end in the earlier version.
pub fn keep_the_earlier_version_or_switch_off() -> String {
    text(
        "keep_the_earlier_version_or_switch_off",
        &[("url", EARLIER_RELEASE)],
    )
}

/// For everybody who changes from an earlier version, before and after it.
pub fn what_comes_back_later() -> String {
    text("what_comes_back_later", &[])
}

pub fn waits_for_the_helper() -> String {
    text("waits_for_the_helper", &[])
}

pub fn another_window() -> String {
    text("another_window", &[])
}

pub fn helper_stays() -> String {
    text("helper_stays", &[])
}

/// No service without Docker starts while a node of the earlier version may still run. A new start
/// goes on with the takeover, and it shows its own steps when it cannot.
pub fn takeover_not_finished() -> String {
    text("takeover_not_finished", &[])
}

/// The same while no start has found that this version may work in the folder. A new start looks.
pub fn folder_not_checked() -> String {
    text("folder_not_checked", &[])
}

/// Two nodes with one identity never run. `who` is the number of the other process, or the app
/// while another one of it starts the node.
pub fn identity_in_use(who: &str, folder: &Path) -> String {
    text(
        "identity_in_use",
        &[("who", who), ("folder", &shown(folder))],
    )
}

/// A program that an ended node left behind still has its identity. `who` is its name and number.
pub fn identity_is_held(who: &str, folder: &Path) -> String {
    text(
        "identity_is_held",
        &[("who", who), ("folder", &shown(folder))],
    )
}

/// The settings of a node do not say clearly where its identity is.
pub fn identity_is_unclear(file: &Path) -> String {
    text("identity_is_unclear", &[("file", &shown(file))])
}

/// A cause that has no text of its own, and the steps.
pub fn cause_and_steps(cause: &str, steps: &str) -> String {
    text("cause_and_steps", &[("cause", cause), ("steps", steps)])
}

/// Something changed while CashPilot looked at it. A new start looks again.
pub fn open_again(cause: &str) -> String {
    text("open_again", &[("cause", cause)])
}

pub fn not_copied_yet(reasons: &str) -> String {
    text("not_copied_yet", &[("reasons", reasons)])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names in braces, sorted.
    fn places(message: &str) -> Vec<&str> {
        let mut names: Vec<_> = message
            .split('{')
            .skip(1)
            .map(|rest| rest.split('}').next().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    /// Without these a user reads English, or a sentence without its path.
    #[test]
    fn every_language_has_every_text_with_all_its_parts() {
        let english = &messages()["en"];
        let languages: Vec<_> = messages().keys().map(String::as_str).collect();
        let mut supported = cashpilot_i18n::LANGUAGES.map(|(code, _)| code);
        supported.sort_unstable();
        assert_eq!(languages, supported);
        for (language, texts) in messages() {
            assert!(texts.keys().eq(english.keys()), "{language}");
            for (key, message) in texts {
                assert_eq!(places(message), places(&english[key]), "{language} {key}");
                // A template puts the stop after steps and causes.
                let stop = |text: &str| text.ends_with(['.', '。', '।']);
                assert!(!stop(message) || stop(&english[key]), "{language} {key}");
                // A quote before a brace would show the brace and not the part.
                assert!(!message.contains("'{"), "{language} {key}");
            }
        }
    }

    #[test]
    fn every_text_is_used_and_every_used_text_exists() {
        let source = include_str!("texts.rs").replace('\r', "");
        let source = source.split("#[cfg(test)]\nmod tests").next();
        let quoted: std::collections::BTreeSet<_> =
            source.unwrap().split('"').skip(1).step_by(2).collect();
        for key in messages()["en"].keys() {
            assert!(quoted.contains(key.as_str()), "{key} is not used");
        }
    }

    /// Every function once, on every system: a key that does not exist ends the test.
    fn all_texts() -> Vec<String> {
        let path = Path::new("/data/{one} it's.db");
        let mut all = vec![
            why("cause"),
            what_to_do("steps"),
            try_again(),
            daemon_tries_again(),
            copy_to_restore(path),
            older_copy(path),
            process_list_unreadable(path),
            unfinished_note_unreadable(path),
            registration_changed_by(path),
            move_the_app(),
            setup_with_an_unknown_setting("steps"),
            unidentified_process(),
            restart_this_computer(),
            hidden_program("steps"),
            wait_for_the_other_program(),
            helper_restarted("steps"),
            unload_the_job(),
            helper_without_a_note("steps"),
            temp_folder_full(path),
            other_account_runs_it("programs", path),
            old_vm_with_guard(),
            old_vm_guard_not_confirmed(),
            old_vm_unknown("cause"),
            old_vm_folder_only("folder"),
            no_secure_vm(),
            finish_the_uninstall(),
            erased_key_files(),
            no_keyring(),
            unlock_for_cleanup(),
            finish_the_restore(),
            data_folder_unreadable(),
            data_folder_not_written(),
            check_the_disk(),
            disk_may_be_damaged(),
            data_keeps_changing(),
            data_is_busy(),
            database_not_written(),
            named_file_is_damaged(),
            named_file_unreadable(),
            named_file_not_written(),
            named_file_does_not_fit(),
            sign_in_here(),
            unlock_the_keychain(),
            folder_of_desktop_1x(),
            close_it_and_uninstall_again(),
            another_copy_uses_the_data("/a/CashPilot"),
            database_of_a_newer_version(),
            another_data_folder(),
            file_with_two_names(),
            log_with_two_names(),
            not_the_right_kind(),
            link_in_the_folder(),
            path_unreadable(),
            make_some_room(),
            settings_are_damaged(path),
            identity_is_damaged(path),
            database_is_damaged(path),
            folder_not_written(path),
            have_room("12 MB"),
            make_room("12 MB", "copies-*", path, &[path.into()]),
            cause_and_steps("cause", "steps"),
            open_again("cause"),
            not_copied_yet("reasons"),
            uses_the_secure_vm(),
            takes_server_commands(),
            uses_proxied_copies(),
            runs_without_docker(),
            has_service_backups(),
            has_an_unfinished_restore(),
            keep_the_earlier_version(),
            keep_the_earlier_version_or_switch_off(),
            what_comes_back_later(),
            waits_for_the_helper(),
            another_window(),
            helper_stays(),
            takeover_not_finished(),
            folder_not_checked(),
            identity_in_use("7", path),
            identity_is_held("helper (7)", path),
            identity_is_unclear(path),
        ];
        for os in [TargetOs::MacOs, TargetOs::Windows, TargetOs::Linux] {
            all.extend([
                registration_unreadable(os),
                earning_uses_another_copy(os, "/a/CashPilot", true, "/b/CashPilot"),
                earning_uses_another_copy(os, "/a/CashPilot", false, "/b/CashPilot"),
                registration_not_written(os),
                quit_the_old_window(os),
                end_the_old_helper(os),
                turn_background_earning_off(os),
            ]);
        }
        for phase in [
            Phase::BeforeChange,
            Phase::Stopping,
            Phase::OldVersionStopped,
            Phase::Updating,
        ] {
            all.push(how_far(phase));
            for earning in [Earning::OldVersionRuns, Earning::Off, Earning::Unknown] {
                all.push(background_earning(phase, earning));
            }
        }
        all
    }

    /// A path can hold what a template reads as its own, and a part is never read again.
    #[test]
    fn no_text_shows_a_place_that_nothing_filled() {
        for (language, _) in cashpilot_i18n::LANGUAGES {
            LANGUAGE.set(language);
            for text in all_texts() {
                let rest = text.replace("/data/{one} it's.db", "");
                assert!(!rest.contains(['{', '}']), "{language}: {text}");
            }
        }
    }

    /// The note also shows when background earning is off. Then services stop with the window,
    /// so it says what is missing and where backups are, and nothing about running services.
    #[test]
    fn what_comes_back_later_promises_no_running_services() {
        for (language, _) in cashpilot_i18n::LANGUAGES {
            LANGUAGE.set(language);
            let text = what_comes_back_later();
            let sentences = format!("{text} ")
                .replace(['。', '।'], ". ")
                .matches(". ")
                .count();
            // Thai writes no full stops.
            assert_eq!(sentences, if language == "th" { 0 } else { 2 }, "{text}");
        }
        // "running" and "keep working".
        for (language, claim) in [("en", "running"), ("th", "ทำงานต่อไป")] {
            LANGUAGE.set(language);
            let text = what_comes_back_later();
            assert!(!text.contains(claim), "{text}");
        }
    }

    #[test]
    fn a_refusal_is_in_the_language_of_the_user_and_its_cause_is_not() {
        let app = tempfile::tempdir().unwrap();
        let system = ["xx-YY".to_owned(), "de-AT".to_owned()];
        use_language_of(app.path(), &system);
        assert_eq!(language(), "de");
        let config = app.path().join(crate::config::CONFIG_FILE);
        std::fs::write(&config, r#"{"language":"es"}"#).unwrap();
        use_language_of(app.path(), &system);
        assert_eq!(language(), "es");
        let refusal = crate::handover::failure::Failure {
            phase: Phase::OldVersionStopped,
            earning: Earning::Off,
            daemon_retries: false,
            cause: "cannot read /data/a.db".to_owned(),
            next: settings_are_damaged(Path::new("/data/config.json")),
            copy: None,
            older_copy: None,
        };
        assert_eq!(
            refusal.message(),
            "CashPilot Club detuvo la versión anterior. Tus datos no han cambiado.\n\
             Las ganancias en segundo plano están desactivadas.\n\
             Motivo: cannot read /data/a.db.\n\
             Qué hacer: Repara /data/config.json o pon ahí una copia de seguridad.\n\
             Para intentarlo de nuevo, cierra la ventana de CashPilot Club y vuelve a abrir CashPilot Club."
        );
        // Settings that cannot be read decide nothing, and no language is English.
        std::fs::write(&config, "{").unwrap();
        use_language_of(app.path(), &system);
        assert_eq!(language(), "de");
        use_language_of(app.path(), &[]);
        assert_eq!(language(), "en");
    }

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

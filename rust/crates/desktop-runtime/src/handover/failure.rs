//! The one text a user reads when a takeover stops. The window, `--check`, the daemon's log
//! and `takeover.json` all show this.

use super::texts;
use std::path::PathBuf;

/// How far the takeover got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Before the fence: the data and the old version are as they were.
    BeforeChange,
    /// While the old version was kept from starting again and stopped: it may still run. The
    /// data is as it left it.
    Stopping,
    /// The old version no longer runs, and the data is still as it left it.
    OldVersionStopped,
    /// The data may be partly updated. The checked copy exists.
    Updating,
}

/// What is known about background earning right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Earning {
    /// The old version still runs it.
    OldVersionRuns,
    Off,
    Unknown,
}

/// Why a takeover stopped, and what comes next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub phase: Phase,
    pub earning: Earning,
    /// A daemon of this version is known to run. It tries again without the user.
    pub daemon_retries: bool,
    /// What failed, with the path and the sizes where they matter.
    pub cause: String,
    /// What the user does. Empty when only a new start is needed.
    pub next: String,
    /// The checked copy that was compared with the data: it holds the data as it is, or was
    /// before this update.
    pub copy: Option<PathBuf>,
    /// Without one: the newest checked copy. Nobody knows whether later changes are in it.
    pub older_copy: Option<PathBuf>,
}

impl Failure {
    pub fn message(&self) -> String {
        let mut lines = vec![
            texts::how_far(self.phase),
            texts::background_earning(self.phase, self.earning),
            texts::why(trimmed(&self.cause)),
        ];
        let next = trimmed(&self.next);
        if !next.is_empty() {
            lines.push(texts::what_to_do(next));
        }
        lines.push(texts::try_again());
        if self.daemon_retries {
            lines.push(texts::daemon_tries_again());
        }
        // An old version that works again changes the data after the comparison. When nobody
        // can tell whether one does, the copy may lack something too.
        let current = self.copy.as_ref().filter(|_| self.earning == Earning::Off);
        match (current, self.copy.as_ref().or(self.older_copy.as_ref())) {
            (Some(copy), _) => lines.push(texts::copy_to_restore(copy)),
            (None, Some(older)) => lines.push(texts::older_copy(older)),
            (None, None) => {}
        }
        texts::with_plain_paths(&lines.join("\n"))
    }
}

/// The refusal that a setup shows. No window is open there, and nobody asked about the background
/// helper.
pub fn before_a_setup(cause: &str, next: &str) -> String {
    let lines = [
        texts::how_far(Phase::BeforeChange),
        texts::why(trimmed(cause)),
        texts::what_to_do(trimmed(next)),
    ];
    texts::with_plain_paths(&lines.join("\n"))
}

fn trimmed(text: &str) -> &str {
    text.trim().trim_end_matches('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stopped() -> Failure {
        Failure {
            phase: Phase::OldVersionStopped,
            earning: Earning::Off,
            daemon_retries: false,
            cause: "cannot write /data/backups (disk full), 12 MB are missing".to_owned(),
            next: "free 12 MB on this disk".to_owned(),
            copy: None,
            older_copy: None,
        }
    }

    #[test]
    fn a_copy_that_failed_after_the_stop_says_all_the_user_needs() {
        assert_eq!(
            stopped().message(),
            "CashPilot Club stopped the old version. Your data is unchanged.\n\
             Background earning is off.\n\
             Why: cannot write /data/backups (disk full), 12 MB are missing.\n\
             What to do: free 12 MB on this disk.\n\
             To try again, close the CashPilot Club window and open CashPilot Club again."
        );
    }

    #[test]
    fn a_setup_has_no_window_to_close() {
        for next in [
            texts::keep_the_earlier_version(),
            texts::keep_the_earlier_version_or_switch_off(),
        ] {
            let text = before_a_setup("the disk is full.", &next);
            assert_eq!(text.lines().count(), 3, "{text}");
            assert!(text.starts_with("CashPilot Club has not changed anything.\nWhy: the disk is full.\nWhat to do: Keep using your earlier version. "), "{text}");
            assert!(!text.to_lowercase().contains("window"), "{text}");
        }
    }

    #[test]
    fn a_cause_of_several_lines_is_one_line() {
        let mut failure = stopped();
        for line_break in ["\n", "\r\n", "\r", "\n\n", "\u{85}", "\u{2028}", "\u{b}"] {
            failure.cause = format!(
                "a.db is damaged: *** in database main ***{line_break}Tree 62 page 62: error 11"
            );
            failure.next = format!("repair /data/one{line_break}two");
            let text = failure.message();
            assert_eq!(text.lines().count(), stopped().message().lines().count());
            assert!(
                text.contains("What to do: repair /data/one two.\n"),
                "{text}"
            );
            assert!(
                text.contains(
                    "Why: a.db is damaged: *** in database main *** Tree 62 page 62: error 11.\n"
                ),
                "{line_break:?}: {text}"
            );
        }
    }

    #[test]
    fn a_retry_without_the_user_is_promised_only_when_a_daemon_runs() {
        let mut failure = stopped();
        assert!(!failure.message().contains("by itself"));
        failure.daemon_retries = true;
        assert!(failure.message().contains("by itself in the background"));
    }

    #[test]
    fn the_copy_is_named_and_never_called_the_original() {
        let mut failure = stopped();
        failure.phase = Phase::Updating;
        failure.copy = Some(PathBuf::from("/data/backups/handover-0002-x"));
        let text = failure.message();
        assert!(text.contains("/data/backups/handover-0002-x"));
        assert!(text.contains("into an empty folder"));
        assert!(!text.to_lowercase().contains("original"));
        // Everything that notes a running program or the state of a takeover stays behind.
        for name in crate::final_backup::NOT_TO_RESTORE {
            assert!(text.contains(name), "{name}: {text}");
        }
    }

    #[test]
    fn a_copy_of_an_earlier_try_is_never_offered_as_the_data() {
        let mut failure = stopped();
        failure.older_copy = Some(PathBuf::from("/data/backups/handover-0001-x"));
        let text = failure.message();
        assert!(text.contains("/data/backups/handover-0001-x"), "{text}");
        assert!(text.contains("later changes may be missing"), "{text}");
        assert!(!text.contains("empty folder"), "{text}");
    }

    #[test]
    fn a_copy_is_not_offered_as_the_data_once_the_old_version_may_work_again() {
        let mut failure = stopped();
        failure.phase = Phase::Updating;
        failure.copy = Some(PathBuf::from("/data/backups/handover-0002-x"));
        for earning in [Earning::OldVersionRuns, Earning::Unknown] {
            failure.earning = earning;
            let text = failure.message();
            assert!(text.contains("/data/backups/handover-0002-x"), "{text}");
            assert!(text.contains("later changes may be missing"), "{text}");
            assert!(!text.contains("into an empty folder"), "{text}");
        }
    }

    #[test]
    fn an_old_version_that_came_back_does_not_still_run() {
        let mut failure = stopped();
        failure.earning = Earning::OldVersionRuns;
        let text = failure.message();
        assert!(text.contains("The old version was opened again"), "{text}");
        assert!(!text.contains("still runs"), "{text}");
    }
}

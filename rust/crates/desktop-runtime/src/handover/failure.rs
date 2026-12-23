//! The one text a user reads when a takeover stops. The window, `--check`, the daemon's log
//! and `takeover.json` all show this.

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
    /// The newest checked copy this takeover may name.
    pub copy: Option<PathBuf>,
}

impl Failure {
    pub fn message(&self) -> String {
        let mut lines = vec![
            match self.phase {
                Phase::BeforeChange => "CashPilot has not changed anything.",
                Phase::Stopping => {
                    "CashPilot could not finish the stop of the old version. Your data is unchanged."
                }
                Phase::OldVersionStopped => {
                    "CashPilot stopped the old version. Your data is unchanged."
                }
                Phase::Updating => {
                    "CashPilot did not finish the update of your data. Nothing is lost."
                }
            }
            .to_owned(),
            match self.earning {
                Earning::OldVersionRuns => "Background earning still runs in the old version.",
                Earning::Off => "Background earning is off.",
                Earning::Unknown => "CashPilot cannot tell whether background earning runs.",
            }
            .to_owned(),
            format!("Why: {}.", trimmed(&self.cause)),
        ];
        let next = trimmed(&self.next);
        if !next.is_empty() {
            lines.push(format!("What to do: {next}."));
        }
        lines.push(
            if self.daemon_retries {
                "CashPilot also tries again by itself in the background."
            } else {
                "CashPilot tries again the next time you open it."
            }
            .to_owned(),
        );
        if let Some(copy) = &self.copy {
            lines.push(format!(
                "A checked copy of your data, made before this update, is in {}. To use it, quit CashPilot and copy the files from there into an empty folder, but leave out manifest.json, helper-version and data/takeover.json. Saved passwords open only on this computer account.",
                copy.display()
            ));
        }
        lines.join("\n")
    }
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
        }
    }

    #[test]
    fn a_copy_that_failed_after_the_stop_says_all_the_user_needs() {
        assert_eq!(
            stopped().message(),
            "CashPilot stopped the old version. Your data is unchanged.\n\
             Background earning is off.\n\
             Why: cannot write /data/backups (disk full), 12 MB are missing.\n\
             What to do: free 12 MB on this disk.\n\
             CashPilot tries again the next time you open it."
        );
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
    }
}

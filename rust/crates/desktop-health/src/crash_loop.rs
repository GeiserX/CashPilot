//! A container that Docker starts again and again, and what kind of error its run printed last.
//!
//! Ported from Go `internal/health/{collect.go, producer.go}` and `internal/runtime/run_facts.go`.
//! One word of the state does not say it: a container whose program ends at once is "running" for
//! a second per restart.

use crate::producer::{CONTAINER_RESTARTING, CONTAINER_RUNNING};
use crate::windowed::Deployed;
use regex::Regex;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

/// How long a restarted container must stay up before it counts as recovered. A start up to this
/// far in the future counts as young too: the clock of Docker (a Linux VM on macOS and Windows) can
/// run a little ahead of this one.
pub const CRASH_LOOP_WINDOW: Duration = Duration::from_secs(2 * 60);

/// How many restarts make a loop out of a young run: one is a hiccup.
pub const MIN_LOOP_RESTARTS: i64 = 2;

/// How much of the log of one run is searched for its last error: a Go panic prints its message
/// above a trace of a few dozen lines.
pub const LAST_ERROR_LINES: usize = 200;

/// What Docker says right now about the first copy of a service. One read, never a history.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunFacts {
    pub slug: String,
    pub container_id: String,
    /// Docker's word: "running", "restarting", "exited" and so on. Podman's API never says
    /// "restarting".
    pub status: String,
    /// How often the restart policy started it again. A start by hand sets it back to 0. Zero for a
    /// container that is not up, which is not inspected.
    pub restart_count: i64,
    /// When its current run (while restarting: its last one) began, and when its last run ended.
    pub started_at: Option<SystemTime>,
    pub finished_at: Option<SystemTime>,
    /// Taken right before the container was read.
    pub read_at: Option<SystemTime>,
}

/// Whether `a` and `b` name one container: equal, or one the short form of the other.
pub fn same_container(a: &str, b: &str) -> bool {
    if a.len() < 12 || b.len() < 12 {
        return !a.is_empty() && a == b;
    }
    a.starts_with(b) || b.starts_with(a)
}

impl Deployed {
    /// What Docker says, when it is about the container that the row names.
    pub fn current(&self) -> Option<&RunFacts> {
        self.run
            .as_ref()
            .filter(|run| same_container(&run.container_id, &self.container_id))
    }
}

/// Whether Docker keeps starting the container of `dep` again. Nothing is counted here: Docker
/// and Podman both tell the number of restarts and the start of the run.
pub fn looping(dep: &Deployed, now: SystemTime) -> bool {
    let Some(run) = dep.current() else {
        return false;
    };
    if run.restart_count < MIN_LOOP_RESTARTS {
        return false;
    }
    match run.status.as_str() {
        CONTAINER_RESTARTING => true,
        CONTAINER_RUNNING => run.started_at.is_some_and(|at| {
            let apart = now.duration_since(at).unwrap_or_else(|e| e.duration());
            apart < CRASH_LOOP_WINDOW
        }),
        _ => false,
    }
}

/// The one run whose log may explain a loop: while restarting the run that just ended, else the
/// current one so far. The run before a running one cannot be told from older ones, whose fault may
/// be repaired long ago, so it is never read.
pub(crate) fn run_window(run: &RunFacts, now: SystemTime) -> Option<(SystemTime, SystemTime)> {
    let since = run.started_at?;
    let until = match run.status.as_str() {
        CONTAINER_RESTARTING => run.finished_at?,
        CONTAINER_RUNNING => run.read_at.unwrap_or(now),
        _ => return None,
    };
    (until >= since).then_some((since, until))
}

/// The kind of the error that a run printed last. Each has two written explanations. The words of
/// the run are never shown: they are another program's, and can hold a token, a password or the
/// recovery phrase of a wallet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCause {
    /// The provider refused the sign-in.
    Login,
    /// The provider refuses sign-ins for now, after too many.
    RateLimited,
    /// It could not reach the servers of the provider.
    Network,
    /// An error that none of the above describes.
    Other,
}

impl ExitCause {
    /// The text that explains it. An error of a run that goes on (`ended` is false) caused no exit,
    /// so it is only told as something the run printed.
    pub fn explanation(self, ended: bool) -> &'static str {
        match (self, ended) {
            (Self::Login, true) => "go.health.exit.login",
            (Self::RateLimited, true) => "go.health.exit.rateLimited",
            (Self::Network, true) => "go.health.exit.network",
            (Self::Other, true) => "go.health.exit.other",
            (Self::Login, false) => "go.health.running.login",
            (Self::RateLimited, false) => "go.health.running.rateLimited",
            (Self::Network, false) => "go.health.running.network",
            (Self::Other, false) => "go.health.running.other",
        }
    }
}

/// A line of a program that gives up. The colon or space keeps the name of a file (`errors.go`) and
/// of a method (`.Error(...)`) out.
static ERROR_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|[^a-z])(panic|fatal|error|err|failed|failure|invalid|denied|refused|unauthori[sz]ed|forbidden)([:\s]|$)")
        .expect("valid pattern")
});

/// Tried in this order: the text of a rate limit also speaks of sign-ins.
static CAUSES: LazyLock<[(ExitCause, Regex); 3]> = LazyLock::new(|| {
    let re = |s| Regex::new(s).expect("valid pattern");
    [
        (
            ExitCause::RateLimited,
            re(
                r"(?i)(^|[^0-9])429([^0-9]|$)|too many (requests|attempts|recent|login|sign)|rate.?limit",
            ),
        ),
        (
            ExitCause::Login,
            re(
                r"(?i)(invalid|wrong|incorrect|bad) (user|username|e-?mail|password|credentials?|login)|(authentication|auth|login|sign-?in) (failed|refused|rejected)|unauthori[sz]ed|(^|[^0-9])401([^0-9]|$)|invalid_grant",
            ),
        ),
        (
            ExitCause::Network,
            re(
                r"(?i)no such host|connection refused|network is unreachable|i/o timeout|dial tcp|tls handshake|timed out",
            ),
        ),
    ]
});

/// The kind of the last error line of a run. Indented lines are a stack trace.
pub fn classify_exit(logs: &str) -> Option<ExitCause> {
    let line = logs
        .split('\n')
        .rev()
        .map(|line| line.trim_end_matches(['\r', ' ']))
        .find(|line| !line.starts_with([' ', '\t']) && ERROR_LINE.is_match(line))?;
    let known = CAUSES.iter().find(|(_, re)| re.is_match(line));
    Some(known.map_or(ExitCause::Other, |(cause, _)| *cause))
}

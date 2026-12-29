//! Producer health verdict assessment (D10).
//!
//! Ported line-for-line from Go `internal/health/producer.go:42-291`.

use crate::crash_loop::ExitCause;
use cashpilot_desktop_app::i18n;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Runtime kind for natively supervised processes (`internal/health/collect.go:34`).
pub const NATIVE_RUNTIME: &str = "native";

/// Container states reported by Docker/Podman (`internal/health/producer.go:75-78`).
pub const CONTAINER_RUNNING: &str = "running";
pub const CONTAINER_RESTARTING: &str = "restarting";

/// Maximum bytes of tail logs scanned per service (`internal/health/producer.go:84`).
pub const MAX_LOG_CHARS: usize = 200_000;

/// Maximum bytes of last-run logs scanned for a provider refusal (`internal/health/producer.go:171`).
pub const REFUSAL_CHARS: usize = 4096;

/// Catalog state string for an account-disabled signal (`internal/catalog`).
pub const SIGNAL_ACCOUNT_DISABLED: &str = "account_disabled";

/// Producer verdict (`internal/health/producer.go:44-59`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum State {
    #[serde(rename = "not-checked")]
    NotChecked,
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "failing")]
    Failing,
    #[serde(rename = "account_disabled")]
    AccountDisabled,
}

impl State {
    /// Worst-last severity rank (`internal/health/producer.go:65`).
    pub fn rank(self) -> u8 {
        match self {
            Self::NotChecked => 0,
            Self::Idle => 1,
            Self::Failing => 2,
            Self::AccountDisabled => 3,
        }
    }

    /// True when the verdict is a positive finding that the service is not earning
    /// (`internal/health/producer.go:70-72`).
    pub fn not_earning(self) -> bool {
        matches!(self, Self::Idle | Self::Failing | Self::AccountDisabled)
    }
}

/// One health signal declared in a service's catalog entry (`docker.health_signals`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HealthSignal {
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub means: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub window_hours: f64,
    #[serde(default)]
    pub min_matches: usize,
    #[serde(default)]
    pub unless: String,
    #[serde(default)]
    pub restart: bool,
}

impl HealthSignal {
    /// Parse `docker.health_signals` from a catalog JSON/YAML object.
    pub fn list_from_catalog_docker(docker_val: &Value) -> Vec<Self> {
        let Some(arr) = docker_val.get("health_signals").and_then(Value::as_array) else {
            return Vec::new();
        };
        arr.iter()
            .filter_map(|item| serde_json::from_value::<Self>(item.clone()).ok())
            .collect()
    }

    pub fn is_windowed(&self) -> bool {
        self.window_hours > 0.0
    }

    pub fn is_refusal(&self) -> bool {
        self.state == SIGNAL_ACCOUNT_DISABLED
    }
}

/// Producer verdict report for one service (`internal/health/producer.go:89-93`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub slug: String,
    pub state: State,
    pub reasons: Vec<String>,
    /// Docker keeps starting its first copy again, so that "Needs attention" lists the loop from
    /// this same answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub looping: bool,
}

/// One declared signal matched in logs (`internal/health/producer.go:127-131`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub pattern: String,
    pub means: String,
    pub state: State,
}

/// Inputs to [`assess`] (`internal/health/producer.go:96-124`).
#[derive(Debug, Clone, Default)]
pub struct Input {
    pub slug: String,
    pub container_state: String,
    pub native: bool,
    pub signals: Vec<HealthSignal>,
    pub logs: String,
    pub logs_read: bool,
    pub window_hits: Vec<Hit>,
    pub refusal: String,
    /// `container_state` is what Docker says now about the container of the row, not the older
    /// word of the row.
    pub run_known: bool,
    /// Docker keeps starting the container again ([`crate::crash_loop::looping`]).
    pub looping: bool,
    /// What kind of error the run printed last. Never the line itself.
    pub last_exit: Option<ExitCause>,
    /// That run has ended, so its error is why it stopped.
    pub last_run_ended: bool,
}

fn tail_slice(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// Collapse runs of whitespace/newlines to single spaces (`internal/health/producer.go:220`).
pub fn collapse_space(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// User-facing signal explanation with default fallback (`internal/health/producer.go:211-216`).
pub fn means_or_default(means: &str, locale: &str) -> String {
    let collapsed = collapse_space(means);
    if !collapsed.is_empty() {
        return collapsed;
    }
    i18n::t(locale, "go.health.matchedDefault", &[])
}

/// Map catalog signal state word onto a [`State`] (`internal/health/producer.go:227-232`).
pub fn signal_state(state: &str) -> State {
    if state.trim().eq_ignore_ascii_case("idle") {
        State::Idle
    } else {
        State::Failing
    }
}

/// Whether any signal in `signals` is an `account_disabled` refusal signal
/// (`internal/health/producer.go:177-184`).
pub fn declares_refusal(signals: &[HealthSignal]) -> bool {
    signals.iter().any(HealthSignal::is_refusal)
}

/// Match tail log signals case-insensitively, skipping windowed and refusal signals
/// (`internal/health/producer.go:136-167`).
pub fn match_signals(logs: &str, signals: &[HealthSignal], locale: &str) -> Vec<Hit> {
    if logs.is_empty() || signals.is_empty() {
        return Vec::new();
    }
    let haystack = tail_slice(logs, MAX_LOG_CHARS);
    let mut hits = Vec::new();
    for signal in signals {
        if signal.pattern.is_empty() || signal.is_windowed() || signal.is_refusal() {
            continue;
        }
        let Ok(re) = Regex::new(&format!("(?i){}", signal.pattern)) else {
            continue;
        };
        if !re.is_match(haystack) {
            continue;
        }
        hits.push(Hit {
            pattern: signal.pattern.clone(),
            means: means_or_default(&signal.means, locale),
            state: signal_state(&signal.state),
        });
    }
    hits
}

/// Match the first `account_disabled` refusal signal at the end of a finished run's log
/// (`internal/health/producer.go:189-206`).
pub fn match_refusal(logs: &str, signals: &[HealthSignal], locale: &str) -> String {
    if logs.is_empty() {
        return String::new();
    }
    let haystack = tail_slice(logs, REFUSAL_CHARS);
    for s in signals {
        if !s.is_refusal() || s.pattern.is_empty() {
            continue;
        }
        if let Ok(re) = Regex::new(&format!("(?i){}", s.pattern))
            && re.is_match(haystack)
        {
            return means_or_default(&s.means, locale);
        }
    }
    String::new()
}

/// Combine all available signals into one verdict (`internal/health/producer.go:235-287`).
pub fn assess(input: &Input, locale: &str) -> Report {
    if !input.refusal.is_empty() {
        return Report {
            slug: input.slug.clone(),
            state: State::AccountDisabled,
            reasons: vec![input.refusal.clone()],
            looping: input.looping,
        };
    }
    if input.container_state.is_empty() {
        return Report {
            slug: input.slug.clone(),
            state: State::NotChecked,
            reasons: vec![i18n::t(locale, "go.health.stateUnknown", &[])],
            looping: false,
        };
    }
    if input.container_state != CONTAINER_RUNNING && input.container_state != CONTAINER_RESTARTING {
        return Report {
            slug: input.slug.clone(),
            state: State::NotChecked,
            reasons: vec![i18n::t(locale, "go.health.notRunning", &[])],
            looping: false,
        };
    }

    let mut state = State::NotChecked;
    let mut reasons = Vec::new();
    let mut add = |s: State, reason: String| {
        if s.rank() > state.rank() {
            state = s;
        }
        reasons.push(reason);
    };

    // Without an answer of Docker the word of the row is the only one there is.
    if input.looping || (!input.run_known && input.container_state == CONTAINER_RESTARTING) {
        add(State::Failing, i18n::t(locale, "go.health.restarting", &[]));
        if input.looping
            && let Some(cause) = input.last_exit
        {
            let key = cause.explanation(input.last_run_ended);
            add(State::Failing, i18n::t(locale, key, &[]));
        }
    }

    if input.native {
        add(State::NotChecked, i18n::t(locale, "go.health.native", &[]));
    } else if input.signals.is_empty() {
        add(
            State::NotChecked,
            i18n::t(locale, "go.health.noSignals", &[]),
        );
    } else if !input.logs_read {
        add(
            State::NotChecked,
            i18n::t(locale, "go.health.logsUnread", &[]),
        );
        for hit in &input.window_hits {
            add(hit.state, hit.means.clone());
        }
    } else {
        let mut hits = match_signals(&input.logs, &input.signals, locale);
        hits.extend(input.window_hits.iter().cloned());
        if hits.is_empty() {
            add(State::NotChecked, i18n::t(locale, "go.health.noHits", &[]));
        } else {
            for hit in hits {
                add(hit.state, hit.means);
            }
        }
    }

    Report {
        slug: input.slug.clone(),
        state,
        reasons,
        looping: input.looping,
    }
}

//! Desktop health producer (D10) and native runtime event recording (D11).
//!
//! Ported from Go `health_producer.go`, `internal/health/*`, `internal/runtime/native.go`
//! (`SetEventRecorder`), and `internal/store/store.go` (`RecordEvent`, `HealthScores`).
//! Reuses `cashpilot_reading_health::HealthCounts`.

#![deny(unsafe_code)]

pub mod crash_loop;
pub mod docker;
pub mod events;
pub mod producer;
pub mod windowed;

pub use crash_loop::{
    CRASH_LOOP_WINDOW, ExitCause, LAST_ERROR_LINES, MIN_LOOP_RESTARTS, RunFacts, classify_exit,
    looping, same_container,
};
pub use docker::{
    CatalogServiceLookup, DirectCopy, DockerHealthAdapter, FailClosedRestartPolicy,
    MAX_FILTER_LINE, MAX_LAST_RUN_LOG_BYTES, REFUSED_RUN_PROVEN_AFTER, RestartPolicy,
    proxied_container_name, tunnel_container_name,
};

pub use events::{
    AppEventRecorder, DETAIL_NATIVE_RESPAWN, DesktopHealthScore, EVENT_HEALTH_DOWN,
    EVENT_HEALTH_UP, EVENT_PROCESS_ERROR, EVENT_RESTART_ERROR, EVENT_RESTARTED, EventRecorder,
    ExitOutcome, NativeEventEmitter, RuntimeEvent, desktop_score_from_counts, exit_detail,
    exit_detail_outcome, health_scores, list_runtime_events, record_runtime_event,
};
pub use producer::{
    CONTAINER_RESTARTING, CONTAINER_RUNNING, HealthSignal, Hit, Input, MAX_LOG_CHARS,
    NATIVE_RUNTIME, REFUSAL_CHARS, Report, SIGNAL_ACCOUNT_DISABLED, State, assess, collapse_space,
    declares_refusal, match_refusal, match_signals, means_or_default, signal_state,
};
pub use windowed::{
    CopyRestarter, CopyTarget, CopyWindowReader, Deployed, LOG_LINES, LOG_TIMEOUT, LogReader,
    ProxiedCopyStatus, REFUSAL_LINES, RESTART_EVERY, RESTART_TIMEOUT, RestartError, Restarted,
    Restarter, RunLogReader, RunWindowReader, RuntimeLogAdapter, ServiceLookup, WINDOW_EVERY,
    WINDOW_TIMEOUT, WindowCache, WindowReader, check_copies, collect, fill_vars, fill_vars_with,
    is_up, lan_address, may_be_refused, other_copies, remote_docker, remote_docker_context,
    tunnel_name, window_filter, windowed_hit,
};

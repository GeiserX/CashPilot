//! Desktop usage diagnostics (B19i rows D02–D03).
//!
//! Ported from Go `usage_sampler.go`, `internal/usage/usage.go`, and `internal/store/usage.go`.

#![deny(unsafe_code)]

pub mod docker;
pub mod sampler;
pub mod store;
pub mod usage;

pub use docker::{docker_proxied_units_reader, read_proxied_units};
pub use sampler::{
    ExtraUnitsReader, StallHook, USAGE_SAMPLE_INTERVAL, UsageSampler, get_usage, get_usage_at,
    keep_usage, read_containers, sample_usage_once, sample_usage_once_with_clock,
};
pub use store::{
    BASELINE_RETENTION_SECS, USAGE_RETENTION_SECS, UsageBaseline, UsageHour, purge_usage,
    record_usage, usage_hours,
};
pub use usage::{
    MAX_BASELINE_AGE, UsageContainer, UsageView, build, counter_delta, fold, since, step,
};

//! Desktop activity diagnostics (B19i rows D04–D09).
//!
//! Ported from Go `activity_app.go`, `activity_sampler.go`, `internal/activity/*`,
//! and `internal/store/activity.go`. Reuses `cashpilot_activity_api::Period`.

#![deny(unsafe_code)]

pub mod docker;
pub mod ipgeo;
pub mod probe;
pub mod service;
pub mod store;

pub use docker::DockerActivityEngine;

pub use ipgeo::{
    AsRow, ERR_DOWNLOAD_BUSY, Geo, IPGEO_FILE_NAME, IPGEO_LOCK_NAME, IPGEO_MAX_AGE, IPGEO_MAX_BAD,
    IPGEO_MAX_DOWN, IPGEO_MAX_LINE, IPGEO_MAX_ROWS, IPGEO_MAX_TABLE, IPGEO_MIN_ROWS, IPGEO_TIMEOUT,
    IPGEO_URL, IpGeo, IpGeoStatus, ip_key,
};
#[cfg(any(test, feature = "fakes"))]
pub use probe::FakeActivityEngine;
pub use probe::{
    ActivityEngine, ActivityRunner, CLASSES, Deltas, Dest, Finding, Group, HELPER_IMAGE,
    InspectedContainer, LAN_ALERT_CLASSES, LAN_COOLDOWN_HOURS, MAIL_COOLDOWN_HOURS, MAIL_PORTS,
    MAX_DELTA_SECONDS, MAX_DESTINATIONS, MAX_IN, MAX_OUT, MAX_PARALLEL, MAX_SAMPLES,
    NetworkAttachment, NetworkContext, NetworkInfo, PLAIN_BINARIES, PLAIN_RUNTIMES, PROBE_GAP,
    PROBE_KIND, PROBE_LABEL, PROBE_PREFIX, PROBE_SNAPSHOTS, PROBE_TIMEOUT, PROCNET_SCRIPT,
    ProbeContainerConfig, ProbeError, ProbeRef, ProbeResult, ProbeSpec, ROUND_BUDGET,
    ROUND_TIMEOUT, RuntimeSpec, SPIKE_BYTES_FLOOR, SPIKE_COOLDOWN_HOURS, SPIKE_MIN_HOURS,
    SPIKE_OPENS_FLOOR, SPIKE_RATIO, Sample, UnavailableActivityEngine, WINDOW_SECONDS,
    WORKER_LABEL, Window, alert_findings, base_sample, build_context, build_sample, fit,
    joinable_runtimes, normal_ip, parse_probe, plan, probe_config, probe_name, should_sweep, spike,
    window_end,
};
pub use service::{
    ActivityDetail, ActivityRound, ActivityRow, ActivitySamplerHandle, ActivityService,
    ActivityTop, ActivityView, activity_worker_id, build_activity_rows, clamp_activity_days, tops,
};
pub use store::{
    ACTIVITY_RAW_SECONDS, ACTIVITY_RETENTION_SECS, ActivityAlert, ActivityDest, ActivityDim,
    ActivityPoint, ActivityRawRow, ActivitySample, activity_alerts, activity_dims, activity_hour,
    activity_latest, activity_opens_hourly, activity_raw, activity_series, delete_activity,
    purge_activity, raise_activity_alert, record_activity,
};

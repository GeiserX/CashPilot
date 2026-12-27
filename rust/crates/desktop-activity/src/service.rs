//! Activity bindings (D04–D08) and background sampler (D09).
//!
//! Ported line-for-line from Go `activity_app.go:16-321` and `activity_sampler.go:26-398`.

use crate::ipgeo::{IPGEO_URL, IpGeo, IpGeoStatus};
use crate::probe::{
    ActivityEngine, ActivityRunner, Deltas, Finding, LAN_COOLDOWN_HOURS, MAIL_COOLDOWN_HOURS,
    SPIKE_BYTES_FLOOR, SPIKE_COOLDOWN_HOURS, SPIKE_OPENS_FLOOR, Sample, WINDOW_SECONDS, Window,
    alert_findings, fit, spike,
};
use crate::store::{
    ACTIVITY_RAW_SECONDS, ActivityAlert, ActivityDest, ActivityDim, ActivityPoint, ActivityRawRow,
    ActivitySample, activity_alerts, activity_dims, activity_latest, activity_opens_hourly,
    activity_raw, activity_series, delete_activity, purge_activity, raise_activity_alert,
    record_activity,
};
use cashpilot_activity_api::Period;
use cashpilot_desktop_app::{DesktopApp, ERR_SETTINGS_LOCKED, device_hostname, i18n};
use cashpilot_desktop_runtime::config::{load_config, update_config};
use cashpilot_desktop_usage::usage_hours;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

/// How long a change of the switch waits for another program that saves the settings.
const SETTINGS_WAIT: Duration = Duration::from_secs(15);
const SETTINGS_RETRY: Duration = Duration::from_millis(25);

/// One value of a dimension and how often it was seen (`activity_app.go:17-20`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityTop {
    pub value: String,
    pub sightings: i64,
}

/// Summary of the most recent sampling round (`activity_sampler.go:87-91`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRound {
    pub at: i64,
    pub worker_status: String,
    pub leftover_probes: Vec<String>,
}

/// One container on the Activity page (`activity_app.go:24-46`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRow {
    pub container: String,
    pub status: String,
    pub reason: String,
    pub members: Vec<String>,
    pub network_mode: String,
    pub listen_ports: Vec<i32>,
    pub last_window: i64,
    pub est_max: Option<i64>,
    pub remotes_total: Option<i64>,
    pub truncated: bool,
    pub opens_last: Option<i64>,
    pub attempt_fails_last: Option<i64>,
    pub series: Vec<ActivityPoint>,
    pub top_ports: Vec<ActivityTop>,
    pub top_asn: Vec<ActivityTop>,
    pub top_cc: Vec<ActivityTop>,
    pub classes: BTreeMap<String, i64>,
    pub dirs: BTreeMap<String, i64>,
    pub alerts: usize,
}

/// Whole Activity page view (`activity_app.go:49-59`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityView {
    pub enabled: bool,
    pub days: i32,
    pub raw_hours: i64,
    pub last_window: i64,
    pub round: ActivityRound,
    pub networks: IpGeoStatus,
    pub networks_enabled: bool,
    pub containers: Vec<ActivityRow>,
    pub alerts: Vec<ActivityAlert>,
}

/// One container's expanded Activity view (`activity_app.go:63-71`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityDetail {
    pub container: String,
    pub ports: Vec<ActivityTop>,
    pub asn: Vec<ActivityTop>,
    pub cc: Vec<ActivityTop>,
    pub classes: Vec<ActivityTop>,
    pub raw: Vec<ActivityRawRow>,
    pub raw_hours: i64,
}

/// Clamp requested days to 1, 7 or 30 using `cashpilot_activity_api::Period`
/// (`activity_app.go:73-82`).
pub fn clamp_activity_days(days: i32) -> (Period, i32) {
    if days <= 1 {
        (Period::Day, 1)
    } else if days >= 30 {
        (Period::Month, 30)
    } else {
        (Period::Week, 7)
    }
}

/// Top values for `(container, dim)` ordered by descending sightings then ascending value
/// (`activity_app.go:84-104`).
pub fn tops(dims: &[ActivityDim], container: &str, dim: &str, limit: usize) -> Vec<ActivityTop> {
    let mut out: Vec<ActivityTop> = dims
        .iter()
        .filter(|d| d.container == container && d.dim == dim)
        .map(|d| ActivityTop {
            value: d.value.clone(),
            sightings: d.sightings,
        })
        .collect();
    out.sort_by(|a, b| {
        b.sightings
            .cmp(&a.sightings)
            .then_with(|| a.value.cmp(&b.value))
    });
    if limit > 0 && out.len() > limit {
        out.truncate(limit);
    }
    out
}

/// Build `ActivityRow`s from store queries (`activity_app.go:108-139`).
pub fn build_activity_rows(
    latest: &[ActivitySample],
    series: &[ActivityPoint],
    dims: &[ActivityDim],
    alerts: &[ActivityAlert],
) -> Vec<ActivityRow> {
    let mut out = Vec::with_capacity(latest.len());
    for l in latest {
        let mut row = ActivityRow {
            container: l.container.clone(),
            status: l.status.clone(),
            reason: l.reason.clone(),
            members: l.members.clone(),
            network_mode: l.network_mode.clone(),
            listen_ports: l.listen_ports.clone(),
            last_window: l.window_end,
            est_max: l.est_max,
            remotes_total: l.remotes_total,
            truncated: l.truncated,
            opens_last: l.opens,
            attempt_fails_last: l.attempt_fails,
            series: series
                .iter()
                .filter(|p| p.container == l.container)
                .cloned()
                .collect(),
            top_ports: tops(dims, &l.container, "port", 5),
            top_asn: tops(dims, &l.container, "asn", 5),
            top_cc: tops(dims, &l.container, "cc", 5),
            classes: BTreeMap::new(),
            dirs: BTreeMap::new(),
            alerts: 0,
        };
        for t in tops(dims, &l.container, "oclass", 0) {
            row.classes.insert(t.value, t.sightings);
        }
        for t in tops(dims, &l.container, "dir", 0) {
            row.dirs.insert(t.value, t.sightings);
        }
        for a in alerts {
            if a.subject.split(':').next() == Some(l.container.as_str()) {
                row.alerts += 1;
            }
        }
        out.push(row);
    }
    out
}

/// Compute this Desktop install's helper worker label (`activity_sampler.go:95-103`).
pub fn activity_worker_id(hostname: &str, data_dir: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(hostname.as_bytes());
    hasher.update(b"\0");
    hasher.update(data_dir.as_bytes());
    let sum = hasher.finalize();
    format!("desktop-{}", hex::encode(&sum[..6]))
}

#[derive(Default)]
struct RoundMeta {
    last: ActivityRound,
    last_purge: i64,
    /// The hour in which a round looked for spikes and old networks. The start only deletes.
    last_check: i64,
}

#[derive(Default)]
struct WriteGate {
    generation: u64,
    delete_pending: bool,
}

/// Stateful controller for Activity bindings (D04–D08) and the 5-minute sampler (D09).
pub struct ActivityService {
    app: Arc<DesktopApp>,
    /// The folder of `config.json`.
    app_dir: PathBuf,
    /// The folder of the network table and the database. It is also a part of the worker label, so
    /// a helper that an earlier version left here is ours.
    data_dir: PathBuf,
    engine: Arc<dyn ActivityEngine>,
    deltas: Arc<Deltas>,
    geo: Arc<IpGeo>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    meta: Mutex<RoundMeta>,
    write_gate: Mutex<WriteGate>,
    /// Last Activity setting read cleanly from config.json (Go keeps it in memory, `config.go:339-351`).
    activity_last: AtomicBool,
}

impl ActivityService {
    pub fn new(
        app: Arc<DesktopApp>,
        app_dir: impl Into<PathBuf>,
        engine: Arc<dyn ActivityEngine>,
    ) -> Self {
        Self::with_geo_url(app, app_dir, engine, IPGEO_URL)
    }

    /// Construct an [`ActivityService`] wired to a live [`cashpilot_docker_engine::DockerEngine`].
    pub fn with_docker(
        app: Arc<DesktopApp>,
        app_dir: impl Into<PathBuf>,
        docker: Arc<cashpilot_docker_engine::DockerEngine>,
    ) -> Self {
        Self::new(
            app,
            app_dir,
            Arc::new(crate::docker::DockerActivityEngine::new(docker)),
        )
    }

    pub fn with_geo_url(
        app: Arc<DesktopApp>,
        app_dir: impl Into<PathBuf>,
        engine: Arc<dyn ActivityEngine>,
        geo_url: impl Into<String>,
    ) -> Self {
        let app_dir = app_dir.into();
        let data_dir = app_dir.join("data");
        let geo = Arc::new(IpGeo::new(&data_dir, geo_url));
        let on = app.live_config().is_ok_and(|c| c.activity_enabled);
        Self {
            app,
            app_dir,
            data_dir,
            engine,
            deltas: Arc::new(Deltas::new()),
            geo,
            clock: Arc::new(Self::now_unix),
            meta: Mutex::new(RoundMeta::default()),
            write_gate: Mutex::new(WriteGate::default()),
            activity_last: AtomicBool::new(on),
        }
    }

    /// Override the wall clock (for tests verifying post-round timestamps, `activity_sampler.go:209-210`).
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    pub fn geo(&self) -> &Arc<IpGeo> {
        &self.geo
    }

    pub fn worker_id(&self) -> String {
        activity_worker_id(&device_hostname(), &self.data_dir.to_string_lossy())
    }

    fn locale(&self) -> String {
        self.app.active_locale().unwrap_or_else(|| "en".to_owned())
    }

    pub fn activity_on(&self) -> bool {
        match load_config(&self.app_dir) {
            Ok((c, true)) => {
                self.activity_last
                    .store(c.activity_enabled, Ordering::SeqCst);
                c.activity_enabled
            }
            // A missing or unreadable config.json keeps the last setting read, as Go's
            // reload leaves its in-memory config as it was (`config.go:400-404`, `442-453`).
            _ => self.activity_last.load(Ordering::SeqCst),
        }
    }

    /// Another program can keep the settings locked. This tries again for [`SETTINGS_WAIT`], or
    /// until the app ends.
    fn save_switch(&self, on: bool) -> Result<(), String> {
        let lock = |f: &File| match f.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(e)) => Err(format!("failed to lock config.json.lock: {e}")),
        };
        let cancel = self.app.cancellation_token();
        let until = Instant::now() + SETTINGS_WAIT;
        loop {
            let saved = update_config(&self.app_dir, &lock, |cfg, _| {
                cfg.activity_enabled = on;
                true
            })?;
            if saved.is_some() {
                self.activity_last.store(on, Ordering::SeqCst);
                return Ok(());
            }
            if cancel.is_cancelled() || Instant::now() >= until {
                return Err(ERR_SETTINGS_LOCKED.to_owned());
            }
            std::thread::sleep(SETTINGS_RETRY);
        }
    }

    fn now_unix() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    /// D04: `GetActivity` (`activity_app.go:142-185`).
    pub fn get_activity(&self, days: i32) -> Result<ActivityView, String> {
        self.get_activity_at(days, Self::now_unix())
    }

    pub fn get_activity_at(&self, days: i32, now_unix: i64) -> Result<ActivityView, String> {
        self.app.ready()?;
        let (_period, days) = clamp_activity_days(days);
        let since = now_unix - i64::from(days) * 86_400;
        let (latest, series, dims, alerts) = self
            .app
            .with_store(|store| {
                let latest = activity_latest(store, since)?;
                let series = activity_series(store, since, days > 1, "")?;
                let dims = activity_dims(store, since / 3600 * 3600, "")?;
                let alerts = activity_alerts(store, since)?;
                Ok::<_, cashpilot_store_desktop::Error>((latest, series, dims, alerts))
            })?
            .map_err(|e| e.to_string())?;

        let last_window = latest.iter().map(|l| l.window_end).max().unwrap_or(0);
        let round = self.meta.lock().map(|m| m.last.clone()).unwrap_or_default();

        Ok(ActivityView {
            enabled: self.activity_on(),
            days,
            raw_hours: ACTIVITY_RAW_SECONDS / 3600,
            last_window,
            round,
            networks: self.geo.status(),
            // Go sets this true (`activity_app.go:167`) because its download URL is a
            // constant; here the URL is configurable, so an empty one reports off.
            networks_enabled: !self.geo.url.is_empty(),
            containers: build_activity_rows(&latest, &series, &dims, &alerts),
            alerts,
        })
    }

    /// D05: `GetActivityDetail` (`activity_app.go:188-213`).
    pub fn get_activity_detail(
        &self,
        container: &str,
        days: i32,
    ) -> Result<ActivityDetail, String> {
        self.get_activity_detail_at(container, days, Self::now_unix())
    }

    pub fn get_activity_detail_at(
        &self,
        container: &str,
        days: i32,
        now_unix: i64,
    ) -> Result<ActivityDetail, String> {
        self.app.ready()?;
        let (_period, days) = clamp_activity_days(days);
        let since_hour = (now_unix - i64::from(days) * 86_400) / 3600 * 3600;
        let (dims, mut raw) = self
            .app
            .with_store(|store| {
                let dims = activity_dims(store, since_hour, container)?;
                let raw = activity_raw(store, container, now_unix)?;
                Ok::<_, cashpilot_store_desktop::Error>((dims, raw))
            })?
            .map_err(|e| e.to_string())?;

        if !self.activity_on() {
            raw.clear();
        }
        Ok(ActivityDetail {
            container: container.to_owned(),
            ports: tops(&dims, container, "port", 15),
            asn: tops(&dims, container, "asn", 15),
            cc: tops(&dims, container, "cc", 15),
            classes: tops(&dims, container, "class", 15),
            raw,
            raw_hours: ACTIVITY_RAW_SECONDS / 3600,
        })
    }

    fn delete_activity_rows(&self, all: bool) -> Result<(), String> {
        let busy = self
            .app
            .with_store_mut(|store| delete_activity(store, all))?
            .map_err(|e| e.to_string())?;
        if busy {
            let msg = i18n::t(&self.locale(), "go.app.activity.busy", &[]);
            self.app.emit_notice("activity", &msg);
        }
        Ok(())
    }

    /// D06: `SetActivityEnabled` (`activity_app.go:218-270`).
    ///
    /// It can wait for the settings and the disk, so not on an async worker.
    pub async fn set_activity_enabled(&self, on: bool) -> Result<ActivityView, String> {
        self.app.ready()?;
        let told = |error: String| {
            let key = "go.app.activity.deleteFailed";
            i18n::t(&self.locale(), key, &[("error", &error)])
        };
        let mut not_deleted = None;
        let was;
        {
            let mut gate = self.write_gate.lock().map_err(|_| "lock poisoned")?;
            was = self.activity_on();
            if !on || !was {
                gate.generation = gate.generation.wrapping_add(1);
            }
            if on {
                // An earlier switch-off can still owe its delete, and after a restart nothing says
                // so. What it left would be on the page again, so it stays off until that is gone.
                if !was {
                    self.delete_activity_rows(false).map_err(told)?;
                }
                self.save_switch(true)?;
                gate.delete_pending = false;
            } else {
                self.save_switch(false)?;
                // While it stays off, each round and the next start try a failed delete again.
                let failed = self.delete_activity_rows(false).err();
                gate.delete_pending = failed.is_some();
                not_deleted = failed.map(told);
            }
        }

        // The settings that the app holds follow. A look that fails keeps the saved ones as written.
        let _ = self.app.reload_config_off_worker().await;
        if on != was {
            self.deltas.reset();
        }
        if let Some(error) = not_deleted {
            return Err(error);
        }
        if on && !was {
            self.refresh_old_networks();
        }
        self.get_activity(1)
    }

    /// Download the network table when it is missing or old. Nobody waits for it, and the end of
    /// the app ends it.
    fn refresh_old_networks(&self) {
        if !self.geo.needs_refresh() {
            return;
        }
        let (geo, cancel) = (Arc::clone(&self.geo), self.app.cancellation_token());
        tokio::spawn(async move {
            let _ = cancel.run_until_cancelled(geo.download()).await;
        });
    }

    /// D07: `DeleteActivityData` (`activity_app.go:282-290`).
    pub fn delete_activity_data(&self) -> Result<ActivityView, String> {
        self.app.ready()?;
        {
            let mut gate = self.write_gate.lock().map_err(|_| "lock poisoned")?;
            gate.generation = gate.generation.wrapping_add(1);
            self.delete_activity_rows(true)?;
        }
        self.get_activity(1)
    }

    /// D08: `RefreshActivityNetworks` (`activity_app.go:293-305`).
    pub async fn refresh_activity_networks(&self) -> Result<ActivityView, String> {
        self.app.ready()?;
        let cancel = self.app.cancellation_token();
        match cancel.run_until_cancelled(self.geo.download()).await {
            Some(done) => done?,
            None => return Err("app has stopped".to_owned()),
        };
        self.get_activity(1)
    }

    /// Current delete generation (exposed for concurrency tests).
    pub fn activity_gen(&self) -> u64 {
        self.write_gate.lock().map(|g| g.generation).unwrap_or(0)
    }

    /// A switch-off whose delete is not done yet: the next round deletes, while the switch is off.
    pub fn mark_delete_pending(&self) {
        if let Ok(mut gate) = self.write_gate.lock() {
            gate.delete_pending = true;
        }
    }

    fn retry_activity_delete(&self) {
        let Ok(mut gate) = self.write_gate.lock() else {
            return;
        };
        if !gate.delete_pending || self.activity_on() {
            return;
        }
        gate.generation = gate.generation.wrapping_add(1);
        match self.delete_activity_rows(false) {
            Ok(()) => gate.delete_pending = false,
            Err(err) => self.app.emit_error("activity", &err),
        }
    }

    fn native_activity_samples(&self) -> Vec<Sample> {
        let Ok(rows) = self.app.with_store(|store| {
            // Ordered by slug to match Go `store.ListDeployments` (`store.go:637`).
            let mut stmt = store
                .connection()
                .prepare("SELECT name, runtime, status FROM deployments ORDER BY slug")
                .ok()?;
            let iter = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .ok()?;
            Some(iter.filter_map(Result::ok).collect::<Vec<_>>())
        }) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, runtime, status) in rows.unwrap_or_default() {
            if runtime == "native" && status == "running" {
                out.push(Sample {
                    container: name.clone(),
                    members: vec![name],
                    network_mode: "native".to_owned(),
                    status: "native".to_owned(),
                    ..Sample::default()
                });
            }
        }
        out
    }

    fn set_round(&self, r: ActivityRound) {
        if let Ok(mut meta) = self.meta.lock() {
            meta.last = r;
        }
    }

    /// Store one window and raise alerts unless a delete happened since `gen`
    /// (`activity_sampler.go:217-229, 254-303`).
    pub fn store_activity_round(&self, w: &Window, now_unix: i64, generation: u64) {
        let Ok(gate) = self.write_gate.lock() else {
            return;
        };
        if gate.generation != generation {
            return;
        }
        let mut ips = Vec::new();
        for s in &w.samples {
            for d in s.out.iter().chain(s.inbound.iter()) {
                if d.class == "public" {
                    ips.push(d.ip.clone());
                }
            }
        }
        let geo_map = self.geo.lookup(&ips);
        let mut rows = Vec::with_capacity(w.samples.len());
        for s in &w.samples {
            let mut row = ActivitySample {
                container: s.container.clone(),
                window_end: w.window_end,
                status: s.status.clone(),
                reason: s.reason.clone(),
                members: s.members.clone(),
                network_mode: s.network_mode.clone(),
                opens: s.opens,
                passive_opens: s.passive_opens,
                attempt_fails: s.attempt_fails,
                resets: s.resets,
                udp_in: s.udp_in,
                udp_out: s.udp_out,
                est_max: s.est_max,
                syn_sent_max: s.syn_sent_max,
                udp_bound: s.udp_bound,
                listen_ports: s.listen_ports.clone(),
                remotes_total: s.remotes_total,
                truncated: s.truncated,
                dests: Vec::new(),
            };
            for d in &s.out {
                let g = geo_map.get(&d.ip).cloned().unwrap_or_default();
                row.dests.push(ActivityDest {
                    dir: "out".to_owned(),
                    proto: d.proto.clone(),
                    ip: d.ip.clone(),
                    port: d.port,
                    class: d.class.clone(),
                    asn: g.asn,
                    cc: g.cc,
                    seen: d.seen,
                });
            }
            for d in &s.inbound {
                let g = geo_map.get(&d.ip).cloned().unwrap_or_default();
                row.dests.push(ActivityDest {
                    dir: "in".to_owned(),
                    proto: "tcp".to_owned(),
                    ip: d.ip.clone(),
                    port: d.port,
                    class: d.class.clone(),
                    asn: g.asn,
                    cc: g.cc,
                    seen: d.seen,
                });
            }
            rows.push(row);
        }

        let written = match self.app.with_store_mut(|store| {
            record_activity(
                store,
                w.window_end,
                &rows,
                now_unix,
                Some(|| self.activity_on()),
            )
        }) {
            Ok(Ok(n)) => n,
            Ok(Err(err)) => {
                self.app.emit_error("activity", &err.to_string());
                return;
            }
            Err(err) => {
                self.app.emit_error("activity", &err);
                return;
            }
        };
        if written == 0 {
            return;
        }
        let findings = alert_findings(w, &self.locale());
        self.raise_activity_alerts(&findings, now_unix);
    }

    fn raise_activity_alerts(&self, findings: &[Finding], now_unix: i64) {
        for f in findings {
            let cooldown_hours = if f.kind == "activity_mail" {
                MAIL_COOLDOWN_HOURS
            } else {
                LAN_COOLDOWN_HOURS
            };
            let alert = ActivityAlert {
                kind: f.kind.clone(),
                subject: f.subject(),
                message: f.message.clone(),
                created_at: now_unix,
            };
            match self
                .app
                .with_store_mut(|store| raise_activity_alert(store, &alert, cooldown_hours * 3600))
            {
                Ok(Ok(true)) => self.app.emit_notice("activity", &f.message),
                Ok(Ok(false)) => {}
                Ok(Err(err)) => self.app.emit_error("activity", &err.to_string()),
                Err(err) => self.app.emit_error("activity", &err),
            }
        }
    }

    /// Run one sampling round and store it (`activity_sampler.go:197-211`).
    pub async fn run_activity_round(
        &self,
        runner: &ActivityRunner,
        cancel: CancellationToken,
        now_unix: i64,
        generation: u64,
    ) {
        let Ok(mut w) = runner.round(cancel.clone(), now_unix).await else {
            return;
        };
        if cancel.is_cancelled() {
            return;
        }
        w.samples.extend(self.native_activity_samples());
        fit(&mut w);
        // Timestamp taken AFTER the round finishes (Go `activity_sampler.go:209-210`).
        let after_unix = (self.clock)();
        self.set_round(ActivityRound {
            at: after_unix,
            worker_status: w.worker_status.clone(),
            leftover_probes: w.leftover_probes.clone(),
        });
        self.store_activity_round(&w, after_unix, generation);
    }

    /// Check hourly bytes and opens spikes (`activity_sampler.go:308-371`).
    pub fn activity_spikes(&self, now_unix: i64, generation: u64) {
        let last = now_unix / 3600 * 3600 - 3600;
        let since = last - 7 * 24 * 3600;

        let mut bytes_by: BTreeMap<String, BTreeMap<i64, f64>> = BTreeMap::new();
        if let Ok(Ok(rows)) = self.app.with_store(|store| usage_hours(store, since)) {
            for r in rows {
                if let (Some(rx), Some(tx)) = (r.rx_bytes, r.tx_bytes) {
                    bytes_by
                        .entry(r.container)
                        .or_default()
                        .insert(r.hour, (rx + tx) as f64);
                }
            }
        }

        let mut opens_by: BTreeMap<String, BTreeMap<i64, f64>> = BTreeMap::new();
        if let Ok(Ok(rows)) = self
            .app
            .with_store(|store| activity_opens_hourly(store, since))
        {
            for (c, hours) in rows {
                let entry = opens_by.entry(c).or_default();
                for (h, v) in hours {
                    if let Some(n) = v {
                        entry.insert(h, n as f64);
                    }
                }
            }
        }

        let locale = self.locale();
        let check =
            |kind: &str, data: &BTreeMap<String, BTreeMap<i64, f64>>, floor: f64, key: &str| {
                for (container, series) in data {
                    let mut history = Vec::new();
                    let mut h = since;
                    while h < last {
                        history.push(series.get(&h).copied());
                        h += 3600;
                    }
                    if spike(&history, series.get(&last).copied(), floor) {
                        let msg =
                            i18n::t(&locale, key, &[("container", container), ("times", "10")]);
                        if let Ok(gate) = self.write_gate.lock()
                            && gate.generation == generation
                        {
                            let alert = ActivityAlert {
                                kind: "activity_spike".to_owned(),
                                subject: format!("{container}:{kind}"),
                                message: msg.clone(),
                                created_at: now_unix,
                            };
                            match self.app.with_store_mut(|store| {
                                raise_activity_alert(store, &alert, SPIKE_COOLDOWN_HOURS * 3600)
                            }) {
                                Ok(Ok(true)) => self.app.emit_notice("activity", &msg),
                                Ok(Ok(false)) => {}
                                Ok(Err(err)) => self.app.emit_error("activity", &err.to_string()),
                                Err(err) => self.app.emit_error("activity", &err),
                            }
                        }
                    }
                }
            };

        check(
            "bytes",
            &bytes_by,
            SPIKE_BYTES_FLOOR,
            "go.app.activity.spikeBytes",
        );
        check(
            "opens",
            &opens_by,
            SPIKE_OPENS_FLOOR,
            "go.app.activity.spikeOpens",
        );
    }

    /// One sampler tick (`activity_sampler.go:154-184`).
    pub async fn activity_tick(
        &self,
        runner: &ActivityRunner,
        cancel: CancellationToken,
        now_unix: i64,
    ) {
        let generation = self.activity_gen();
        // Read config once for this tick (m6) to avoid repeated disk reads and transient-off flaps.
        let enabled = self.activity_on();
        if enabled {
            self.run_activity_round(runner, cancel.clone(), now_unix, generation)
                .await;
        } else {
            self.retry_activity_delete();
            runner.sweep_once(cancel.clone()).await;
        }
        // Whatever became of the round, and also without one: what is old goes.
        if cancel.is_cancelled() || !self.purge_if_due(now_unix) || !self.check_is_due(now_unix) {
            return;
        }
        // The user can have switched it off during the round.
        if self.activity_on() {
            self.activity_spikes(now_unix, generation);
            self.refresh_old_networks();
        }
    }

    /// Once an hour, also while Activity is off, delete the addresses of the day before and what is
    /// older than the history. `true`: it is done for this hour. After a failure it stays due.
    fn purge_if_due(&self, now_unix: i64) -> bool {
        let hour = now_unix / 3600;
        if self.meta.lock().is_ok_and(|m| hour == m.last_purge) {
            return true;
        }
        let done = self.app.with_store_mut(|s| purge_activity(s, now_unix));
        match done.and_then(|purged| purged.map_err(|e| e.to_string())) {
            Ok(true) => {
                let msg = i18n::t(&self.locale(), "go.app.activity.busy", &[]);
                self.app.emit_notice("activity", &msg);
            }
            Ok(false) => {}
            Err(err) => {
                self.app.emit_error("activity", &err);
                return false;
            }
        }
        if let Ok(mut meta) = self.meta.lock() {
            meta.last_purge = hour;
        }
        true
    }

    /// `true` once an hour. The deletion at the start does not count, or the alerts of the first
    /// hour would wait for the next one.
    fn check_is_due(&self, now_unix: i64) -> bool {
        let hour = now_unix / 3600;
        let last = self.meta.lock();
        last.is_ok_and(|mut m| std::mem::replace(&mut m.last_check, hour) != hour)
    }

    /// What the rounds of one loop work with.
    pub fn runner(&self) -> ActivityRunner {
        let engine = Arc::clone(&self.engine);
        ActivityRunner::new(engine, self.worker_id(), Arc::clone(&self.deltas))
    }

    /// Before the first round, which can be 5 minutes away: delete what got old while no app ran,
    /// and remove the helpers of a round that died with the app (`activity_sampler.go:111-131`). A
    /// switch-off can have lost its delete with the app too, so while Activity is off no address
    /// and no helper stays.
    pub async fn begin(&self, runner: &ActivityRunner, cancel: CancellationToken, now_unix: i64) {
        self.purge_if_due(now_unix);
        if self.activity_on() {
            runner.sweep(cancel, SystemTime::now()).await;
        } else {
            self.mark_delete_pending();
            self.retry_activity_delete();
            runner.sweep_once(cancel).await;
        }
    }
}

/// How long it is to the next round, a few seconds after the next 5 minutes of the clock.
pub fn until_next_round(now_unix: i64) -> Duration {
    let next = (now_unix.div_euclid(WINDOW_SECONDS) + 1) * WINDOW_SECONDS + 5;
    Duration::from_secs((next - now_unix) as u64)
}

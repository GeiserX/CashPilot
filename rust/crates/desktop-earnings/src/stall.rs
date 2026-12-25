//! E12: stall alerts. Go `internal/stall/stall.go` and the alert state of
//! `stall_alerts.go` at `9aeb83bc`, line by line.
//!
//! The usage sampler calls [`stall_hook`] after each reading. It gives
//! [`StallAlerts::check`] the listed copies, the stored usage hours and each
//! service's declaration. It only alerts; nothing is restarted.

use crate::EarningsApp;
use cashpilot_desktop_app::{ContainerInfo, DesktopApp, Notification, i18n};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub const DEFAULT_SHARE: f64 = 0.05;
pub const DEFAULT_PEER_MIN_MB_PER_HOUR: f64 = 10.0;
pub const DEFAULT_HOURS: i64 = 12;
pub const MAX_HOURS: i64 = 168;
pub const MB: f64 = 1_000_000.0;

/// Go `catalog.TrafficStall`: zero is a field the block leaves out.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TrafficStall {
    pub share: f64,
    pub peer_min_mb_per_hour: f64,
    pub hours: i64,
}

/// Go `stall.Spec`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    pub share: f64,
    pub peer_min_bytes: f64,
    pub hours: i64,
}

/// Go `stall.Stall`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stall {
    pub sent: f64,
    pub peers: f64,
    pub since: i64,
    pub hours: i64,
}

/// Go `store.UsageHour`, the columns the check reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageHour {
    pub container: String,
    pub hour: i64,
    pub slug: String,
    pub tx_bytes: Option<i64>,
    pub net_seconds: f64,
}

/// Go `Store.UsageHours` (`store/usage.go:157-184`), the columns the check reads.
pub fn usage_hours(conn: &Connection, since: i64) -> rusqlite::Result<Vec<UsageHour>> {
    let mut stmt = conn.prepare(
        "SELECT container, hour, slug, tx_bytes, net_seconds \
         FROM usage_hourly WHERE hour >= ?1 ORDER BY container, hour",
    )?;
    let rows = stmt.query_map([since], |r| {
        Ok(UsageHour {
            container: r.get(0)?,
            hour: r.get(1)?,
            slug: r.get(2)?,
            tx_bytes: r.get(3)?,
            net_seconds: r.get(4)?,
        })
    })?;
    rows.collect()
}

/// Go `SpecOf`.
pub fn spec_of(raw: Option<TrafficStall>) -> Option<Spec> {
    let raw = raw?;
    let mut spec = Spec {
        share: raw.share,
        peer_min_bytes: raw.peer_min_mb_per_hour,
        hours: raw.hours,
    };
    if spec.share == 0.0 {
        spec.share = DEFAULT_SHARE;
    }
    if spec.peer_min_bytes == 0.0 {
        spec.peer_min_bytes = DEFAULT_PEER_MIN_MB_PER_HOUR;
    }
    if spec.hours == 0 {
        spec.hours = DEFAULT_HOURS;
    }
    if !spec.share.is_finite()
        || spec.share <= 0.0
        || spec.share >= 1.0
        || !spec.peer_min_bytes.is_finite()
        || spec.peer_min_bytes <= 0.0
        || spec.hours < 1
        || spec.hours > MAX_HOURS
    {
        return None;
    }
    spec.peer_min_bytes *= MB;
    Some(spec)
}

/// Go `LastWholeHour`.
pub fn last_whole_hour(now: i64) -> i64 {
    now.div_euclid(3600) * 3600 - 3600
}

/// Go `SentPerHour`.
pub fn sent_per_hour(rows: &[UsageHour]) -> BTreeMap<String, BTreeMap<i64, f64>> {
    let mut out: BTreeMap<String, BTreeMap<i64, f64>> = BTreeMap::new();
    for r in rows {
        let Some(tx) = r.tx_bytes else { continue };
        if r.net_seconds <= 0.0 {
            continue;
        }
        out.entry(r.container.clone())
            .or_default()
            .insert(r.hour, tx as f64 * 3600.0 / r.net_seconds);
    }
    out
}

fn median(values: &[f64]) -> f64 {
    let mut s = values.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len() as f64
}

/// Go `Judge`: the stalled copies and the copies carrying traffic.
pub fn judge(
    rows: &[UsageHour],
    spec: Spec,
    now: i64,
) -> (BTreeMap<String, Stall>, BTreeSet<String>) {
    let last = last_whole_hour(now);
    let sent = sent_per_hour(rows);
    let mut stalled = BTreeMap::new();
    let mut carrying = BTreeSet::new();
    for (name, mine) in &sent {
        let peer_median = |hour: i64| -> Option<f64> {
            let others: Vec<f64> = sent
                .iter()
                .filter(|(other, _)| *other != name)
                .filter_map(|(_, s)| s.get(&hour).copied())
                .collect();
            (!others.is_empty()).then(|| median(&others))
        };
        if let Some(&v) = mine.get(&last) {
            let m = peer_median(last);
            if v >= spec.peer_min_bytes
                || m.is_some_and(|m| m >= spec.peer_min_bytes && v >= spec.share * m)
            {
                carrying.insert(name.clone());
                continue;
            }
        }
        let low = |hour: i64| -> Option<f64> {
            let v = *mine.get(&hour)?;
            let m = peer_median(hour)?;
            if m < spec.peer_min_bytes || v >= spec.share * m {
                return None;
            }
            Some(m)
        };
        let (mut mine_run, mut medians) = (Vec::new(), Vec::new());
        let mut hour = last;
        while hour > last - 3600 * MAX_HOURS {
            let Some(m) = low(hour) else { break };
            mine_run.push(mine[&hour]);
            medians.push(m);
            hour -= 3600;
        }
        if (medians.len() as i64) < spec.hours {
            continue;
        }
        stalled.insert(
            name.clone(),
            Stall {
                sent: mean(&mine_run),
                peers: median(&medians),
                since: hour + 3600,
                hours: medians.len() as i64,
            },
        );
    }
    (stalled, carrying)
}

/// One listed copy (Go `runtime.ContainerInfo`, the fields the check reads).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListedCopy {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub instance: i64,
    pub proxy_id: i64,
}

fn listed_copy(info: &ContainerInfo) -> ListedCopy {
    ListedCopy {
        slug: info.slug.clone(),
        name: info.name.clone(),
        status: info.status.clone(),
        instance: i64::from(info.instance),
        proxy_id: info.proxy_id,
    }
}

/// The data needed to render a stall message. It is kept with the alert so a
/// later locale change can render the current translation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StallMessageData {
    pub service: String,
    pub copy: i64,
    pub container: String,
    pub sent: f64,
    pub peers: f64,
    pub hours: i64,
}

/// Go `StallAlert`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StallAlert {
    pub slug: String,
    pub service: String,
    pub container: String,
    pub copy: i64,
    pub proxy_id: i64,
    pub since: i64,
    pub hours: i64,
    /// Parameters for locale-aware notification rendering. This is absent on
    /// deserialized alerts, which retain the stored compatibility message.
    #[serde(skip)]
    pub message_data: Option<StallMessageData>,
    pub message: String,
}

/// Go `stallCopyLabel`.
pub fn copy_label(locale: &str, copy_n: i64) -> String {
    if copy_n == 0 {
        return i18n::t(locale, "go.app.stall.proxiedCopy", &[]);
    }
    i18n::t_params(
        locale,
        "go.app.stall.copy",
        &serde_json::json!({"n": copy_n}),
    )
}

/// Go `stallMessage`.
pub fn message(locale: &str, name: &str, copy: &str, container: &str, s: &Stall) -> String {
    let mb = |rate: f64| -> String {
        if rate < 0.1 * MB {
            i18n::t(locale, "go.app.stall.underMB", &[("mb", "0.1")])
        } else {
            i18n::t(
                locale,
                "go.app.stall.mb",
                &[("mb", &format!("{:.1}", rate / MB))],
            )
        }
    };
    i18n::t_params(
        locale,
        "go.app.stall.message",
        &serde_json::json!({
            "name": name, "copy": copy, "container": container,
            "sent": mb(s.sent), "hours": s.hours, "peers": mb(s.peers),
        }),
    )
}

/// Go `App.stalls` with `stallMu`.
#[derive(Default)]
pub struct StallAlerts {
    alerts: Mutex<BTreeMap<String, StallAlert>>,
    /// The desktop whose notification bell shows the alerts (Go `app.go:2525`).
    app: Option<Arc<DesktopApp>>,
}

/// Go `stallNotifications` (`stall_alerts.go:251-261`): each alert as a warning.
pub fn stall_notifications(locale: &str, alerts: &[StallAlert]) -> Vec<Notification> {
    alerts
        .iter()
        .map(|al| {
            if let Some(data) = &al.message_data {
                Notification::stall(
                    locale,
                    &data.service,
                    data.copy,
                    &data.container,
                    data.sent,
                    data.peers,
                    data.hours,
                )
            } else {
                Notification::stall_with_message(locale, &al.service, al.copy, &al.message)
            }
        })
        .collect()
}

/// Go `stallStopped`.
fn stopped(status: &str) -> bool {
    matches!(status, "exited" | "dead")
}

impl StallAlerts {
    /// Alerts that also feed `app`'s notification bell after every check.
    pub fn for_app(app: Arc<DesktopApp>) -> Self {
        Self {
            alerts: Mutex::default(),
            app: Some(app),
        }
    }

    /// Go `checkStalls`, then the bell gets the current alerts, as Go's
    /// `notifications` reads them (`app.go:2525`).
    #[allow(clippy::too_many_arguments)]
    pub fn check(
        &self,
        locale: &str,
        infos: &[ListedCopy],
        specs: &BTreeMap<String, Option<Spec>>,
        names: &BTreeMap<String, String>,
        rows: Option<&[UsageHour]>,
        server_judges: bool,
        now: i64,
    ) {
        // A service that its provider ended has its own notice. The bell and the list on the
        // Dashboard both show `current`, so it is left out here, once for both.
        let ended = |slug: &str| self.app.as_ref().is_some_and(|app| app.discontinued(slug));
        let infos: Vec<ListedCopy> = infos.iter().filter(|i| !ended(&i.slug)).cloned().collect();
        self.judge_all(locale, &infos, specs, names, rows, server_judges, now);
        if let Some(app) = &self.app {
            let _ = app.set_stall_notifications(stall_notifications(locale, &self.current()));
        }
    }

    /// Go `checkStalls` (`stall_alerts.go:52-140`). `specs` maps each listed
    /// slug to its declared check (`None` for none); `names` its catalog name.
    /// `rows` are `UsageHours(LastWholeHour(now) - 3600*(MaxHours-1))`, or
    /// `None` when that read failed, which decides nothing.
    #[allow(clippy::too_many_arguments)]
    fn judge_all(
        &self,
        locale: &str,
        infos: &[ListedCopy],
        specs: &BTreeMap<String, Option<Spec>>,
        names: &BTreeMap<String, String>,
        rows: Option<&[UsageHour]>,
        server_judges: bool,
        now: i64,
    ) {
        let mut listed: BTreeMap<&str, &ListedCopy> = BTreeMap::new();
        for info in infos {
            if !info.slug.is_empty() && !info.name.is_empty() {
                listed.insert(&info.name, info);
            }
        }
        let spec_for = |slug: &str| specs.get(slug).copied().flatten();
        let mut stalled: BTreeMap<String, (String, Stall)> = BTreeMap::new();
        let mut carrying = BTreeSet::new();
        let declared = listed.values().any(|i| spec_for(&i.slug).is_some());
        if declared {
            let Some(rows) = rows else { return };
            let slugs: BTreeSet<&str> = listed.values().map(|i| i.slug.as_str()).collect();
            for slug in slugs {
                let Some(spec) = spec_for(slug) else { continue };
                let mine: Vec<UsageHour> =
                    rows.iter().filter(|r| r.slug == slug).cloned().collect();
                let (found, busy) = judge(&mine, spec, now);
                for (name, s) in found {
                    stalled.insert(name, (slug.to_owned(), s));
                }
                carrying.extend(busy);
            }
        }
        let mut alerts = self.alerts.lock().unwrap_or_else(|p| p.into_inner());
        let mut raised = BTreeSet::new();
        for (name, (slug, s)) in &stalled {
            let Some(info) = listed.get(name.as_str()) else {
                continue;
            };
            if info.status != "running"
                || &info.slug != slug
                || (server_judges && info.proxy_id == 0)
            {
                continue;
            }
            let service = names
                .get(&info.slug)
                .filter(|n| !n.is_empty())
                .cloned()
                .unwrap_or_else(|| info.slug.clone());
            let copy_n = if info.proxy_id != 0 {
                0
            } else {
                info.instance.max(1)
            };
            alerts.insert(
                name.clone(),
                StallAlert {
                    slug: info.slug.clone(),
                    service: service.clone(),
                    container: info.name.clone(),
                    copy: copy_n,
                    proxy_id: info.proxy_id,
                    since: s.since,
                    hours: s.hours,
                    message_data: Some(StallMessageData {
                        service: service.clone(),
                        copy: copy_n,
                        container: info.name.clone(),
                        sent: s.sent,
                        peers: s.peers,
                        hours: s.hours,
                    }),
                    message: message(locale, &service, &copy_label(locale, copy_n), &info.name, s),
                },
            );
            raised.insert(name.clone());
        }
        alerts.retain(|name, al| {
            if raised.contains(name) {
                return true;
            }
            if server_judges && al.proxy_id == 0 {
                return false;
            }
            if let Some(info) = listed.get(name.as_str())
                && info.slug == al.slug
                && spec_for(&al.slug).is_some()
            {
                if info.status == "running" && !carrying.contains(name) {
                    return true;
                }
                if info.status != "running" && !stopped(&info.status) {
                    return true;
                }
            }
            false
        });
    }

    /// Go `currentStalls`, by service, copy, proxy and container. Every proxied copy has
    /// copy 0, so the last two keep one order.
    pub fn current(&self) -> Vec<StallAlert> {
        let alerts = self.alerts.lock().unwrap_or_else(|p| p.into_inner());
        let mut out: Vec<StallAlert> = alerts.values().cloned().collect();
        out.sort_by(|a, b| {
            let key = |al: &StallAlert| (al.copy, al.proxy_id);
            let by_service = a.service.cmp(&b.service).then_with(|| key(a).cmp(&key(b)));
            by_service.then_with(|| a.container.cmp(&b.container))
        });
        out
    }
}

/// What the usage sampler calls after each reading that was stored, with every unit it read
/// and the time in Unix seconds.
pub type ReadingHook = Arc<dyn Fn(&[ContainerInfo], i64) + Send + Sync>;

/// The stall check of one reading.
///
/// `server_judges` says whether a joined CashPilot server judges this computer's own copies
/// at that time (`DesktopUpstreamManager::stall_server` names one).
pub fn stall_hook(
    earnings: Arc<EarningsApp>,
    server_judges: impl Fn(i64) -> bool + Send + Sync + 'static,
) -> ReadingHook {
    Arc::new(move |units, now| {
        let infos: Vec<ListedCopy> = units.iter().map(listed_copy).collect();
        let (mut specs, mut names) = (BTreeMap::new(), BTreeMap::new());
        for info in &infos {
            if specs.contains_key(&info.slug) {
                continue;
            }
            let service = earnings.catalog.get(&info.slug);
            specs.insert(
                info.slug.clone(),
                service.as_ref().and_then(|s| spec_of(s.traffic_stall)),
            );
            names.insert(
                info.slug.clone(),
                service.map(|s| s.name).unwrap_or_default(),
            );
        }
        let mut rows = None;
        if specs.values().any(Option::is_some) {
            let since = last_whole_hour(now) - 3600 * (MAX_HOURS - 1);
            let read = earnings
                .app
                .with_store(|store| usage_hours(store.connection(), since));
            rows = read.ok().and_then(Result::ok);
        }
        earnings.stalls.check(
            &earnings.locale(),
            &infos,
            &specs,
            &names,
            rows.as_deref(),
            server_judges(now),
            now,
        );
    })
}

//! The text of `/metrics` (**D01**), in the Prometheus text format 0.0.4 (Go `metrics.go`).
//!
//! Every family is one block (`# HELP`, `# TYPE`, then its samples), and each one is a gauge.
//! The caller reads the figures: earnings and health live in other crates.

use crate::store_fleet::{FleetDevice, effective_fleet_status, fleet_offline_after_secs};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use std::fmt::Write;

/// The latest reading of one service.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricsBalance {
    pub platform: String,
    pub balance: f64,
    pub currency: String,
    /// The last attempt failed: the service gets an error sample and no balance.
    pub failed: bool,
}

/// The health of one service over the last 7 days.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MetricsHealth {
    pub score: i32,
    pub uptime_percent: f64,
    /// With no sample yet the uptime is unknown, not 0.
    pub samples: u64,
}

/// What [`render_metrics`] writes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetricsInputs {
    pub collect_interval_minutes: f64,
    /// The figures of the Dashboard, in the display currency.
    pub earnings_total: f64,
    pub earnings_today: f64,
    pub earnings_month: f64,
    pub balances: Vec<MetricsBalance>,
    pub health: BTreeMap<String, MetricsHealth>,
    /// The devices that report here, without this computer.
    pub devices: Vec<FleetDevice>,
}

/// Go `renderMetrics`.
pub fn render_metrics(inputs: &MetricsInputs, now: DateTime<Utc>) -> String {
    let mut out = Text(String::new());
    out.family(
        "cashpilot_up",
        "Whether the CashPilot Club Desktop metrics endpoint is serving (always 1).",
    );
    out.sample("cashpilot_up", &[], 1.0);
    out.family(
        "cashpilot_collect_interval_minutes",
        "Configured minutes between background earnings collection runs.",
    );
    out.sample(
        "cashpilot_collect_interval_minutes",
        &[],
        inputs.collect_interval_minutes,
    );
    for (name, help, value) in [
        (
            "cashpilot_earnings_usd_total",
            "Total earnings across all platforms, in the display currency (USD by default).",
            inputs.earnings_total,
        ),
        (
            "cashpilot_earnings_usd_today",
            "Earnings accrued today, in the display currency (USD by default).",
            inputs.earnings_today,
        ),
        (
            "cashpilot_earnings_usd_month",
            "Earnings accrued this month, in the display currency (USD by default).",
            inputs.earnings_month,
        ),
    ] {
        out.family(name, help);
        out.sample(name, &[], value);
    }

    let name = "cashpilot_service_balance";
    out.family(
        name,
        "Latest known balance per platform, in the platform's native currency.",
    );
    for b in inputs.balances.iter().filter(|b| !b.failed) {
        let labels = [("platform", &*b.platform), ("currency", &*b.currency)];
        out.sample(name, &labels, b.balance);
    }
    let name = "cashpilot_service_error";
    out.family(
        name,
        "Set to 1 for a platform whose latest collection attempt failed.",
    );
    for b in inputs.balances.iter().filter(|b| b.failed) {
        out.sample(name, &[("platform", &b.platform)], 1.0);
    }

    let name = "cashpilot_service_health_score";
    out.family(
        name,
        "Rolling health score per service over the last 7 days (0-100).",
    );
    for (slug, health) in &inputs.health {
        out.sample(name, &[("slug", slug)], f64::from(health.score));
    }
    let name = "cashpilot_service_uptime_percent";
    out.family(name, "Uptime percentage per service over the last 7 days.");
    for (slug, health) in inputs.health.iter().filter(|(_, h)| h.samples > 0) {
        out.sample(name, &[("slug", slug)], health.uptime_percent);
    }

    let is_online = |d: &&FleetDevice| {
        let limit = fleet_offline_after_secs(&d.kind);
        effective_fleet_status(&d.status, &d.last_seen, limit, now) == "online"
    };
    let online = inputs.devices.iter().filter(is_online).count();
    let offline = inputs.devices.len() - online;
    let name = "cashpilot_fleet_devices";
    out.family(
        name,
        "Number of fleet worker/mobile devices by live status.",
    );
    out.sample(name, &[("status", "online")], online as f64);
    out.sample(name, &[("status", "offline")], offline as f64);
    let name = "cashpilot_fleet_device_last_seen_seconds";
    out.family(name, "Seconds since a fleet device last checked in.");
    for d in &inputs.devices {
        // A device that never reported has no time here.
        if let Ok(seen) = DateTime::parse_from_rfc3339(&d.last_seen) {
            let silent = now.signed_duration_since(seen.with_timezone(&Utc));
            let seconds = silent.num_milliseconds() as f64 / 1000.0;
            // A worker and a phone can have the same name, and two samples need two label sets.
            out.sample(name, &[("device", &d.name), ("kind", &d.kind)], seconds);
        }
    }
    out.0
}

struct Text(String);

impl Text {
    fn family(&mut self, name: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {name} {help}\n# TYPE {name} gauge");
    }

    fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: f64) {
        self.0.push_str(name);
        if !labels.is_empty() {
            let labels: Vec<String> = labels
                .iter()
                .map(|(key, value)| format!("{key}=\"{}\"", escape(value)))
                .collect();
            let _ = write!(self.0, "{{{}}}", labels.join(","));
        }
        // The format wants a sign before Inf; Rust writes the rest as Prometheus reads it.
        let value = match value {
            v if v == f64::INFINITY => "+Inf".to_owned(),
            v if v == f64::NEG_INFINITY => "-Inf".to_owned(),
            v => v.to_string(),
        };
        let _ = writeln!(self.0, " {value}");
    }
}

fn escape(label: &str) -> String {
    label
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, kind: &str, status: &str, last_seen: &str) -> FleetDevice {
        FleetDevice {
            name: name.into(),
            kind: kind.into(),
            status: status.into(),
            last_seen: last_seen.into(),
            ..FleetDevice::default()
        }
    }

    fn samples(text: &str) -> Vec<&str> {
        text.lines().filter(|l| !l.starts_with('#')).collect()
    }

    fn now() -> DateTime<Utc> {
        "2026-12-24T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn the_text_has_every_figure_in_order() {
        let balance = |platform: &str, balance, failed| MetricsBalance {
            platform: platform.into(),
            balance,
            currency: "USD".into(),
            failed,
        };
        let health = |score, uptime_percent, samples| MetricsHealth {
            score,
            uptime_percent,
            samples,
        };
        let text = render_metrics(
            &MetricsInputs {
                collect_interval_minutes: 60.0,
                earnings_total: 12.5,
                earnings_today: 0.25,
                earnings_month: 3.0,
                balances: vec![
                    balance("honeygain", 7.25, false),
                    balance("grass", 9.0, true),
                ],
                health: BTreeMap::from([
                    ("earnapp".into(), health(80, 99.5, 10)),
                    ("new".into(), health(100, 0.0, 0)),
                ]),
                devices: vec![
                    device("garage", "worker", "online", "2026-12-24T11:59:00Z"),
                    // Stored as online, silent for longer than a worker may be.
                    device("attic", "worker", "online", "2026-12-24T11:50:00Z"),
                    // A phone reports less often. This one has the name of a worker.
                    device("attic", "mobile", "online", "2026-12-24T11:50:00Z"),
                    device("by hand", "worker", "offline", "not connected yet"),
                ],
            },
            now(),
        );
        assert_eq!(
            samples(&text),
            [
                "cashpilot_up 1",
                "cashpilot_collect_interval_minutes 60",
                "cashpilot_earnings_usd_total 12.5",
                "cashpilot_earnings_usd_today 0.25",
                "cashpilot_earnings_usd_month 3",
                "cashpilot_service_balance{platform=\"honeygain\",currency=\"USD\"} 7.25",
                "cashpilot_service_error{platform=\"grass\"} 1",
                "cashpilot_service_health_score{slug=\"earnapp\"} 80",
                "cashpilot_service_health_score{slug=\"new\"} 100",
                "cashpilot_service_uptime_percent{slug=\"earnapp\"} 99.5",
                "cashpilot_fleet_devices{status=\"online\"} 2",
                "cashpilot_fleet_devices{status=\"offline\"} 2",
                "cashpilot_fleet_device_last_seen_seconds{device=\"garage\",kind=\"worker\"} 60",
                "cashpilot_fleet_device_last_seen_seconds{device=\"attic\",kind=\"worker\"} 600",
                "cashpilot_fleet_device_last_seen_seconds{device=\"attic\",kind=\"mobile\"} 600",
            ]
        );
        assert!(text.starts_with(
            "# HELP cashpilot_up Whether the CashPilot Club Desktop metrics endpoint is serving \
             (always 1).\n# TYPE cashpilot_up gauge\ncashpilot_up 1\n"
        ));
        let families = text.lines().filter(|l| l.starts_with("# TYPE ")).count();
        assert_eq!(families, 11);
    }

    /// A device chooses its own name, so it must not be able to write a line of its own.
    #[test]
    fn a_label_cannot_break_out() {
        let name = "a\\b\"} 1\ncashpilot_up 0";
        let text = render_metrics(
            &MetricsInputs {
                devices: vec![device(name, "worker", "online", "2026-12-24T12:00:00Z")],
                ..MetricsInputs::default()
            },
            now(),
        );
        assert_eq!(
            *samples(&text).last().unwrap(),
            r#"cashpilot_fleet_device_last_seen_seconds{device="a\\b\"} 1\ncashpilot_up 0",kind="worker"} 0"#
        );
    }

    #[test]
    fn values_that_are_no_number_are_valid_prometheus() {
        let mut out = Text(String::new());
        for v in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            out.sample("x", &[], v);
        }
        assert_eq!(out.0, "x +Inf\nx -Inf\nx NaN\n");
    }
}

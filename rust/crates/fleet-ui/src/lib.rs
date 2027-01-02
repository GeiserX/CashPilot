//! Read-only views of authorized fleet and activity response bodies.
#![forbid(unsafe_code)]

mod activity;
mod fleet;

use cashpilot_i18n::{Catalog, direction};
use chrono::{DateTime, NaiveDateTime, Utc};
use leptos::prelude::*;
use serde_json::Value;
use std::sync::LazyLock;

pub const CSS: &str = include_str!("fleet.css");

// Desktop and hosts that trim the web catalog may omit entire key families.
static EN: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("en.json")).expect("fleet messages"));

fn text(messages: &Catalog<'_>, key: &str) -> String {
    messages
        .lookup(key)
        .or_else(|| EN[key].as_str())
        .unwrap_or(key)
        .to_owned()
}

fn count(messages: &Catalog<'_>, value: &Value) -> String {
    value
        .as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| text(messages, "app.status.unknown"))
}

fn field(label: String, value: String) -> impl IntoView + use<> {
    view! { <div><dt>{label}</dt><dd><bdi>{value}</bdi></dd></div> }
}

// Restrict timestamps to parsed instants. Both hosts show the same UTC time.
fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    if let Some(seconds) = value.as_i64() {
        return DateTime::from_timestamp(seconds, 0);
    }
    let raw = value.as_str()?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.to_utc())
        .or_else(|| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|at| at.and_utc())
        })
}

fn instant(messages: &Catalog<'_>, value: &Value) -> String {
    timestamp(value)
        .map(|at| at.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| text(messages, "app.status.unknown"))
}

fn locked(row: &Value) -> bool {
    row["locked_out"] == true || row["enrollment"] == "incomplete"
}

fn worker_header(row: &Value, id: &Value, messages: &Catalog<'_>) -> impl IntoView + use<> {
    let (class, status) = match row["status"].as_str() {
        _ if locked(row) => ("cpf-warn", "fleet.row.locked_out"),
        Some("online") => ("cpf-ok", "fleet.row.online"),
        Some("offline") => ("cpf-warn", "fleet.row.not_reporting"),
        _ => ("cpf-muted", "app.status.unknown"),
    };
    let label = id
        .as_u64()
        .map(|n| format!("#{n}"))
        .unwrap_or_else(|| text(messages, "app.status.unknown"));
    view! {
        <header>
            <h3>{text(messages, "fleet.col.box")}" "<bdi dir="ltr">{label}</bdi></h3>
            <span class=class>{text(messages, status)}</span>
        </header>
    }
}

/// Render a main landmark from a fleet summary or activity summary. The
/// composite form in fixtures/screens.json also includes the worker directory.
pub fn screen(data: &Value, messages: &Catalog<'_>, activity: bool) -> impl IntoView + use<> {
    let (heading, boxes, empty, summary, workers, fleet_port) = if activity {
        let snapshot = data.get("activity").unwrap_or(data);
        (
            "activity.heading",
            "activity.boxes.title",
            "activity.empty",
            activity::overview(snapshot, messages).into_any(),
            &snapshot["workers"],
            None,
        )
    } else {
        let snapshot = data.get("fleet").unwrap_or(data);
        let summary = snapshot.get("summary").unwrap_or(snapshot);
        let rows = if snapshot.is_array() {
            snapshot
        } else {
            snapshot.get("workers").unwrap_or(&data["workers"])
        };
        (
            "fleet.heading",
            "fleet.boxes.title",
            "fleet.empty.title",
            fleet::overview(summary, messages).into_any(),
            rows,
            Some(fleet::fleet_port(&summary["fleet_identity"])),
        )
    };
    let content = match workers.as_array() {
        None => {
            view! { <p class="cpf-muted">{text(messages, "app.status.unknown")}</p> }.into_any()
        }
        Some(rows) if rows.is_empty() => view! { <p>{text(messages, empty)}</p> }.into_any(),
        Some(rows) => rows
            .iter()
            .map(|row| match fleet_port {
                None => activity::worker(row, messages).into_any(),
                Some(port) => fleet::worker(row, port, messages).into_any(),
            })
            .collect_view()
            .into_any(),
    };
    let lang = messages.locale();
    view! {
        <main class="cp-fleet" lang=lang dir=direction(lang)>
            <h1>{text(messages, heading)}</h1>
            {summary}
            <section aria-labelledby="cpf-boxes">
                <h2 id="cpf-boxes">{text(messages, boxes)}</h2>
                {content}
            </section>
        </main>
    }
}

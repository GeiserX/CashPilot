use std::collections::HashSet;

use cashpilot_notification_store::{Entry, Error, Store};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Caller, Fixture};

pub(super) fn view(store: &Store<'_>, fixture: &Fixture, caller: Caller) -> Result<Value, Error> {
    let owner = caller.owner().is_some();
    let clock = &fixture.clock;
    let bell = store.bell(
        owner,
        clock.utc,
        clock.last_run_age_seconds,
        clock.interval_minutes,
    )?;
    let mut alerts: Vec<_> = bell
        .alerts
        .iter()
        .map(|entry| {
            let mut row = json!(entry);
            if entry.kind == "account_disabled" {
                row["name"] = json!(entry.platform);
                row["support_url"] = json!("");
            }
            row
        })
        .collect();
    restore_focus(store, &bell.alerts, &mut alerts)?;
    alerts.extend(
        fixture
            .alerts
            .iter()
            .filter_map(|row| alert(row, fixture, caller)),
    );
    alerts.extend(
        fixture
            .reminders
            .iter()
            .filter_map(|row| reminder(row, owner)),
    );
    Ok(json!({
        "alerts": alerts,
        "badge_off": bell.badge_off,
        "collected": bell.collected,
        "last_run_age_seconds": bell.last_run_age_seconds,
        "collection_stale": bell.collection_stale,
    }))
}

fn focus_id(kind: &str, target: &str) -> Value {
    json!(format!(
        "{:x}",
        Sha256::digest(format!("{kind}:{target}").as_bytes())
    ))
}

// Store::bell resolves worker display names and strips copy suffixes. Recover
// only the corresponding hashes in the store's newest-first, distinct order.
// Never match by display name, since two workers can have the same name.
fn restore_focus(store: &Store<'_>, entries: &[Entry], alerts: &mut [Value]) -> Result<(), Error> {
    let focused = |kind: &str| matches!(kind, "worker" | "docker" | "proxied" | "stall");
    if !entries.iter().any(|e| focused(&e.kind)) {
        return Ok(());
    }
    let rows = store.list_alerts(100)?;
    let mut seen = HashSet::new();
    let targets: Vec<_> = rows
        .iter()
        .filter(|row| focused(&row.kind) && seen.insert((&row.kind, &row.subject)))
        .collect();
    let visible = entries.iter().enumerate().filter(|(_, e)| focused(&e.kind));
    if visible
        .clone()
        .map(|(_, e)| &e.kind)
        .eq(targets.iter().map(|row| &row.kind))
    {
        for ((index, _), row) in visible.zip(targets) {
            if !row.subject.is_empty() {
                alerts[index]["focus_id"] = focus_id(&row.kind, &row.subject);
            }
        }
    }
    Ok(())
}

fn text<'a>(row: &'a Value, field: &str) -> Option<&'a str> {
    row[field].as_str().filter(|s| !s.is_empty())
}

// Project the same public fields as api_collector_alerts. The fixture is
// supplied by the test harness, never decoded from an HTTP request.
fn alert(row: &Value, fixture: &Fixture, caller: Caller) -> Option<Value> {
    let kind = row["kind"].as_str().unwrap_or("collector");
    if kind == "reminder" {
        return reminder(row, caller.owner().is_some());
    }
    if caller.owner().is_none() && (kind.starts_with("activity_") || kind == "image_update") {
        return None;
    }
    let platform = row["platform"].as_str()?;
    let devices = row["devices"].as_array().map_or(&[][..], Vec::as_slice);
    let ids: Vec<_> = devices.iter().filter_map(|d| text(d, "id")).collect();
    let message = fixture
        .masks
        .mask_device_ids(text(row, "error").unwrap_or_default(), &ids);
    let mut error = fixture.masks.redact(&message);
    if let Some((end, _)) = error.char_indices().nth(200) {
        error.truncate(end);
        error.push_str("...");
    }
    let mut entry = json!({"kind": kind, "platform": platform, "error": error});
    if let Some(target) = text(row, "focus_target").or_else(|| text(row, "client_id")) {
        entry["focus_id"] = focus_id(row["kind"].as_str().unwrap_or_default(), target);
    }
    if let Some(category) = text(row, "category") {
        entry["category"] = json!(category);
    }
    if matches!(caller, Caller::Owner { uid, .. } if uid > 0) && !devices.is_empty() {
        entry["devices"] = Value::Array(
            devices
                .iter()
                .map(|d| json!({"id": d["id"], "masked": d["masked"], "url": d["url"]}))
                .collect(),
        );
        entry["device_steps"] = json!(text(row, "device_steps").unwrap_or_default());
    }
    if kind == "missing" && row.get("everywhere").is_some() {
        entry["everywhere"] = json!(row["everywhere"].as_bool().unwrap_or_default());
        entry["name"] = json!(text(row, "name").unwrap_or(platform));
        entry["boxes"] = Value::Array(
            row["boxes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|b| json!({"worker_id": b["worker_id"], "name": b["name"]}))
                .collect(),
        );
    }
    if kind == "account_disabled" {
        entry["name"] = json!(text(row, "name").unwrap_or(platform));
        entry["support_url"] = json!(text(row, "support_url").unwrap_or_default());
    }
    Some(entry)
}

fn reminder(row: &Value, owner: bool) -> Option<Value> {
    let category = text(row, "category")?;
    let fields: &[&str] = match category {
        "deadline" => &[
            "slug",
            "rule",
            "occurrence",
            "stage",
            "due",
            "closes",
            "days_left",
            "can_done",
        ],
        "claim" if owner => &["slug"],
        "tax_export" if owner => &["year", "phase", "doc"],
        _ => return None,
    };
    let mut entry = json!({
        "kind": "reminder", "category": category,
        "platform": row["platform"], "error": row["error"], "url": row["url"],
    });
    for &field in fields {
        entry[field] = row[field].clone();
    }
    Some(entry)
}

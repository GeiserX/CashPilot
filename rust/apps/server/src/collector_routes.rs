//! Production collector and notification routes ported from Python 3.x:
//! - `POST /api/collect` (`app/main.py:11664-11668`)
//! - `GET /api/collector-alerts` (`app/main.py:14377-14473`)
//! - `GET /api/notifications` & `PUT /api/notifications` (`app/routers/notifications.py:43-60`)

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Extension, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_claims_api::{calendar::Facts, reminders, rewards};
use cashpilot_notification_store::{Error as StoreError, Store as NotificationStore};
use cashpilot_notifications::{Channels, DeviceMasks, LocalTime};
use cashpilot_server_auth::{AuthMethod, Principal, Role};
use cashpilot_store_server::{ServerStore, StoreError as DataError};
use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    deployed::messages_for,
    eligibility::{Eligibility, compute_eligibility, py_truthy},
    live_routes::{catalog_overlay_for, load_catalog, resolve_locale},
    net_earnings_routes::obligation_zone,
};

const TAX_REMINDER_KEY: &str = "tax_export_reminder_done";
const TAX_EXPORT_PAGE: &str = "/payouts#income-export-title";
const TAX_EXPORT_DOC: &str = "https://geiserx.github.io/CashPilot/income-export/";

#[derive(Clone)]
pub(crate) struct CollectorState {
    pub(crate) store: Arc<ServerStore>,
    pub(crate) scheduler: Option<cashpilot_scheduler_runtime::Handle>,
    pub(crate) fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    pub(crate) collect_interval_minutes: u32,
    pub(crate) fixed_now: Option<DateTime<Utc>>,
    pub(crate) image_updates: Arc<crate::action_routes::ImageUpdateJob>,
    pub(crate) rates: Option<cashpilot_server_jobs::LiveRates>,
}

pub(crate) fn routes(state: CollectorState) -> Router {
    Router::new()
        .route("/api/collect", post(post_collect))
        .route("/api/collector-alerts", get(get_collector_alerts))
        .route(
            "/api/notifications",
            get(get_notifications).put(put_notifications),
        )
        .with_state(state)
}

fn strip_proxied_suffix(s: &str) -> Option<&str> {
    let (prefix, digits) = s.rsplit_once("-p")?;
    if !prefix.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some(prefix)
    } else {
        None
    }
}

fn strip_copy_suffix(s: &str) -> Option<&str> {
    if let Some(prefix) = strip_proxied_suffix(s) {
        return Some(prefix);
    }
    let (prefix, digits) = s.rsplit_once('-')?;
    if !prefix.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some(prefix)
    } else {
        None
    }
}

/// Resolve the exact catalog slug an alert subject names, never by prefix.
fn alert_service_slug(kind: &str, raw: &str, cat: &cashpilot_catalog::Catalog) -> Option<String> {
    let base = raw.rsplit_once('@').map_or(raw, |(left, _)| left);
    if base.is_empty() {
        return None;
    }
    match kind {
        "proxied" => {
            if let Some(rest) = base.strip_prefix("cashpilot-tunnel-") {
                strip_proxied_suffix(rest).map(str::to_owned)
            } else if let Some(rest) = base.strip_prefix("cashpilot-") {
                strip_proxied_suffix(rest).map(str::to_owned)
            } else if cat.get(base).is_some() {
                Some(base.to_owned())
            } else {
                None
            }
        }
        "container" | "stall" => {
            let stem = base.strip_prefix("cashpilot-").unwrap_or(base);
            if cat.get(stem).is_some() {
                return Some(stem.to_owned());
            }
            if let Some(trimmed) = strip_copy_suffix(stem)
                && cat.get(trimmed).is_some()
            {
                return Some(trimmed.to_owned());
            }
            None
        }
        _ => Some(base.to_owned()),
    }
}

pub(crate) fn catalog_device_masks() -> &'static DeviceMasks {
    static MASKS: OnceLock<DeviceMasks> = OnceLock::new();
    MASKS.get_or_init(|| {
        let cat = load_catalog();
        DeviceMasks::from_catalog(cat.services().iter().map(|s| s.data()), None)
    })
}

/// Port of `app/main.py:11664-11668` (`POST /api/collect`).
/// Mounted behind `AccessClass::Writer` (`_require_writer`).
async fn post_collect(State(state): State<CollectorState>) -> Response {
    if let Some(handle) = &state.scheduler {
        let _ = handle.collect_now().await;
    }
    (
        StatusCode::OK,
        Json(json!({ "status": "collection_started" })),
    )
        .into_response()
}

fn focus_id(kind: &str, target: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("{kind}:{target}").as_bytes())
    )
}

/// Resolve the owner's local time (`app/main.py:11732-11743`: `_obligations_now`).
/// First owner's saved `user_preferences.timezone`, then `TZ` env, then `"UTC"`.
fn obligations_local(
    store: &ServerStore,
    now: DateTime<Utc>,
) -> (Option<(LocalTime, String)>, NaiveDate) {
    let owner_tz: Option<String> = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT p.timezone FROM users u \
                 JOIN user_preferences p ON p.user_id = u.id \
                 WHERE u.role = 'owner' ORDER BY u.id LIMIT 1",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
        })
        .unwrap_or_else(|_| {
            eprintln!("Could not read owner timezone");
            None
        })
        .flatten();

    let zone = obligation_zone(owner_tz.as_deref())
        .or_else(|| obligation_zone(std::env::var("TZ").ok().as_deref()));

    if let Some(tz) = zone
        && let Some(zone_name) = tz.iana_name().map(str::to_owned)
        && let Ok(ts) = jiff::Timestamp::from_second(now.timestamp())
    {
        let zoned = ts.to_zoned_datetime(tz);
        let dt = zoned.datetime();
        let weekday = (dt.weekday().to_monday_zero_offset()) as u8;
        let local_time = LocalTime::new(weekday, dt.hour() as u8, dt.minute() as u8);
        let today = NaiveDate::from_ymd_opt(
            i32::from(dt.year()),
            u32::from(dt.month().unsigned_abs()),
            u32::from(dt.day().unsigned_abs()),
        )
        .unwrap_or_else(|| now.date_naive());
        return (local_time.map(|lt| (lt, zone_name)), today);
    }

    let weekday = now.weekday().num_days_from_monday() as u8;
    let local_time = LocalTime::new(weekday, now.hour() as u8, now.minute() as u8);
    (
        local_time.map(|lt| (lt, "UTC".to_owned())),
        now.date_naive(),
    )
}

fn load_obligation_state(store: &ServerStore) -> rusqlite::Result<reminders::State> {
    let mut state: reminders::State = BTreeMap::new();
    store.with_connection(|conn| -> rusqlite::Result<()> {
        let mut stmt = conn.prepare(
            "SELECT slug, rule, anchor_at, COALESCE(anchor_censored, 0), \
             done_for, done_at, snoozed_until, COALESCE(muted, 0) \
             FROM obligation_state",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?;
        for row in rows {
            let (slug, rule, anchor_at, anchor_censored, done_for, done_at, snoozed_until, muted) =
                row?;
            state.entry(slug).or_default().insert(
                rule,
                json!({
                    "anchor_at": anchor_at,
                    "anchor_censored": anchor_censored != 0,
                    "done_for": done_for,
                    "done_at": done_at,
                    "snoozed_until": snoozed_until,
                    "muted": muted != 0,
                }),
            );
        }
        Ok(())
    })?;
    Ok(state)
}

fn tax_reminder_year(store: &ServerStore, today: NaiveDate) -> Result<Option<i32>, DataError> {
    if today.month() != 1 {
        return Ok(None);
    }
    if let Some(raw) = store.get_config(TAX_REMINDER_KEY)?
        && let Some(date) = raw.get(..10)
        && let Ok(done_on) = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        && done_on.year() >= today.year()
    {
        return Ok(None);
    }
    let year = today.year() - 1;
    let bounds = [
        format!("{year:04}-01-01"),
        format!("{:04}-01-01", today.year()),
    ];
    let has_income: bool = store.with_connection(|conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM earnings WHERE balance > 0 AND date >= ?1 AND date < ?2)
                 OR EXISTS(SELECT 1 FROM payouts WHERE confirmed = 1 AND detected_at >= ?1 AND detected_at < ?2)",
            bounds,
            |r| r.get(0),
        )
    })?;
    Ok(has_income.then_some(year))
}

// The panel and bell share the same offer and reward URL. A pause for an
// earlier login must never follow a new account onto the dashboard.
fn paused_claims(
    store: &ServerStore,
    in_use: &Eligibility,
    locale: &'static str,
    now: DateTime<Utc>,
) -> Result<Vec<Value>, DataError> {
    let paused: BTreeMap<_, _> = store
        .list_enabled_claims()?
        .into_iter()
        .filter(|row| matches!(row.paused.as_deref(), Some("captcha" | "auth" | "failures")))
        .map(|row| (row.slug.clone(), row))
        .collect();
    if paused.is_empty() {
        return Ok(Vec::new());
    }
    let config = store.get_all_config()?;
    let overlay = catalog_overlay_for(locale);
    let messages = messages_for(locale);
    let mut entries = Vec::new();
    for svc in load_catalog().services() {
        let slug = svc.slug();
        let Some(row) = paused.get(slug) else {
            continue;
        };
        if !in_use.claims_in_use.contains(slug)
            || matches!(
                svc.data()["status"].as_str(),
                Some("dead" | "dropped" | "broken")
            )
        {
            continue;
        }
        let Some(fp) = cashpilot_collectors_live::login_fingerprint(slug, &config) else {
            continue;
        };
        if row.login_fp.as_ref() != Some(&fp) {
            continue;
        }
        let obs = rewards::Observation {
            adapter: slug == "mysterium", // app.collectors.CLAIM_ADAPTERS
            account: Some(1),             // the generation whose fingerprint we just verified
            ..Default::default()
        };
        let state = json!({"auto_enabled": row.auto_enabled, "paused": row.paused});
        let Some(item) = rewards::evaluate(
            &overlay.localized(svc),
            now,
            &state,
            &rewards::Marks::default(),
            &obs,
        ) else {
            continue;
        };
        if item["auto"]["enabled"] != true {
            continue;
        }
        let Some(why) = item["auto"]["paused"].as_str() else {
            continue;
        };
        entries.push(json!({
            "kind": "reminder",
            "category": "claim",
            "platform": item["name"],
            "error": messages.t(&format!("claims.paused.{why}"), &json!({"name": item["name"]})),
            "slug": slug,
            "url": item["url"],
        }));
    }
    Ok(entries)
}

/// Port of `app/main.py:12330-12398` (`_reminder_bell`).
fn reminder_bell(
    store: &ServerStore,
    owner: bool,
    in_use: &Eligibility,
    locale: &'static str,
    today: NaiveDate,
    now: DateTime<Utc>,
) -> Result<Vec<Value>, DataError> {
    let cat = load_catalog();
    let overlay = catalog_overlay_for(locale);
    let mut entries = Vec::new();

    // 1. Deadline reminders (`obligations.deadlines`)
    let dated: Vec<Value> = cat
        .services()
        .iter()
        .filter(|svc| {
            in_use.money.contains(svc.slug())
                && svc
                    .data()
                    .get("obligations")
                    .and_then(Value::as_array)
                    .is_some_and(|obs| {
                        obs.iter().any(|r| {
                            r.get("when")
                                .and_then(Value::as_object)
                                .is_some_and(|w| w.contains_key("date"))
                        })
                    })
        })
        .map(|svc| overlay.localized(svc))
        .collect();

    if !dated.is_empty() {
        let mut state = load_obligation_state(store)?;
        let facts: BTreeMap<String, Facts> = in_use
            .money
            .iter()
            .map(|slug| (slug.clone(), Facts::default()))
            .collect();
        let eval = reminders::evaluate(&dated, &facts, &mut state, today);
        for item in eval.items {
            if item["closes"].is_null() {
                continue;
            }
            let slug = item["slug"].as_str().unwrap_or_default();
            let url = if in_use.link_shown(slug, cat) {
                item["url"].as_str().unwrap_or_default()
            } else {
                ""
            };
            entries.push(json!({
                "kind": "reminder",
                "category": "deadline",
                "platform": item["name"],
                "error": item["title"],
                "slug": item["slug"],
                "rule": item["rule"],
                "occurrence": item["occurrence"],
                "stage": item["stage"],
                "due": item["due"],
                "closes": item["closes"],
                "days_left": item["days_left"],
                "url": url,
                "can_done": item["can_done"],
            }));
        }
    }

    // 2. Auto-claim paused reminders (owner only, `app/routers/claims.py:237-260`)
    if owner {
        match paused_claims(store, in_use, locale, now) {
            Ok(claims) => entries.extend(claims),
            Err(err) => eprintln!("Bell: could not check auto-claim: {err}"),
        }
    }

    // 3. Yearly tax export reminder (owner only, January)
    if owner && let Some(year) = tax_reminder_year(store, today)? {
        let m = messages_for(locale);
        entries.push(json!({
            "kind": "reminder",
            "category": "tax_export",
            "platform": m.t("payouts.income.title", &json!({})),
            "error": m.t("reminders.tax.closed", &json!({ "year": year })),
            "year": year,
            "phase": "closed",
            "url": TAX_EXPORT_PAGE,
            "doc": TAX_EXPORT_DOC,
        }));
    }

    Ok(entries)
}

/// Derive current caps from the proxy state, never from historical alerts.
fn proxy_caps(store: &ServerStore, locale: &'static str) -> rusqlite::Result<Vec<Value>> {
    store.with_connection(|conn| {
        let mut stmt =
            conn.prepare("SELECT id, definition_encrypted, state FROM proxies ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut caps = Vec::new();
        for row in rows {
            let (id, blob, raw) = row?;
            let Ok(state) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if !py_truthy(state.get("capped_at")) {
                continue;
            }
            let Some(Value::Object(def)) = store
                .fernet()
                .decrypt_value(&blob)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
            else {
                eprintln!("Proxy {id} could not be decrypted or read");
                continue;
            };
            let name = def
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("proxy {id}"));
            let mut error = crate::proxy_caps::format_cap_message_conn(
                store,
                conn,
                id,
                state["cap_reason"].as_str(),
                locale,
            );
            if let Some((end, _)) = error.char_indices().nth(200) {
                error.truncate(end);
                error.push_str("...");
            }
            caps.push(json!({"kind":"proxy_cap","platform":name,"error":error}));
        }
        Ok(caps)
    })
}

fn offline_workers(
    conn: &rusqlite::Connection,
) -> rusqlite::Result<BTreeMap<String, (String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT name, COALESCE(client_id, ''), last_heartbeat FROM workers \
         WHERE status = 'offline' AND last_heartbeat IS NOT NULL AND last_heartbeat != '' \
         ORDER BY id",
    )?;
    stmt.query_map([], |r| {
        let name: String = r.get(0)?;
        let client_id: String = r.get(1)?;
        let cid = if client_id.is_empty() {
            name.clone()
        } else {
            client_id
        };
        Ok((cid, (name, r.get(2)?)))
    })?
    .collect()
}

/// Port of `app/main.py:14377-14473` (`GET /api/collector-alerts`).
/// Mounted behind `AccessClass::Auth` (`_require_auth_api`).
async fn get_collector_alerts(
    State(state): State<CollectorState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> Response {
    let owner = principal.role == Role::Owner;
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let locale = resolve_locale(&headers);
    let masks = catalog_device_masks();
    let cat = load_catalog();

    let (age_seconds, sched_collected, sched_alert) = match &state.scheduler {
        Some(handle) => match handle.snapshot().await {
            Ok(snap) => (
                snap.health.age(snap.now).as_secs(),
                snap.health.collected,
                snap.health.alert,
            ),
            Err(_) => (0, false, None),
        },
        None => (0, false, None),
    };

    let bell_res = state.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, masks)?;
        ns.bell_with(
            owner,
            now,
            age_seconds,
            state.collect_interval_minutes,
            offline_workers,
        )
    });
    let (bell, offline) = match bell_res {
        Ok(b) => b,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let live_rates = state
        .rates
        .as_ref()
        .map(cashpilot_server_jobs::LiveRates::snapshot);
    let Ok(balances) = crate::store_bridge::current_balances(
        &state.store,
        cat,
        live_rates.as_ref(),
        &now.date_naive().to_string(),
    ) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let in_use = compute_eligibility(&state.store, cat, None, None, None, &balances);

    let live_entries = state
        .fleet
        .as_ref()
        .map(|f| f.collector_alerts_snapshot())
        .unwrap_or_default();
    let missing_scope = state
        .fleet
        .as_ref()
        .map(|f| f.missing_bell_snapshot())
        .unwrap_or_default();
    let fleet_collected = state.fleet.as_ref().is_some_and(|f| f.collection_has_run());
    let use_live = state.fleet.is_some() && (fleet_collected || !live_entries.is_empty());

    let signed_in_owner = owner && principal.method == AuthMethod::Session;
    let clip_error = |raw: &str| -> String {
        if raw.chars().count() > 200 {
            let mut t: String = raw.chars().take(200).collect();
            t.push_str("...");
            t
        } else {
            raw.to_owned()
        }
    };

    // A refused login that never gave this server a reading did not expire: it never worked.
    // The whole history counts, because changing a login retires its balances.
    let never_read = |kind: &str, platform: &str, category: Option<&str>| {
        matches!(kind, "" | "collector")
            && category == Some("auth")
            && state
                .store
                .with_connection(|conn| {
                    conn.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM earnings WHERE platform = ?1 AND source = 'server')",
                        [platform],
                        |r| r.get(0),
                    )
                })
                .unwrap_or(false)
    };

    let disabled_slugs: std::collections::BTreeSet<&str> = bell
        .alerts
        .iter()
        .filter(|e| e.kind == "account_disabled")
        .map(|e| e.platform.as_str())
        .collect();

    let mut alerts: Vec<Value> = Vec::new();
    let mut live_collection_entry: Option<Value> = None;

    if use_live {
        for entry in &live_entries {
            let kind = if entry.kind.is_empty() {
                "collector"
            } else {
                entry.kind.as_str()
            };
            if entry.platform == "collection" {
                live_collection_entry = Some(json!({
                    "kind": kind,
                    "platform": "collection",
                    "error": clip_error(&entry.error),
                }));
                continue;
            }
            if !matches!(kind, "collector" | "notice" | "flatline") {
                continue;
            }
            if cat.is_discontinued(&entry.platform) {
                continue;
            }
            if kind == "collector" && disabled_slugs.contains(entry.platform.as_str()) {
                continue;
            }
            let mut row = json!({
                "kind": kind,
                "platform": entry.platform,
                "error": clip_error(&entry.error),
            });
            if let Some(target) = &entry.focus_target {
                row["focus_id"] = json!(focus_id(kind, target));
            }
            if let Some(category) = &entry.category {
                row["category"] = json!(category);
            }
            if never_read(kind, &entry.platform, entry.category.as_deref()) {
                row["never_read"] = json!(true);
            }
            if signed_in_owner && !entry.devices.is_empty() {
                let shown = in_use.link_shown(&entry.platform, cat);
                let devs: Vec<Value> = entry
                    .devices
                    .iter()
                    .map(|d| {
                        json!({
                            "id": d.id,
                            "masked": d.masked,
                            "url": if shown { d.url.as_str() } else { "" },
                        })
                    })
                    .collect();
                row["devices"] = json!(devs);
                row["device_steps"] = json!(entry.device_steps.as_deref().unwrap_or(""));
            }
            alerts.push(row);
        }
    }

    let pending_payouts: Vec<(String, Option<f64>, String)> = match state.store.with_connection(
        |conn| -> rusqlite::Result<Vec<(String, Option<f64>, String)>> {
            let mut stmt = conn.prepare(
                "SELECT platform, amount, COALESCE(currency, '') FROM payouts WHERE confirmed = 0 ORDER BY detected_at DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                let platform = r.get::<_, String>(0)?;
                let amount = match r.get::<_, rusqlite::types::Value>(1)? {
                    rusqlite::types::Value::Real(v) => Some(v),
                    rusqlite::types::Value::Integer(v) => Some(v as f64),
                    _ => None,
                };
                let currency = r.get::<_, String>(2)?;
                Ok((platform, amount, currency))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        },
    ) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("Could not load pending payouts for the alert bell: {err}");
            Vec::new()
        }
    };
    let mut seen_payout_platforms: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();

    let m = messages_for(locale);
    let offline_workers = offline.unwrap_or_default();
    let mut emitted_offline_cids: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();

    for entry in &bell.alerts {
        if use_live
            && matches!(entry.kind.as_str(), "collector" | "notice" | "flatline")
            && entry.platform != "collection"
        {
            continue;
        }
        if entry.platform == "collection"
            && (state.scheduler.is_some() || use_live || live_collection_entry.is_some())
        {
            continue;
        }
        if entry.kind == "payout" {
            // Pending payout prompts are always rebuilt from the `payouts` table.
            continue;
        }
        if matches!(
            entry.kind.as_str(),
            "" | "collector"
                | "account_disabled"
                | "notice"
                | "flatline"
                | "container"
                | "missing"
                | "proxied"
                | "stall"
        ) && alert_service_slug(&entry.kind, &entry.platform, cat)
            .is_some_and(|slug| cat.is_discontinued(&slug))
        {
            continue;
        }
        let error_text = if entry.kind == "worker"
            && let Some(target) = &entry.focus_target
            && let Some((_, since)) = offline_workers.get(target)
        {
            emitted_offline_cids.insert(target.clone());
            m.t("alert.worker.offline_since", &json!({ "since": since }))
        } else {
            entry.error.clone()
        };
        let mut row = json!({
            "kind": entry.kind,
            "platform": entry.platform,
            "error": error_text,
        });
        if let Some(target) = &entry.focus_target {
            row["focus_id"] = json!(focus_id(&entry.kind, target));
        }
        if let Some(category) = &entry.category {
            row["category"] = json!(category);
        }
        if never_read(&entry.kind, &entry.platform, entry.category.as_deref()) {
            row["never_read"] = json!(true);
        }
        if entry.kind == "missing"
            && let Some(scope) = missing_scope.get(&entry.platform)
            && let Some(everywhere) = scope.everywhere
        {
            let svc = cat.get(&entry.platform);
            let name = svc
                .and_then(|s| s.data().get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&entry.platform);
            let boxes: Vec<Value> = scope
                .boxes
                .iter()
                .map(|(wid, bname)| json!({"worker_id": wid, "name": bname}))
                .collect();
            row["everywhere"] = json!(everywhere);
            row["name"] = json!(name);
            row["boxes"] = json!(boxes);
        }
        if entry.kind == "account_disabled" {
            let svc = cat.get(&entry.platform);
            let name = svc
                .and_then(|s| s.data().get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&entry.platform);
            let support_url = if in_use.link_shown(&entry.platform, cat) {
                svc.and_then(|s| s.data().get("support_url"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            } else {
                ""
            };
            row["name"] = json!(name);
            row["support_url"] = json!(support_url);
        }
        alerts.push(row);
    }

    for (cid, (name, last_heartbeat)) in offline_workers {
        if emitted_offline_cids.contains(&cid) {
            continue;
        }
        alerts.push(json!({
            "kind": "worker",
            "platform": name,
            "error": m.t("alert.worker.offline_since", &json!({ "since": last_heartbeat })),
            "focus_id": focus_id("worker", &cid),
        }));
    }
    let fiat_snapshot: Vec<(String, f64)> = state
        .rates
        .as_ref()
        .map(|r| r.snapshot().fiat.into_iter().collect())
        .unwrap_or_default();
    let fiat_refs: Vec<(&str, f64)> = fiat_snapshot
        .iter()
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let payout_rates = cashpilot_payouts::Rates {
        fiat_per_usd: &fiat_refs,
        usd_per_token: &[],
    };
    for (platform, amount, currency) in &pending_payouts {
        if !seen_payout_platforms.insert(platform.clone()) {
            continue;
        }
        let cur = currency.trim();
        let error = match amount {
            Some(val) => {
                let amount_text = payout_rates.format_amount(*val, cur);
                if !cur.is_empty() {
                    m.t(
                        "alert.payout.pending",
                        &json!({"amount": amount_text, "currency": cur}),
                    )
                } else {
                    m.t(
                        "alert.payout.pending_no_unit",
                        &json!({"amount": amount_text}),
                    )
                }
            }
            None => m.t("alert.payout.pending_unknown", &json!({})),
        };
        alerts.push(json!({
            "kind": "payout",
            "platform": platform,
            "error": error,
        }));
    }

    if let Some(alert) = sched_alert {
        let timeout_sec = cashpilot_server_jobs::jobs::collect::collection_timeout_seconds(
            state.collect_interval_minutes,
            std::env::var("CASHPILOT_COLLECT_TIMEOUT")
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok()),
        );
        let msg = match alert {
            cashpilot_scheduler::CollectionAlert::RepeatedSkips(n) => {
                format!("Collection skipped {n} times in a row — previous run still holds the lock")
            }
            cashpilot_scheduler::CollectionAlert::TimedOut => {
                format!(
                    "Collection run timed out after {}s — see server logs",
                    timeout_sec.round() as u64
                )
            }
            cashpilot_scheduler::CollectionAlert::Failed => {
                "Collection run failed — see server logs".to_owned()
            }
            cashpilot_scheduler::CollectionAlert::CouldNotStart => {
                "Collection could not start — see server logs".to_owned()
            }
        };
        alerts.retain(|row| row.get("platform").and_then(Value::as_str) != Some("collection"));
        alerts.push(json!({
            "kind": "collector",
            "platform": "collection",
            "error": clip_error(&msg),
        }));
    } else if state.scheduler.is_none()
        && let Some(col_entry) = live_collection_entry
    {
        alerts.retain(|row| row.get("platform").and_then(Value::as_str) != Some("collection"));
        alerts.push(col_entry);
    }

    // Startup adds caps before disabled accounts, collection failures and activity.
    // Always compute the splice index on `alerts` itself (never `bell.alerts`).
    let caps = proxy_caps(&state.store, locale).unwrap_or_else(|_| {
        eprintln!("Could not derive proxy cap alerts");
        Vec::new()
    });
    let capped = !caps.is_empty();
    let at = alerts
        .iter()
        .position(|row| {
            let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
            let platform = row.get("platform").and_then(Value::as_str).unwrap_or("");
            kind == "account_disabled" || kind.starts_with("activity_") || platform == "collection"
        })
        .unwrap_or(alerts.len());
    alerts.splice(at..at, caps);
    if owner {
        for alert in state.image_updates.alerts() {
            let kind = alert
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("image_update");
            let platform = alert.get("platform").and_then(Value::as_str).unwrap_or("");
            let raw_err = alert.get("error").and_then(Value::as_str).unwrap_or("");
            let error = if raw_err.chars().count() > 200 {
                let mut t: String = raw_err.chars().take(200).collect();
                t.push_str("...");
                t
            } else {
                raw_err.to_owned()
            };
            let mut row = json!({
                "kind": kind,
                "platform": platform,
                "error": error,
            });
            if let Some(target) = alert
                .get("focus_target")
                .or_else(|| alert.get("client_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                row["focus_id"] = json!(focus_id(kind, target));
            }
            if let Some(category) = alert
                .get("category")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                row["category"] = json!(category);
            }
            alerts.push(row);
        }
    }
    let (_, today) = obligations_local(&state.store, now);
    match reminder_bell(&state.store, owner, &in_use, locale, today, now) {
        Ok(reminders) => alerts.extend(reminders),
        Err(err) => eprintln!("Bell: could not check the reminders: {err}"),
    }

    let last_run_age_seconds = if use_live {
        state
            .fleet
            .as_ref()
            .map(|f| f.last_collection_age_secs())
            .unwrap_or(bell.last_run_age_seconds)
    } else {
        bell.last_run_age_seconds
    };
    let stale_limit = (2.5 * f64::from(state.collect_interval_minutes) * 60.0) as u64;
    let collection_stale = if use_live {
        last_run_age_seconds > stale_limit
    } else {
        bell.collection_stale
    };

    (
        StatusCode::OK,
        Json(json!({
            "alerts": alerts,
            "badge_off": bell.badge_off,
            "collected": bell.collected || sched_collected || fleet_collected || capped,
            "last_run_age_seconds": last_run_age_seconds,
            "collection_stale": collection_stale,
        })),
    )
        .into_response()
}

fn env_channels() -> Channels {
    let ntfy = std::env::var("CASHPILOT_NTFY_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let webhook = std::env::var("CASHPILOT_WEBHOOK_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let tg_token = std::env::var("CASHPILOT_TELEGRAM_BOT_TOKEN")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let tg_chat = std::env::var("CASHPILOT_TELEGRAM_CHAT_ID")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    Channels {
        ntfy,
        webhook,
        telegram: tg_token && tg_chat,
    }
}

fn render_notifications_view(
    store: &ServerStore,
    prefs: &cashpilot_notifications::Preferences,
    now: DateTime<Utc>,
    locale: &'static str,
) -> Value {
    let channels = env_channels();
    let (local_owned, _) = obligations_local(store, now);
    let local = local_owned.as_ref().map(|(lt, tz)| (*lt, tz.as_str()));
    let m = messages_for(locale);
    prefs.view(channels, local, |key| m.t(key, &json!({})))
}

/// Port of `app/routers/notifications.py:43-46` (`GET /api/notifications`).
/// Mounted behind `AccessClass::Owner` (`_require_owner`).
async fn get_notifications(State(state): State<CollectorState>, headers: HeaderMap) -> Response {
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let locale = resolve_locale(&headers);
    let masks = catalog_device_masks();
    let prefs = state.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, masks)?;
        ns.preferences()
    });
    match prefs {
        Ok(p) => (
            StatusCode::OK,
            Json(render_notifications_view(&state.store, &p, now, locale)),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// Settings only accept small integers (weekday numbers) and no floats.
// Preserve the distinction Python makes between an out-of-range integer
// and a float, including NaN and infinities. Keep widths for diagnostics.
fn decode_settings_json(mut bytes: Vec<u8>) -> Result<Value, String> {
    let mut i = 0;
    while i < bytes.len() {
        let value_start = i == 0
            || matches!(
                bytes[i - 1],
                b':' | b',' | b'[' | b' ' | b'\t' | b'\n' | b'\r'
            );
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'N' if value_start && bytes[i..].starts_with(b"NaN") => {
                bytes[i..i + 3].copy_from_slice(b"0.0");
                i += 3;
            }
            b'-' if value_start && bytes[i..].starts_with(b"-Infinity") => {
                bytes[i..i + 9].copy_from_slice(b"-0.000000");
                i += 9;
            }
            b'I' if value_start && bytes[i..].starts_with(b"Infinity") => {
                bytes[i..i + 8].copy_from_slice(b"0.000000");
                i += 8;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i - start >= 19
                    && bytes[start] != b'0'
                    && (start == 0 || !matches!(bytes[start - 1], b'.' | b'e' | b'E' | b'+'))
                    && !matches!(bytes.get(i), Some(b'.' | b'e' | b'E'))
                {
                    bytes[start..i].fill(b' ');
                    // Seven is the first invalid weekday in both validators.
                    bytes[start] = b'7';
                }
            }
            _ => i += 1,
        }
    }
    serde_json::from_slice(&bytes)
        .map_err(|err| cashpilot_claims_api::json_decode_error(&bytes, err))
}

/// Port of `app/routers/notifications.py:49-60` (`PUT /api/notifications`).
/// Mounted behind `AccessClass::Owner` (`_require_owner`).
async fn put_notifications(
    State(state): State<CollectorState>,
    Extension(principal): Extension<Principal>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let Ok(bytes) = to_bytes(request.into_body(), 1024 * 1024).await else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "Could not read JSON body" })),
        )
            .into_response();
    };
    let raw = match decode_settings_json(bytes.to_vec()) {
        Ok(value) => value,
        Err(detail) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response();
        }
    };

    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let locale = resolve_locale(&headers);
    let masks = catalog_device_masks();
    let (actor, uid) = if principal.method == AuthMethod::Bearer {
        ("api".to_owned(), 0)
    } else {
        (principal.username.clone(), principal.uid)
    };

    let saved = state.store.with_connection_mut(|conn| {
        let mut ns = NotificationStore::new(conn, masks)?;
        ns.save_preferences(&raw, &actor, uid, now)
    });
    match saved {
        Ok(p) => {
            if let Some(Extension(f)) = fleet {
                f.set_notification_prefs(p.clone());
            }
            (
                StatusCode::OK,
                Json(render_notifications_view(&state.store, &p, now, locale)),
            )
                .into_response()
        }
        Err(StoreError::InvalidSettings(reason)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "detail": reason }))).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

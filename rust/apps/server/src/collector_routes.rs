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
use cashpilot_claims_api::{calendar::Facts, reminders};
use cashpilot_notification_store::{Error as StoreError, Store as NotificationStore};
use cashpilot_notifications::{Channels, DeviceMasks, LocalTime};
use cashpilot_server_auth::{AuthMethod, Principal, Role};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use jiff_collector as jiff;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    deployed::messages_for,
    eligibility::{Eligibility, compute_eligibility},
    live_routes::{catalog_overlay_for, load_catalog, resolve_locale},
};

const TAX_REMINDER_KEY: &str = "tax_export_reminder_done";
const TAX_EXPORT_PAGE: &str = "/payouts#income-export";
const TAX_EXPORT_DOC: &str = "https://github.com/GeiserX/CashPilot/blob/main/docs/tax-export.md";

#[derive(Clone)]
pub(crate) struct CollectorState {
    pub(crate) store: Arc<ServerStore>,
    pub(crate) scheduler: Option<cashpilot_scheduler_runtime::Handle>,
    pub(crate) collect_interval_minutes: u32,
    pub(crate) fixed_now: Option<DateTime<Utc>>,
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
        .ok()
        .flatten()
        .flatten()
        .filter(|s| !s.trim().is_empty());

    let env_tz = std::env::var("TZ").ok().filter(|s| !s.trim().is_empty());

    let resolved_name = owner_tz
        .as_deref()
        .and_then(|name| {
            jiff::tz::TimeZone::get(name)
                .ok()
                .map(|tz| (name.to_owned(), tz))
        })
        .or_else(|| {
            env_tz.as_deref().and_then(|name| {
                jiff::tz::TimeZone::get(name)
                    .ok()
                    .map(|tz| (name.to_owned(), tz))
            })
        });

    if let Some((zone_name, tz)) = resolved_name
        && let Ok(ts) = jiff::Timestamp::from_second(now.timestamp())
    {
        let zoned = ts.to_zoned(tz);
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

fn load_obligation_state(store: &ServerStore) -> reminders::State {
    let mut state: reminders::State = BTreeMap::new();
    let _ = store.with_connection(|conn| -> rusqlite::Result<()> {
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
        for row in rows.flatten() {
            let (slug, rule, anchor_at, anchor_censored, done_for, done_at, snoozed_until, muted) =
                row;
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
    });
    state
}

fn tax_reminder_year(store: &ServerStore, today: NaiveDate) -> Option<i32> {
    if today.month() != 1 {
        return None;
    }
    let done_raw = store.get_config(TAX_REMINDER_KEY).ok().flatten();
    if let Some(raw) = done_raw
        && let Ok(done_on) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        && let Some(jan1) = NaiveDate::from_ymd_opt(today.year(), 1, 1)
        && done_on >= jan1
    {
        return None;
    }
    let year = today.year() - 1;
    let prefix = format!("{year:04}-%");
    let has_income: bool = store
        .with_connection(|conn| {
            let e: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM earnings WHERE date LIKE ?1)",
                    [&prefix],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if e {
                return Ok(true);
            }
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM payouts WHERE confirmed = 1 AND date LIKE ?1)",
                [&prefix],
                |r| r.get(0),
            )
        })
        .unwrap_or(false);
    has_income.then_some(year)
}

/// Port of `app/main.py:12330-12398` (`_reminder_bell`).
fn reminder_bell(
    store: &ServerStore,
    owner: bool,
    in_use: &Eligibility,
    locale: &'static str,
    today: NaiveDate,
) -> Vec<Value> {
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
        let mut state = load_obligation_state(store);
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
        let m = messages_for(locale);
        let _ = store.with_connection(|conn| -> rusqlite::Result<()> {
            let mut stmt = conn.prepare(
                "SELECT slug, paused FROM claim_state \
                 WHERE enabled = 1 AND paused IN ('captcha', 'auth', 'failures') \
                 ORDER BY slug",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows.flatten() {
                let (slug, why) = row;
                if !in_use.claims_in_use.contains(&slug) {
                    continue;
                }
                let Some(svc) = cat.get(&slug) else {
                    continue;
                };
                let name = svc
                    .data()
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&slug);
                let key = format!("claims.paused.{why}");
                let text = m.t(&key, &json!({ "name": name }));
                let url = if in_use.link_shown(&slug, cat) {
                    svc.data()
                        .get("daily_reward")
                        .and_then(|d| d.get("url"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            svc.data()
                                .get("cashout")
                                .and_then(|c| c.get("dashboard_url"))
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("")
                } else {
                    ""
                };
                entries.push(json!({
                    "kind": "reminder",
                    "category": "claim",
                    "platform": name,
                    "error": text,
                    "slug": slug,
                    "url": url,
                }));
            }
            Ok(())
        });
    }

    // 3. Yearly tax export reminder (owner only, January)
    if owner && let Some(year) = tax_reminder_year(store, today) {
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

    entries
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

    let (age_seconds, sched_collected) = match &state.scheduler {
        Some(handle) => match handle.snapshot().await {
            Ok(snap) => (snap.health.age(snap.now).as_secs(), snap.health.collected),
            Err(_) => (0, false),
        },
        None => (0, false),
    };

    let bell_res = state.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, masks)?;
        ns.bell(owner, now, age_seconds, state.collect_interval_minutes)
    });
    let bell = match bell_res {
        Ok(b) => b,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let in_use = compute_eligibility(&state.store, cat, None, None, None);

    let mut alerts: Vec<Value> = bell
        .alerts
        .iter()
        .map(|entry| {
            let mut row = json!({
                "kind": entry.kind,
                "platform": entry.platform,
                "error": entry.error,
            });
            if let Some(target) = &entry.focus_target {
                row["focus_id"] = json!(focus_id(&entry.kind, target));
            }
            if let Some(category) = &entry.category {
                row["category"] = json!(category);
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
            row
        })
        .collect();

    let (_, today) = obligations_local(&state.store, now);
    alerts.extend(reminder_bell(&state.store, owner, &in_use, locale, today));

    // 3.x `app/notify_prefs.py:71` includes `"retention"` in the `collection` group.
    let mut badge_off: Vec<&'static str> = bell.badge_off;
    if badge_off.contains(&"collector") && !badge_off.contains(&"retention") {
        badge_off.push("retention");
        badge_off.sort_unstable();
    }

    (
        StatusCode::OK,
        Json(json!({
            "alerts": alerts,
            "badge_off": badge_off,
            "collected": bell.collected || sched_collected,
            "last_run_age_seconds": bell.last_run_age_seconds,
            "collection_stale": bell.collection_stale,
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

/// Port of `app/routers/notifications.py:49-60` (`PUT /api/notifications`).
/// Mounted behind `AccessClass::Owner` (`_require_owner`).
async fn put_notifications(
    State(state): State<CollectorState>,
    Extension(principal): Extension<Principal>,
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
    let raw: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) if bytes.is_empty() => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Expecting value: line 1 column 1 (char 0)" })),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Invalid JSON" })),
            )
                .into_response();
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
        Ok(p) => (
            StatusCode::OK,
            Json(render_notifications_view(&state.store, &p, now, locale)),
        )
            .into_response(),
        Err(StoreError::InvalidSettings(reason)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "detail": reason }))).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

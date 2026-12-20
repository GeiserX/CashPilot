//! Real `ServerStore` + `Catalog`-backed read routes for services, fleet summary,
//! and latest earnings balances.
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_catalog::{Catalog, Overlay};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::fleet_bridge::{enrollment_state, is_phone_system_info};

fn catalog_dir() -> Option<PathBuf> {
    let candidates = [
        std::env::var_os("CASHPILOT_SERVICES_DIR").map(PathBuf::from),
        Some(PathBuf::from("services")),
    ];
    candidates.into_iter().flatten().find(|dir| dir.is_dir())
}

/// The catalog and the directory it was loaded from (`None` for the bundled services), so
/// the translations come from the same source as the services (3.x reads both from
/// `SERVICES_DIR`, `app/catalog.py:33` and `:1530`).
fn loaded_catalog() -> &'static (Catalog, Option<PathBuf>) {
    static CATALOG: OnceLock<(Catalog, Option<PathBuf>)> = OnceLock::new();
    CATALOG.get_or_init(|| {
        if let Some(dir) = catalog_dir()
            && let Ok(cat) = Catalog::load(&dir)
            && !cat.services().is_empty()
        {
            return (cat, Some(dir));
        }
        let cat = Catalog::load_entries(
            cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
            cashpilot_bundled_assets::ratings_yml(),
        )
        .unwrap_or_default();
        (cat, None)
    })
}

pub(crate) fn load_catalog() -> &'static Catalog {
    &loaded_catalog().0
}

/// The translation overlay for `locale` from the catalog's own source.
fn catalog_overlay(source: Option<&Path>, locale: &str) -> Overlay {
    let bundled = || {
        Overlay::from_bytes(
            locale,
            cashpilot_bundled_assets::catalog_overlay_yml(locale),
        )
    };
    if locale == "en" {
        Overlay::from_bytes("en", None)
    } else if let Some(dir) = source {
        Overlay::load(dir, locale).unwrap_or_else(|_| bundled())
    } else {
        bundled()
    }
}

pub(crate) fn resolve_locale(headers: &HeaderMap) -> &'static str {
    // Match Python's LocaleMiddleware and `demo.rs`: the last field and last
    // `cp-lang` cookie win, exact picker code only (unknown values fall through
    // to Accept-Language rather than fuzzy-matching to "en").
    let last = |name| {
        let value = headers.get_all(name).into_iter().next_back()?;
        Some(match value.to_str() {
            Ok(text) => Cow::Borrowed(text),
            Err(_) => Cow::Owned(value.as_bytes().iter().copied().map(char::from).collect()),
        })
    };
    let cookies = last(header::COOKIE);
    let cookie = cookies.as_deref().and_then(|cookies| {
        cookies.split(';').rev().find_map(|part| {
            let part = part.trim();
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (name == cashpilot_i18n::COOKIE).then(|| value.trim())
        })
    });
    cashpilot_i18n::resolve(None, cookie, last(header::ACCEPT_LANGUAGE).as_deref())
}

async fn not_implemented() -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "detail": "not_implemented_in_rust_yet" })),
    )
        .into_response()
}

#[derive(Clone)]
pub(crate) struct LiveState {
    pub(crate) store: Arc<ServerStore>,
    pub(crate) fixed_now: Option<DateTime<Utc>>,
}

pub(crate) fn routes(store: Arc<ServerStore>, fixed_now: Option<DateTime<Utc>>) -> Router {
    Router::new()
        .route("/api/services", get(list_services))
        .route("/api/services/available", get(not_implemented))
        .route(
            "/api/services/deployed",
            get(crate::deployed::list_deployed_services),
        )
        .route(
            "/api/services/{slug}/drift/ignore",
            post(crate::deployed::post_drift_ignore),
        )
        .route(
            "/api/services/{slug}",
            get(not_implemented).delete(not_implemented),
        )
        .route("/api/compose", get(not_implemented).post(not_implemented))
        .route("/api/compose/{slug}", get(not_implemented))
        .route("/api/fleet/summary", get(get_fleet_summary))
        .route("/api/earnings", get(list_earnings))
        .with_state(LiveState { store, fixed_now })
}

/// Port of `app/main.py:api_list_services` (`GET /api/services`).
/// Returns `[catalog.localized_service(svc, locale) for svc in catalog.get_services()]`,
/// stripping `earnings.monthly_low`, `monthly_high`, and `per`, and adding no extra fields.
async fn list_services(headers: HeaderMap) -> Response {
    let (cat, source) = loaded_catalog();
    let locale = resolve_locale(&headers);
    let overlay = catalog_overlay(source.as_deref(), locale);
    let items: Vec<Value> = cat
        .services()
        .iter()
        .map(|svc| overlay.localized(svc))
        .collect();
    (StatusCode::OK, Json(Value::Array(items))).into_response()
}

/// Python truthiness of a JSON value, as `if a.get("running")` reads it
/// (`app/main.py:16656`): `false`, `null`, `0`, `""`, `[]` and `{}` are false.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Port of `app/main.py:api_fleet_summary` (`GET /api/fleet/summary`).
async fn get_fleet_summary(State(state): State<LiveState>) -> Response {
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let summary = state
        .store
        .with_connection(|conn| -> rusqlite::Result<Value> {
            let mut stmt = conn.prepare(
                "SELECT COALESCE(status, 'offline'), COALESCE(containers, '[]'), \
             COALESCE(apps, '[]'), COALESCE(system_info, '{}'), \
             COALESCE(key_confirmed, 0), key_issued_at FROM workers",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?;
            let mut total_workers = 0usize;
            let mut online_workers = 0usize;
            let mut total_containers = 0usize;
            let mut running_containers = 0usize;
            let mut unreachable_containers = 0usize;
            let mut unreachable_workers = 0usize;
            let mut locked_out_containers = 0usize;
            let mut locked_out_workers = 0usize;
            for row in rows.flatten() {
                let (status, c_raw, a_raw, si_raw, key_confirmed, key_issued_at) = row;
                total_workers += 1;
                let si: Value = serde_json::from_str(&si_raw).unwrap_or(json!({}));
                let is_android = is_phone_system_info(Some(&si));
                let (container_count, running_count) = if is_android {
                    let apps: Value = serde_json::from_str(&a_raw).unwrap_or(json!([]));
                    let arr = apps.as_array();
                    let total = arr.map_or(0, Vec::len);
                    let running = arr.map_or(0, |a| {
                        a.iter()
                            .filter(|item| item.get("running").is_some_and(py_truthy))
                            .count()
                    });
                    (total, running)
                } else {
                    let containers: Value = serde_json::from_str(&c_raw).unwrap_or(json!([]));
                    let arr = containers.as_array();
                    let total = arr.map_or(0, Vec::len);
                    let running = arr.map_or(0, |a| {
                        a.iter()
                            .filter(|c| c.get("status").and_then(Value::as_str) == Some("running"))
                            .count()
                    });
                    (total, running)
                };
                let locked_out =
                    enrollment_state(key_issued_at.as_deref(), key_confirmed != 0, now)
                        == "incomplete";
                if status != "online" {
                    if locked_out {
                        locked_out_workers += 1;
                        locked_out_containers += container_count;
                    } else {
                        unreachable_workers += 1;
                        unreachable_containers += container_count;
                    }
                    continue;
                }
                if locked_out {
                    locked_out_workers += 1;
                }
                online_workers += 1;
                total_containers += container_count;
                running_containers += running_count;
            }
            Ok(json!({
                "total_workers": total_workers,
                "online_workers": online_workers,
                "total_containers": total_containers,
                "running_containers": running_containers,
                "unreachable_containers": unreachable_containers,
                "unreachable_workers": unreachable_workers,
                "locked_out_containers": locked_out_containers,
                "locked_out_workers": locked_out_workers,
            }))
        });
    match summary {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Port of `app/database.py:get_earnings_summary()` (`GET /api/earnings`).
/// Returns the latest balance per platform/currency with no extra query parameters.
pub(crate) const LATEST_BALANCES_SQL: &str = "
    SELECT platform, SUM(balance) AS balance, currency, MAX(date) AS date,
           SUM(CASE WHEN fx_rate_usd>0 THEN balance*fx_rate_usd END) AS priced_usd,
           CASE WHEN COUNT(fx_rate_usd)=COUNT(*) AND MIN(fx_rate_usd)>0 THEN
             COALESCE(SUM(balance*fx_rate_usd)/NULLIF(SUM(balance),0),MAX(fx_rate_usd)) END AS fx_rate_usd
    FROM (
        WITH rules AS (SELECT stream,effective,canonical FROM account_rules), intervals AS (
          SELECT *, LAG(canonical) OVER changes AS prior,
                    LEAD(effective) OVER changes AS until
          FROM rules WINDOW changes AS (PARTITION BY stream ORDER BY effective)
        ), splits AS (
          SELECT prior, json_group_array(DISTINCT effective) AS split_dates
          FROM intervals WHERE prior IS NOT NULL GROUP BY prior
        ), registered AS (
          SELECT e.*, a.id AS stream, r.canonical AS mapped, r.effective AS boundary, s.split_dates,
                 COALESCE(r.canonical, CASE WHEN e.account_id='' THEN 'legacy' ELSE a.id END) AS series,
                 COALESCE(r.prior, CASE WHEN e.account_id='' THEN 'legacy' ELSE a.id END) AS prior_series
          FROM earnings e JOIN source_accounts a USING(platform,source,account_id)
          LEFT JOIN intervals r ON r.stream=a.id AND r.effective<=date('now') AND (r.until IS NULL OR r.until>date('now'))
          LEFT JOIN splits s ON s.prior=r.canonical
          LEFT JOIN (
            SELECT platform,source,MAX(date) AS latest_tagged
            FROM earnings WHERE account_id<>''
            GROUP BY platform, source
          ) t ON t.platform=e.platform AND t.source=e.source
          WHERE a.retired=0 AND (e.account_id<>'' OR t.latest_tagged IS NULL OR e.date>t.latest_tagged)
        ), ranked AS (
          SELECT *, ROW_NUMBER() OVER (PARTITION BY platform, series
              ORDER BY date DESC, CASE WHEN series='legacy' THEN id END DESC,
                       (source='server') DESC, (earned IS NOT NULL) DESC, source, account_id, id DESC) AS rn
          FROM registered
        )
        SELECT * FROM ranked WHERE rn=1
    ) GROUP BY platform, currency ORDER BY platform
";

async fn list_earnings(State(state): State<LiveState>) -> Response {
    let store = &state.store;
    let res = store.with_connection(|conn| -> rusqlite::Result<Vec<Value>> {
        let mut stmt = conn.prepare(LATEST_BALANCES_SQL)?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "platform": r.get::<_, String>(0)?,
                "balance": r.get::<_, f64>(1)?,
                "currency": r.get::<_, String>(2)?,
                "date": r.get::<_, String>(3)?,
                "priced_usd": r.get::<_, Option<f64>>(4)?,
                "fx_rate_usd": r.get::<_, Option<f64>>(5)?,
            }))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    });
    match res {
        Ok(list) => (StatusCode::OK, Json(Value::Array(list))).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Catalog, Overlay, PathBuf, catalog_overlay, py_truthy};
    use serde_json::json;

    #[test]
    fn bundled_catalog_uses_bundled_translations() {
        let cat = Catalog::load_entries(
            cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
            cashpilot_bundled_assets::ratings_yml(),
        )
        .unwrap();
        // An empty services directory has no `_i18n/es.yml`, so reading it renders English.
        let empty = tempfile::tempdir().unwrap();
        let from_empty_dir = Overlay::load(empty.path(), "es").unwrap();
        let chosen = catalog_overlay(None, "es");
        let translated = cat
            .services()
            .iter()
            .filter(|svc| chosen.localized(svc) != from_empty_dir.localized(svc))
            .count();
        assert!(
            translated > 0,
            "bundled services rendered without bundled Spanish"
        );
    }

    #[test]
    fn android_running_flag_counts_like_3x() {
        for running in [json!(true), json!(1), json!(2.5), json!("yes"), json!([0])] {
            assert!(py_truthy(&running), "{running}");
        }
        for idle in [
            json!(false),
            json!(null),
            json!(0),
            json!(0.0),
            json!(""),
            json!({}),
        ] {
            assert!(!py_truthy(&idle), "{idle}");
        }
    }
}

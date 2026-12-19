//! Live `ServerStore`-backed bridges for earnings, config, workers, and verified Caller forwarding.
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, Path, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use cashpilot_earnings::{Day, Reading, Stream};
use cashpilot_earnings_api::{Context as EarningsContext, Snapshot as EarningsSnapshot};
use cashpilot_pricing::Rates;
use cashpilot_server_auth::{AuthMethod, Principal, Role};
use cashpilot_store_server::{ServerStore, is_secret_config_key};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::fleet_bridge::{enrollment_state, known_catalog_slugs};

/// Exact collector argument table from `app/collectors/__init__.py:_COLLECTOR_ARGS`.
const COLLECTOR_ARGS: &[(&str, &[&str])] = &[
    ("anyone-protocol", &["fingerprints"]),
    ("honeygain", &["email", "password"]),
    ("earnapp", &["oauth_token"]),
    ("iproyal", &["email", "password"]),
    ("mysterium", &["email", "password"]),
    ("storj", &["?api_url"]),
    ("traffmonetizer", &["token"]),
    ("repocket", &["email", "password"]),
    ("proxyrack", &["api_key"]),
    ("bitping", &["email", "password"]),
    ("earnfm", &["email", "password"]),
    ("idlepay", &["email", "password"]),
    ("packetstream", &["auth_token"]),
    ("grass", &["access_token"]),
    (
        "bytelixir",
        &["session_cookie", "?remember_web", "?xsrf_token"],
    ),
    ("salad", &["auth_cookie"]),
    ("ocean", &["address"]),
    ("supportxmr", &["address"]),
    ("herominers-kas", &["address"]),
    ("2miners-etc", &["address"]),
    ("unmineable", &["address", "coin"]),
];

/// Supported fiat currencies from `app/exchange_rates.py:FRANKFURTER_CURRENCIES`.
const FRANKFURTER_CURRENCIES: &[&str] = &[
    "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "IDR", "ILS",
    "INR", "ISK", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON", "SEK", "SGD",
    "THB", "TRY", "USD", "ZAR",
];

fn collector_args_for(slug: &str) -> Option<&'static [&'static str]> {
    COLLECTOR_ARGS
        .iter()
        .find(|(s, _)| *s == slug)
        .map(|(_, args)| *args)
}

pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Build an immutable `cashpilot_earnings_api::Snapshot` from the live SQLite `earnings` table.
pub(crate) fn load_earnings_snapshot(store: &ServerStore) -> Option<Arc<EarningsSnapshot>> {
    let (readings, active_services, rates, payout_rows) = store.with_connection(|conn| {
        let mut readings: Vec<(Stream, Reading)> = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT platform, date, balance, currency, fx_rate_usd, earned, COALESCE(source, 'server') \
             FROM earnings ORDER BY date, id",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, String>(6)?,
            ))
        }) {
            for (platform, date_str, balance, currency, fx_rate, earned, source) in rows.flatten() {
                if let Ok(naive) = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d")
                    && let Ok(stream) = Stream::new(&platform, &source, None)
                {
                    let day: Day = naive
                        .and_hms_opt(0, 0, 0)
                        .expect("midnight")
                        .and_utc()
                        .timestamp()
                        .div_euclid(86_400);
                    readings.push((
                        stream,
                        Reading {
                            day,
                            balance,
                            currency,
                            earned,
                            fx_rate_usd: fx_rate,
                        },
                    ));
                }
            }
        }

        // Count active (running) services from worker heartbeats (`app/main.py:11486-11490`).
        let mut active: usize = 0;
        if let Ok(mut wstmt) = conn.prepare(
            "SELECT COALESCE(containers, '[]'), COALESCE(apps, '[]'), COALESCE(system_info, '{}') \
             FROM workers",
        ) && let Ok(wrows) = wstmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            for (c_raw, a_raw, si_raw) in wrows.flatten() {
                let si: Value = serde_json::from_str(&si_raw).unwrap_or(json!({}));
                if is_android_info(&si) {
                    if let Ok(Value::Array(apps)) = serde_json::from_str::<Value>(&a_raw) {
                        active += apps
                            .iter()
                            .filter(|a| a.get("running").and_then(Value::as_bool) == Some(true))
                            .count();
                    }
                } else if let Ok(Value::Array(containers)) = serde_json::from_str::<Value>(&c_raw) {
                    active += containers
                        .iter()
                        .filter(|c| c.get("status").and_then(Value::as_str) == Some("running"))
                        .count();
                }
            }
        }

        let mut rate_map: BTreeMap<String, f64> = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare("SELECT currency, usd_rate FROM exchange_rates")
            && let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
        {
            for (cur, val) in rows.flatten() {
                if val.is_finite() && val > 0.0 {
                    rate_map.insert(cur, val);
                }
            }
        }

        let mut payout_rows: Vec<(f64, String, Option<f64>, bool)> = Vec::new();
        if let Ok(mut pstmt) = conn.prepare(
            "SELECT amount, currency, fx_rate_usd, COALESCE(confirmed, 0) FROM payouts WHERE confirmed = 1",
        ) && let Ok(prows) = pstmt.query_map([], |r| {
            Ok((
                r.get::<_, f64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<f64>>(2)?,
                r.get::<_, i64>(3)? != 0,
            ))
        }) {
            payout_rows.extend(prows.flatten());
        }

        (
            readings,
            active,
            Rates {
                fiat: BTreeMap::new(),
                crypto_usd: rate_map,
            },
            payout_rows,
        )
    });

    let payouts: Vec<cashpilot_payouts::Payout<'_>> = payout_rows
        .iter()
        .map(
            |(amount, currency, fx_rate_usd, confirmed)| cashpilot_payouts::Payout {
                amount: *amount,
                currency: currency.as_str(),
                fx_rate_usd: *fx_rate_usd,
                confirmed: *confirmed,
            },
        )
        .collect();

    let ctx = EarningsContext {
        services: BTreeMap::new(),
        rates,
        active_services: Some(active_services),
        payouts: Some(&payouts),
    };
    EarningsSnapshot::new(&readings, ctx).ok().map(Arc::new)
}

/// Forward the verified `Principal` (set by `enforce_server_auth`) into the `Caller`
/// extension types expected by every mounted API crate.
pub(crate) async fn inject_verified_callers(mut request: Request, next: Next) -> Response {
    let exts = request.extensions_mut();
    exts.remove::<cashpilot_preferences_api::Caller>();
    exts.remove::<cashpilot_reading_health::Caller>();
    exts.remove::<cashpilot_payout_api::Caller>();
    exts.remove::<cashpilot_income_api::Caller>();
    exts.remove::<cashpilot_notification_api::Caller>();
    exts.remove::<cashpilot_net_earnings::Caller>();

    if let Some(principal) = request.extensions().get::<Principal>().cloned() {
        let role = principal.role.as_str().to_owned();
        let exts = request.extensions_mut();
        exts.insert(cashpilot_preferences_api::Caller {
            uid: principal.uid,
            role,
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_reading_health::Caller::Reader,
            Role::Fleet => cashpilot_reading_health::Caller::Fleet,
            Role::Viewer => cashpilot_reading_health::Caller::Viewer,
            Role::Writer => cashpilot_reading_health::Caller::Writer,
            Role::Owner if principal.method == AuthMethod::Bearer => {
                cashpilot_reading_health::Caller::Admin
            }
            Role::Owner => cashpilot_reading_health::Caller::Owner,
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_payout_api::Caller::Reader,
            Role::Fleet => cashpilot_payout_api::Caller::Fleet,
            Role::Viewer => cashpilot_payout_api::Caller::Viewer,
            Role::Writer => cashpilot_payout_api::Caller::Writer,
            Role::Owner => cashpilot_payout_api::Caller::Owner,
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_income_api::Caller::Reader,
            Role::Fleet => cashpilot_income_api::Caller::Fleet,
            Role::Viewer => cashpilot_income_api::Caller::Viewer,
            Role::Writer => cashpilot_income_api::Caller::Writer,
            Role::Owner if principal.method == AuthMethod::Bearer => {
                cashpilot_income_api::Caller::Admin
            }
            Role::Owner => cashpilot_income_api::Caller::Owner {
                uid: principal.uid,
                name: "owner",
            },
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_notification_api::Caller::Reader,
            Role::Fleet => cashpilot_notification_api::Caller::Fleet,
            Role::Viewer => cashpilot_notification_api::Caller::Viewer,
            Role::Writer => cashpilot_notification_api::Caller::Writer,
            Role::Owner if principal.method == AuthMethod::Bearer => {
                cashpilot_notification_api::Caller::Admin
            }
            Role::Owner => cashpilot_notification_api::Caller::Owner {
                uid: principal.uid,
                name: "owner",
            },
        });
        exts.insert(match principal.role {
            Role::Reader => cashpilot_net_earnings::Caller::Reader,
            Role::Fleet => cashpilot_net_earnings::Caller::Fleet,
            Role::Viewer => cashpilot_net_earnings::Caller::Viewer,
            Role::Writer => cashpilot_net_earnings::Caller::Writer,
            Role::Owner => cashpilot_net_earnings::Caller::Owner,
        });
    }
    next.run(request).await
}

/// Real `ServerStore`-backed `/api/config` and `/api/config/{slug}` routes (matching `app/main.py`).
pub(crate) fn config_routes(store: Arc<ServerStore>) -> Router {
    Router::new()
        .route("/api/config", get(get_config).post(post_config))
        .route("/api/config/{slug}", delete(delete_config_slug))
        .with_state(store)
}

/// Port of `app/database.py:get_config_masked` (`app/main.py:15144`).
/// Returns non-secret values plus `_secrets: {secret_key: bool}` with NO secret values.
async fn get_config(State(store): State<Arc<ServerStore>>) -> Response {
    let res = store.with_connection(|conn| -> rusqlite::Result<Value> {
        let mut stmt = conn.prepare("SELECT key, value FROM config ORDER BY key")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Map::new();
        let mut secrets_set = Map::new();
        for row in rows.flatten() {
            let (key, val) = row;
            if is_secret_config_key(&key) {
                secrets_set.insert(key, Value::Bool(!val.is_empty()));
            } else {
                out.insert(key, Value::String(val));
            }
        }
        out.insert("_secrets".to_owned(), Value::Object(secrets_set));
        Ok(Value::Object(out))
    });
    match res {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct ExpectedTariff {
    price: String,
    currency: String,
}

#[derive(Deserialize)]
struct ConfigUpdate {
    data: BTreeMap<String, String>,
    #[serde(default)]
    expected_tariff: Option<ExpectedTariff>,
}

fn parse_heat_months(raw: Option<&str>) -> Option<Vec<u8>> {
    let s = raw.unwrap_or("");
    let tokens: Vec<&str> = s.split(',').map(str::trim).collect();
    if !tokens.iter().any(|t| !t.is_empty()) {
        return None;
    }
    let mut out = Vec::new();
    for tok in tokens {
        if tok.is_empty() || !tok.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let m: u8 = tok.parse().ok()?;
        if !(1..=12).contains(&m) {
            return None;
        }
        out.push(m);
    }
    Some(out)
}

/// Port of `app/main.py:_refuse_heat_without_months`.
fn refuse_heat_without_months(
    sanitized: &BTreeMap<String, String>,
    before: &BTreeMap<String, String>,
) -> Result<(), Response> {
    let mut merged = before.clone();
    for (k, v) in sanitized {
        merged.insert(k.clone(), v.clone());
    }
    for key in sanitized.keys() {
        let prefix = if let Some(p) = key.strip_suffix("_heat_months") {
            p
        } else if let Some(p) = key.strip_suffix("_heat") {
            p
        } else {
            continue;
        };
        let valid_prefix = (prefix.starts_with("worker_") && prefix.len() > "worker_".len())
            || (prefix.starts_with("power_device_") && prefix.len() > "power_device_".len());
        if !valid_prefix {
            continue;
        }
        let source = merged
            .get(&format!("{prefix}_heat"))
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if source.is_empty() || source == "none" {
            continue;
        }
        let months = merged
            .get(&format!("{prefix}_heat_months"))
            .map(String::as_str);
        if parse_heat_months(months).is_none() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Pick the months you heat." })),
            )
                .into_response());
        }
    }
    Ok(())
}

fn sanitize_credential(value: &str) -> String {
    let mut v = value.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        v = &v[1..v.len() - 1];
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        v = &v[1..v.len() - 1];
    }
    if v.contains("%3D")
        || v.contains("%3d")
        || v.contains("%2F")
        || v.contains("%2f")
        || v.contains("%2B")
        || v.contains("%2b")
    {
        return percent_decode_str(v);
    }
    v.to_owned()
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_three_upper_ascii(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase())
}

fn tariff_currency_code(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed {
        "€" => "EUR".to_owned(),
        "£" => "GBP".to_owned(),
        other => other.to_ascii_uppercase(),
    }
}

fn check_upgrade_modes(data: &mut BTreeMap<String, String>) -> Result<(), Response> {
    let keys: Vec<String> = data
        .keys()
        .filter(|k| k.starts_with("worker_") && k.ends_with("_upgrade_mode"))
        .cloned()
        .collect();
    for key in keys {
        let mode = data
            .get(&key)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if mode != "announce" && mode != "managed" {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Invalid upgrade mode; expected 'announce' or 'managed'" })),
            )
                .into_response());
        }
        data.insert(key, mode);
    }
    Ok(())
}

fn check_power_currency(data: &mut BTreeMap<String, String>) -> Result<(), Response> {
    let Some(raw) = data.get("power_currency").cloned() else {
        return Ok(());
    };
    let code = tariff_currency_code(&raw);
    if !code.is_empty()
        && (!is_three_upper_ascii(&code) || !FRANKFURTER_CURRENCIES.contains(&code.as_str()))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": format!("Unsupported power currency: {}", raw.trim()) })),
        )
            .into_response());
    }
    data.insert("power_currency".to_owned(), code);
    Ok(())
}

fn pair_rent_currencies(data: &mut BTreeMap<String, String>) -> Result<(), Response> {
    let cur_keys: Vec<String> = data
        .keys()
        .filter(|k| k.starts_with("worker_") && k.ends_with("_rent_currency"))
        .cloned()
        .collect();
    for key in cur_keys {
        let code = data
            .get(&key)
            .map(|s| s.trim().to_ascii_uppercase())
            .unwrap_or_default();
        if !code.is_empty() && !is_three_upper_ascii(&code) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "Rent currency must be a 3-letter ISO code" })),
            )
                .into_response());
        }
        data.insert(key, code);
    }
    let rent_keys: Vec<String> = data
        .keys()
        .filter(|k| k.starts_with("worker_") && k.ends_with("_rent"))
        .cloned()
        .collect();
    for key in rent_keys {
        if data.get(&key).is_some_and(|v| v.trim().is_empty()) {
            data.insert(format!("{key}_currency"), String::new());
        }
    }
    Ok(())
}

fn clean_ip_check_mode(raw: &str) -> Result<String, Response> {
    let mode = raw.trim().to_ascii_lowercase();
    match mode.as_str() {
        "off" | "local" | "online" => Ok(mode),
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "Invalid IP check mode" })),
        )
            .into_response()),
    }
}

/// Port of `app/main.py:api_set_config` (`app/main.py:15286-15383`).
async fn post_config(State(store): State<Arc<ServerStore>>, body: Bytes) -> Response {
    let Ok(parsed) = serde_json::from_slice::<ConfigUpdate>(&body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };

    // Check upgrade modes BEFORE credential sanitization (which strips quotes).
    let mut raw_check = parsed.data.clone();
    if let Err(resp) = check_upgrade_modes(&mut raw_check) {
        return resp;
    }

    let mut sanitized: BTreeMap<String, String> = parsed
        .data
        .into_iter()
        .map(|(k, v)| (k, sanitize_credential(&v)))
        .collect();

    if let Some(mode_val) = sanitized.get("ip_check_mode").cloned() {
        match clean_ip_check_mode(&mode_val) {
            Ok(cleaned) => {
                sanitized.insert("ip_check_mode".to_owned(), cleaned);
            }
            Err(resp) => return resp,
        }
    }

    let before: BTreeMap<String, String> = store.with_connection(|conn| {
        let mut out = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare("SELECT key, value FROM config")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v) in rows.flatten() {
                out.insert(k, v);
            }
        }
        out
    });

    if let Err(resp) = pair_rent_currencies(&mut sanitized) {
        return resp;
    }
    if let Err(resp) = check_power_currency(&mut sanitized) {
        return resp;
    }
    if let Err(resp) = check_upgrade_modes(&mut sanitized) {
        return resp;
    }
    if let Err(resp) = refuse_heat_without_months(&sanitized, &before) {
        return resp;
    }

    let clears_tariff = sanitized.get("power_price_per_kwh").map(String::as_str) == Some("")
        && sanitized
            .get("electricity_price_per_kwh")
            .map(String::as_str)
            == Some("");
    let checks_tariff = parsed.expected_tariff.is_some()
        && (sanitized.is_empty()
            || sanitized.contains_key("power_price_per_kwh")
            || sanitized.contains_key("electricity_price_per_kwh")
            || sanitized.contains_key("power_currency"));

    // End import login waits for any collector slug whose credentials are saved here.
    let end_wait_slugs: Vec<&str> = COLLECTOR_ARGS
        .iter()
        .map(|(slug, _)| *slug)
        .filter(|slug| {
            let prefix = format!("{slug}_");
            sanitized.keys().any(|k| k.starts_with(&prefix))
        })
        .collect();

    let mut response_json = json!({ "status": "saved" });
    if clears_tariff || checks_tariff {
        let tx_out = store.with_connection_mut(|conn| -> rusqlite::Result<Value> {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let inner = (|| -> rusqlite::Result<Value> {
                let mut stored_tariff: BTreeMap<String, String> = BTreeMap::new();
                let mut stmt = conn.prepare(
                    "SELECT key, value FROM config WHERE key IN \
                     ('power_price_per_kwh', 'electricity_price_per_kwh', 'power_currency')",
                )?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for row in rows.flatten() {
                    stored_tariff.insert(row.0, row.1);
                }
                let price = stored_tariff
                    .get("power_price_per_kwh")
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        stored_tariff
                            .get("electricity_price_per_kwh")
                            .filter(|s| !s.is_empty())
                    })
                    .cloned()
                    .unwrap_or_default();
                let currency = stored_tariff
                    .get("power_currency")
                    .cloned()
                    .unwrap_or_default();
                if let Some(ref exp) = parsed.expected_tariff
                    && (exp.price != price || exp.currency != currency)
                {
                    return Ok(json!({
                        "status": "conflict",
                        "power_price_per_kwh": price,
                        "power_currency": currency,
                        "saved": false,
                    }));
                }
                for (k, v) in &sanitized {
                    let stored_val = if is_secret_config_key(k) && !v.is_empty() {
                        store
                            .fernet()
                            .encrypt_value(v)
                            .unwrap_or_else(|_| v.clone())
                    } else {
                        v.clone()
                    };
                    conn.execute(
                        "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now')) \
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')",
                        rusqlite::params![k, stored_val],
                    )?;
                }
                for slug in &end_wait_slugs {
                    let removed_key = format!("_removed_{slug}");
                    let wait_key = format!("_import_waiting:{slug}");
                    conn.execute(
                        "DELETE FROM config WHERE key = ?1 AND EXISTS (SELECT 1 FROM config WHERE key = ?2)",
                        rusqlite::params![&removed_key, &wait_key],
                    )?;
                    conn.execute("DELETE FROM config WHERE key = ?1", [&wait_key])?;
                }
                let mut updated = stored_tariff;
                for (k, v) in &sanitized {
                    updated.insert(k.clone(), v.clone());
                }
                let cleared = !price.is_empty()
                    && updated
                        .get("power_price_per_kwh")
                        .is_none_or(String::is_empty)
                    && updated
                        .get("electricity_price_per_kwh")
                        .is_none_or(String::is_empty);
                Ok(json!({ "status": if cleared { "cleared" } else { "saved" } }))
            })();
            match inner {
                Ok(val) => {
                    if val.get("status").and_then(Value::as_str) == Some("conflict") {
                        let _ = conn.execute_batch("ROLLBACK");
                    } else {
                        conn.execute_batch("COMMIT")?;
                    }
                    Ok(val)
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        });
        match tx_out {
            Ok(val) => {
                if val.get("status").and_then(Value::as_str) == Some("conflict")
                    || sanitized.is_empty()
                {
                    return (StatusCode::OK, Json(val)).into_response();
                }
                response_json = val;
            }
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        for (k, v) in &sanitized {
            if store.set_config(k, v).is_err() {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
        if !end_wait_slugs.is_empty() {
            let _ = store.with_connection_mut(|conn| -> rusqlite::Result<()> {
                for slug in &end_wait_slugs {
                    let removed_key = format!("_removed_{slug}");
                    let wait_key = format!("_import_waiting:{slug}");
                    conn.execute(
                        "DELETE FROM config WHERE key = ?1 AND EXISTS (SELECT 1 FROM config WHERE key = ?2)",
                        rusqlite::params![&removed_key, &wait_key],
                    )?;
                    conn.execute("DELETE FROM config WHERE key = ?1", [&wait_key])?;
                }
                Ok(())
            });
        }
    }

    // Auto-create "external" deployment rows for touched services whose required collector
    // credentials are now complete in the merged config (`app/main.py:15346-15377`).
    let merged: BTreeMap<String, String> = store.with_connection(|conn| {
        let mut out = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare("SELECT key, value FROM config")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v) in rows.flatten() {
                out.insert(k, v);
            }
        }
        out
    });
    let removed: HashSet<&str> = merged
        .keys()
        .filter_map(|k| k.strip_prefix("_removed_"))
        .collect();
    let known = known_catalog_slugs();
    for (slug, args) in COLLECTOR_ARGS {
        let prefix = format!("{slug}_");
        if !sanitized.keys().any(|k| k.starts_with(&prefix)) {
            continue;
        }
        // Re-add a removed service only if one of its values changed or a secret was supplied.
        if removed.contains(slug)
            && !sanitized.iter().any(|(k, v)| {
                k.starts_with(&prefix)
                    && !v.is_empty()
                    && (before.get(k) != Some(v) || is_secret_config_key(k))
            })
        {
            continue;
        }
        if !known.is_empty() && !known.contains(*slug) {
            continue;
        }
        let required: Vec<&str> = args
            .iter()
            .copied()
            .filter(|a| !a.starts_with('?'))
            .collect();
        let complete = !required.is_empty()
            && required.iter().all(|arg| {
                let key = format!("{slug}_{arg}");
                merged.get(&key).is_some_and(|v| !v.trim().is_empty())
            });
        if complete {
            store.with_connection(|conn| {
                let exists = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM deployments WHERE slug = ?1)",
                        [slug],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap_or(0)
                    != 0;
                if !exists {
                    let _ = conn.execute(
                        "INSERT INTO deployments (slug, container_id, status) VALUES (?1, '', 'external')",
                        [slug],
                    );
                }
            });
        }
    }

    (StatusCode::OK, Json(response_json)).into_response()
}

/// Port of `app/main.py:api_clear_service_config` (`app/main.py:15427-15480`).
/// Deletes only the service's known collector keys (+ signup_bonus + import_waiting),
/// never `LIKE '{slug}_%'`, and returns 404 for unknown slugs.
async fn delete_config_slug(
    State(store): State<Arc<ServerStore>>,
    Path(slug): Path<String>,
) -> Response {
    let Some(arg_keys) = collector_args_for(&slug) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Unknown service" })),
        )
            .into_response();
    };

    let mut config_keys: Vec<String> = arg_keys
        .iter()
        .map(|a| format!("{slug}_{}", a.trim_start_matches('?')))
        .collect();
    config_keys.push(format!("{slug}_signup_bonus"));
    config_keys.push(format!("_import_waiting_{slug}"));

    let res = store.with_connection_mut(|conn| -> rusqlite::Result<()> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let tx = (|| -> rusqlite::Result<()> {
            for key in &config_keys {
                conn.execute("DELETE FROM config WHERE key = ?1", [key])?;
            }
            let status: Option<String> = conn
                .query_row(
                    "SELECT status FROM deployments WHERE slug = ?1",
                    [&slug],
                    |r| r.get(0),
                )
                .ok();
            if status.as_deref() == Some("external") {
                conn.execute("DELETE FROM deployments WHERE slug = ?1", [&slug])?;
            }
            Ok(())
        })();
        match tx {
            Ok(()) => conn.execute_batch("COMMIT"),
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    });

    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "status": "cleared" }))).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Real `ServerStore`-backed `/api/workers` directory routes for companion calls.
#[derive(Clone)]
struct WorkerDirectoryState {
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
}

pub(crate) fn worker_directory_routes(
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
) -> Router {
    Router::new()
        .route("/api/workers", get(list_workers))
        .route(
            "/api/workers/{worker_id}",
            get(get_worker).delete(delete_worker),
        )
        .with_state(WorkerDirectoryState { store, fixed_now })
}

fn strip_miner_pool_user(system_info: &mut Value, show_pool_user: bool) {
    if show_pool_user {
        return;
    }
    if let Some(devices) = system_info
        .as_object_mut()
        .and_then(|si| si.get_mut("miners"))
        .and_then(Value::as_object_mut)
        .and_then(|m| m.get_mut("devices"))
        .and_then(Value::as_array_mut)
    {
        for dev in devices {
            if let Some(obj) = dev.as_object_mut() {
                obj.insert("pool_user".to_owned(), Value::Null);
            }
        }
    }
}

fn is_android_info(si: &Value) -> bool {
    crate::fleet_bridge::is_phone_system_info(Some(si))
}

fn is_desktop_info(si: &Value) -> bool {
    si.get("device_type").and_then(Value::as_str) == Some("desktop")
}

/// Release version matching `app/version.py:current()` (`CASHPILOT_VERSION` or `"dev"`).
fn current_release_version() -> String {
    std::env::var("CASHPILOT_VERSION")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dev".to_owned())
}

fn is_ascii_release_digits(part: &str) -> bool {
    !part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit())
}

fn is_release_str(text: &str) -> bool {
    !text.is_empty() && text != "dev" && text != "latest"
}

fn version_series(raw: &str) -> Option<String> {
    let text = raw.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    if !is_release_str(text) {
        return None;
    }
    let mut parts = text.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    if !is_ascii_release_digits(major) || !is_ascii_release_digits(minor) {
        return None;
    }
    Some(format!("{major}.{minor}"))
}

fn has_clean_release_tuple(raw: &str) -> bool {
    let text = raw.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    if !is_release_str(text) {
        return false;
    }
    let parts: Vec<&str> = text.split('.').collect();
    !parts.is_empty() && parts.iter().all(|p| is_ascii_release_digits(p))
}

/// Port of `app/version.py:skewed`: compares `MAJOR.MINOR` release series only
/// when both sides are clean releases.
fn versions_skewed(reference: Option<&str>, worker_ver: Option<&str>) -> bool {
    let (Some(r), Some(w)) = (reference, worker_ver) else {
        return false;
    };
    let (Some(rs), Some(ws)) = (version_series(r), version_series(w)) else {
        return false;
    };
    if !has_clean_release_tuple(r) || !has_clean_release_tuple(w) {
        return false;
    }
    rs != ws
}

const PRIVATE_HOSTS_TEXT: &str = "localhost, a LAN, link-local or Tailscale IP (10.x.x.x, 172.16-31.x.x, 192.168.x.x, 169.254.x.x, 100.64-127.x.x, or IPv6 fc00::/7 or fe80::/10), a single-label name such as cashpilot-ui, or a name under .local, .lan, .home.arpa, .internal or .ts.net";
const PRIVATE_SUFFIXES: &[&str] = &[".local", ".lan", ".home.arpa", ".internal", ".ts.net"];

fn cleartext_allowed_host(raw_host: &str) -> bool {
    let host = raw_host
        .to_ascii_lowercase()
        .strip_prefix('[')
        .unwrap_or(&raw_host.to_ascii_lowercase())
        .to_owned();
    let host = host.strip_suffix(']').unwrap_or(&host);
    let host = host.trim_end_matches('.');
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b':' | b'-'))
    {
        return false;
    }
    if host == "localhost" {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let normalized = match ip {
            std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => std::net::IpAddr::V4(v4),
                None => std::net::IpAddr::V6(v6),
            },
            v4 => v4,
        };
        return match normalized {
            std::net::IpAddr::V4(v4) => {
                let o = v4.octets();
                o[0] == 127
                    || o[0] == 10
                    || (o[0] == 172 && (16..=31).contains(&o[1]))
                    || (o[0] == 192 && o[1] == 168)
                    || (o[0] == 169 && o[1] == 254)
                    || (o[0] == 100 && (64..=127).contains(&o[1]))
            }
            std::net::IpAddr::V6(v6) => {
                let s = v6.segments();
                v6.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
            }
        };
    }
    if host.contains('.') {
        return PRIVATE_SUFFIXES
            .iter()
            .any(|sfx| host.ends_with(sfx) && host.len() > sfx.len());
    }
    if host.contains(':') {
        return false;
    }
    let is_numeric = host.bytes().all(|b| b.is_ascii_digit())
        || host
            .strip_prefix("0x")
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_hexdigit()));
    !is_numeric
}

/// Port of `app/worker_proxy.py:plain_http_refusal` + `app/cleartext.py`.
fn plain_http_refusal(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return Some(
            "This worker's address cannot be parsed, so CashPilotClub sends it nothing.".to_owned(),
        );
    };
    let scheme = parsed.scheme();
    if !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let host = parsed.host_str().unwrap_or("");
    if !host.is_empty() && cleartext_allowed_host(host) {
        return None;
    }
    let display_host = if host.is_empty() { "(no host)" } else { host };
    Some(format!(
        "This worker's address is plain http:// to {display_host}, which is not a private address, \
         so CashPilotClub sends it nothing: its key would cross the internet unencrypted. On that \
         worker, set CASHPILOT_WORKER_URL to an https:// address, or to an http:// address on your \
         own network: {PRIVATE_HOSTS_TEXT}."
    ))
}

fn worker_upgrade_lock(si: &Value) -> Option<bool> {
    let features = si.get("features")?.as_array()?;
    let has_flag = features.iter().any(|f| f.as_str() == Some("upgrade_lock"));
    if !has_flag {
        return None;
    }
    si.get("upgrade_lock").and_then(Value::as_bool)
}

struct WorkerRow {
    id: i64,
    name: String,
    url: String,
    client_id: String,
    status: String,
    last_heartbeat: Option<String>,
    containers_raw: String,
    apps_raw: String,
    system_info_raw: String,
    key_confirmed: i64,
    key_issued_at: Option<String>,
    registered_at: Option<String>,
}

fn build_worker_json(
    row: WorkerRow,
    config: &BTreeMap<String, String>,
    show_pool_user: bool,
    include_fleet_fields: bool,
    now: DateTime<Utc>,
) -> Value {
    let containers: Value = serde_json::from_str(&row.containers_raw).unwrap_or(json!([]));
    let apps: Value = serde_json::from_str(&row.apps_raw).unwrap_or(json!([]));
    let mut system_info: Value = serde_json::from_str(&row.system_info_raw).unwrap_or(json!({}));
    strip_miner_pool_user(&mut system_info, show_pool_user);

    let android = is_android_info(&system_info);
    let (container_count, running_count) = if android {
        let arr = apps.as_array();
        let total = arr.map_or(0, Vec::len);
        let running = arr.map_or(0, |a| {
            a.iter()
                .filter(|item| item.get("running").and_then(Value::as_bool) == Some(true))
                .count()
        });
        (total, running)
    } else {
        let arr = containers.as_array();
        let total = arr.map_or(0, Vec::len);
        let running = arr.map_or(0, |a| {
            a.iter()
                .filter(|item| item.get("status").and_then(Value::as_str) == Some("running"))
                .count()
        });
        (total, running)
    };

    let enrollment = enrollment_state(row.key_issued_at.as_deref(), row.key_confirmed != 0, now);
    let locked_out = enrollment == "incomplete";

    let mut obj = Map::new();
    obj.insert("id".to_owned(), json!(row.id));
    obj.insert("name".to_owned(), json!(row.name));
    obj.insert("url".to_owned(), json!(row.url));
    obj.insert("client_id".to_owned(), json!(row.client_id));
    obj.insert("status".to_owned(), json!(row.status));
    obj.insert("last_heartbeat".to_owned(), json!(row.last_heartbeat));
    obj.insert("containers".to_owned(), containers);
    obj.insert("apps".to_owned(), apps);
    obj.insert("system_info".to_owned(), system_info.clone());
    obj.insert("container_count".to_owned(), json!(container_count));
    obj.insert("running_count".to_owned(), json!(running_count));
    obj.insert("key_confirmed".to_owned(), json!(row.key_confirmed));
    obj.insert("key_issued_at".to_owned(), json!(row.key_issued_at));
    obj.insert("registered_at".to_owned(), json!(row.registered_at));
    obj.insert("enrollment".to_owned(), json!(enrollment));
    obj.insert("locked_out".to_owned(), json!(locked_out));

    if include_fleet_fields {
        let ui_version = current_release_version();
        let worker_ver = system_info.get("version").and_then(Value::as_str);
        let reference: Option<&str> = if android || is_desktop_info(&system_info) {
            None
        } else {
            Some(ui_version.as_str())
        };
        let upgrade_mode = if row.client_id.is_empty() {
            "announce"
        } else if config
            .get(&format!("worker_{}_upgrade_mode", row.client_id))
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("managed"))
        {
            "managed"
        } else {
            "announce"
        };
        let watts = config
            .get(&format!("worker_{}_watts", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_watts", row.id)))
            .and_then(|v| v.trim().parse::<f64>().ok());
        let dedicated = config
            .get(&format!("worker_{}_dedicated", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_dedicated", row.id)))
            .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"));
        // Port of `app/main.py:_worker_is_metered` + `app/power.py:is_metered`.
        let unmetered_key = format!("worker_{}_unmetered", row.client_id);
        let is_metered = match config
            .get(&unmetered_key)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
        {
            Some(v) => !(v == "1" || v.eq_ignore_ascii_case("true")),
            None => system_info
                .get("metered")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };
        let unmetered = !is_metered;
        let rent = config
            .get(&format!("worker_{}_rent", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_rent", row.id)))
            .and_then(|v| v.trim().parse::<f64>().ok());
        let rent_currency = config
            .get(&format!("worker_{}_rent_currency", row.client_id))
            .or_else(|| config.get(&format!("worker_{}_rent_currency", row.id)))
            .map(|v| v.trim().to_ascii_uppercase())
            .filter(|v| !v.is_empty());
        let url_refused = if row.url.is_empty() {
            None
        } else {
            plain_http_refusal(&row.url)
        };

        obj.insert("ui_version".to_owned(), json!(ui_version));
        obj.insert("reference_version".to_owned(), json!(reference));
        obj.insert(
            "version_skew".to_owned(),
            json!(versions_skewed(reference, worker_ver)),
        );
        obj.insert("latest_version".to_owned(), Value::Null);
        obj.insert("update_available".to_owned(), json!(false));
        obj.insert("upgrade_mode".to_owned(), json!(upgrade_mode));
        obj.insert(
            "upgrade_lock".to_owned(),
            json!(worker_upgrade_lock(&system_info)),
        );
        obj.insert("watts".to_owned(), json!(watts));
        obj.insert("dedicated".to_owned(), json!(dedicated));
        obj.insert("unmetered".to_owned(), json!(unmetered));
        obj.insert("rent".to_owned(), json!(rent));
        obj.insert("rent_currency".to_owned(), json!(rent_currency));
        obj.insert("url_refused".to_owned(), json!(url_refused));
        obj.insert("egress_score".to_owned(), Value::Null);
    }

    Value::Object(obj)
}

async fn list_workers(
    State(state): State<WorkerDirectoryState>,
    principal: Option<Extension<Principal>>,
) -> Response {
    let show_pool_user = principal.as_ref().is_some_and(|p| p.role == Role::Owner);
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let res = state.store.with_connection(|conn| -> rusqlite::Result<Vec<Value>> {
        let mut config = BTreeMap::new();
        if let Ok(mut cstmt) = conn.prepare("SELECT key, value FROM config")
            && let Ok(crows) =
                cstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (k, v) in crows.flatten() {
                config.insert(k, v);
            }
        }
        let mut stmt = conn.prepare(
            "SELECT id, name, COALESCE(url, ''), COALESCE(client_id, ''), COALESCE(status, 'online'), \
             last_heartbeat, COALESCE(containers, '[]'), COALESCE(apps, '[]'), \
             COALESCE(system_info, '{}'), COALESCE(key_confirmed, 0), key_issued_at, registered_at \
             FROM workers ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(WorkerRow {
                id: r.get(0)?,
                name: r.get(1)?,
                url: r.get(2)?,
                client_id: r.get(3)?,
                status: r.get(4)?,
                last_heartbeat: r.get(5)?,
                containers_raw: r.get(6)?,
                apps_raw: r.get(7)?,
                system_info_raw: r.get(8)?,
                key_confirmed: r.get(9)?,
                key_issued_at: r.get(10)?,
                registered_at: r.get(11)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(build_worker_json(row?, &config, show_pool_user, true, now));
        }
        Ok(out)
    });
    match res {
        Ok(list) => (StatusCode::OK, Json(Value::Array(list))).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn get_worker(
    State(state): State<WorkerDirectoryState>,
    principal: Option<Extension<Principal>>,
    Path(worker_id): Path<i64>,
) -> Response {
    let show_pool_user = principal.as_ref().is_some_and(|p| p.role == Role::Owner);
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let res = state.store.with_connection(|conn| -> rusqlite::Result<Option<Value>> {
        let mut stmt = conn.prepare(
            "SELECT id, name, COALESCE(url, ''), COALESCE(client_id, ''), COALESCE(status, 'online'), \
             last_heartbeat, COALESCE(containers, '[]'), COALESCE(apps, '[]'), \
             COALESCE(system_info, '{}'), COALESCE(key_confirmed, 0), key_issued_at, registered_at \
             FROM workers WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map([worker_id], |r| {
            Ok(WorkerRow {
                id: r.get(0)?,
                name: r.get(1)?,
                url: r.get(2)?,
                client_id: r.get(3)?,
                status: r.get(4)?,
                last_heartbeat: r.get(5)?,
                containers_raw: r.get(6)?,
                apps_raw: r.get(7)?,
                system_info_raw: r.get(8)?,
                key_confirmed: r.get(9)?,
                key_issued_at: r.get(10)?,
                registered_at: r.get(11)?,
            })
        })?;
        match rows.next() {
            Some(Ok(row)) => Ok(Some(build_worker_json(
                row,
                &BTreeMap::new(),
                show_pool_user,
                false,
                now,
            ))),
            Some(Err(e)) => Err(e),
            None => Ok(None),
        }
    });
    match res {
        Ok(Some(w)) => (StatusCode::OK, Json(w)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Worker not found" })),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Port of `app/database.py:delete_worker` (`app/database.py:5059-5116`) in one
/// `BEGIN IMMEDIATE` transaction: retire active device_identities, unbind enrollment_tokens,
/// clear per-worker upgrade_mode, delete worker, delete proxied_copies, and delete activity rows.
pub(crate) fn delete_worker_tx(store: &ServerStore, worker_id: i64) -> rusqlite::Result<bool> {
    store.with_connection_mut(|conn| -> rusqlite::Result<bool> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let tx = (|| -> rusqlite::Result<bool> {
            // Retire active device identities owned by this worker.
            conn.execute(
                "UPDATE device_identities SET status = 'retired', retired_at = datetime('now') \
                 WHERE worker_id = ?1 AND status = 'active'",
                [worker_id],
            )?;
            // Unbind any enrollment token that enrolled this worker's client_id.
            conn.execute(
                "UPDATE enrollment_tokens SET client_id = NULL \
                 WHERE client_id = (SELECT client_id FROM workers WHERE id = ?1)",
                [worker_id],
            )?;
            // Clear per-worker upgrade_mode config.
            conn.execute(
                "DELETE FROM config WHERE key = 'worker_' || (SELECT client_id FROM workers WHERE id = ?1) || '_upgrade_mode'",
                [worker_id],
            )?;
            let deleted = conn.execute("DELETE FROM workers WHERE id = ?1", [worker_id])?;
            // Delete proxied_copies belonging to this worker.
            conn.execute("DELETE FROM proxied_copies WHERE worker_id = ?1", [worker_id])?;
            // Delete Activity rows if those tables exist in this database.
            for table in ["activity_dest_raw", "activity_samples", "activity_hourly"] {
                let exists: i64 = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                        [table],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if exists != 0 {
                    conn.execute(
                        &format!("DELETE FROM {table} WHERE worker_id = ?1"),
                        [worker_id],
                    )?;
                }
            }
            Ok(deleted > 0)
        })();
        match tx {
            Ok(deleted) => {
                conn.execute_batch("COMMIT")?;
                Ok(deleted)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    })
}

async fn delete_worker(
    State(state): State<WorkerDirectoryState>,
    Path(worker_id): Path<i64>,
) -> Response {
    match delete_worker_tx(&state.store, worker_id) {
        Ok(true) => (StatusCode::OK, Json(json!({ "status": "deleted" }))).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Worker not found" })),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": "Database error" })),
        )
            .into_response(),
    }
}

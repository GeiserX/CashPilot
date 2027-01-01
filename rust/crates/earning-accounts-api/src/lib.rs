//! Owner-only source account reconciliation routes (`app/routers/earning_accounts.py`).
#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server_auth::{ItsDangerousSigner, Principal, session::now_unix_f64};
use cashpilot_store_server::ServerStore;
use chrono::{Duration, Utc};
use ring::{
    digest::{Context, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

const PREVIEW_SALT: &str = "earnings-account-preview-v1";
const PREVIEW_MAX_AGE_SECS: u64 = 900;

struct AppState {
    store: Arc<ServerStore>,
    signer: ItsDangerousSigner,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    ids: Vec<String>,
    scope: Scope,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    ids: Vec<String>,
    scope: Scope,
    approve: bool,
    token: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Future,
    History,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct Figures {
    balances: BTreeMap<String, f64>,
    accrued_usd: f64,
    unpriced: Vec<String>,
    accrued_native: BTreeMap<String, f64>,
}

/// Mount `GET /api/earnings/accounts`, `POST /api/earnings/accounts/preview`,
/// and `POST /api/earnings/accounts/apply` backed by `ServerStore`.
pub fn routes(store: Arc<ServerStore>, secret_key: &Secret) -> Router {
    let state = Arc::new(AppState {
        store,
        signer: ItsDangerousSigner::new(secret_key, PREVIEW_SALT),
    });
    Router::new()
        .route("/api/earnings/accounts", get(list_accounts))
        .route("/api/earnings/accounts/preview", post(preview_accounts))
        .route("/api/earnings/accounts/apply", post(apply_accounts))
        .with_state(state)
}

async fn list_accounts(State(state): State<Arc<AppState>>) -> Response {
    let result = state.store.with_connection(|conn| -> rusqlite::Result<Vec<Value>> {
        let mut stmt = conn.prepare(
            "WITH recent AS (
               SELECT a.id, e.platform, e.source, NULLIF(e.account_id,'') AS account_id,
                      MIN(e.date) OVER (PARTITION BY a.id) AS first_date,
                      e.date AS last_date, e.balance, e.currency,
                      ROW_NUMBER() OVER (PARTITION BY a.id ORDER BY e.date DESC) AS pos
               FROM earnings e JOIN source_accounts a USING(platform,source,account_id)
             )
             SELECT r.id, r.platform, r.account_id, first_date, last_date, balance, currency,
                    CASE WHEN source='server' THEN 'Server'
                         ELSE 'Worker #' || COALESCE(CAST(w.id AS TEXT), substr(r.id,1,8)) END AS source,
                    (SELECT canonical FROM account_rules WHERE stream=r.id AND effective<=date('now')
                        ORDER BY effective DESC LIMIT 1) AS canonical_id,
                    p.canonical AS pending_canonical_id, p.effective AS pending_date
             FROM recent r LEFT JOIN workers w ON w.client_id=r.source
             LEFT JOIN account_rules p ON p.stream=r.id AND p.effective>date('now')
             WHERE pos=1 ORDER BY platform, source, r.id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "platform": row.get::<_, String>(1)?,
                "account_id": row.get::<_, Option<String>>(2)?,
                "first_date": row.get::<_, String>(3)?,
                "last_date": row.get::<_, String>(4)?,
                "balance": row.get::<_, f64>(5)?,
                "currency": row.get::<_, String>(6)?,
                "source": row.get::<_, String>(7)?,
                "canonical_id": row.get::<_, Option<String>>(8)?,
                "pending_canonical_id": row.get::<_, Option<String>>(9)?,
                "pending_date": row.get::<_, Option<String>>(10)?,
            }))
        })?;
        rows.collect()
    });

    match result {
        Ok(accounts) => (StatusCode::OK, Json(json!({ "accounts": accounts }))).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": "Failed to list earning accounts" })),
        )
            .into_response(),
    }
}

struct StateDigest {
    platform: String,
    sorted_ids: Vec<String>,
    effective: String,
    digest_hex: String,
}

fn compute_state_digest(
    conn: &Connection,
    ids: &[String],
    scope: Scope,
    owner_uid: i64,
) -> Result<StateDigest, StatusCode> {
    if ids.is_empty() || ids.len() > 256 {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let mut unique: Vec<String> = ids
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique.len() != ids.len() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    unique.sort();

    let placeholders = vec!["?"; unique.len()].join(",");
    let sql = format!(
        "SELECT a.platform FROM source_accounts a WHERE id IN ({placeholders}) \
         AND EXISTS(SELECT 1 FROM earnings e WHERE e.platform=a.platform \
         AND e.source=a.source AND e.account_id=a.account_id)"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let params = rusqlite::params_from_iter(unique.iter());
    let platforms: Vec<String> = stmt
        .query_map(params, |r| r.get::<_, String>(0))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if platforms.len() != unique.len() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let platform = platforms[0].clone();
    if !platforms.iter().all(|p| p == &platform) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    let today = Utc::now().date_naive();
    let effective = match scope {
        Scope::Future => (today + Duration::days(1)).format("%Y-%m-%d").to_string(),
        Scope::History => "0001-01-01".to_owned(),
    };

    let mut ctx = Context::new(&SHA256);
    let header_json = json!([
        owner_uid,
        {
            "platform": &platform,
            "ids": serde_json::to_string(&unique).unwrap_or_default(),
            "effective": &effective,
        },
        today.format("%Y-%m-%d").to_string(),
    ]);
    ctx.update(header_json.to_string().as_bytes());

    let mut e_stmt = conn
        .prepare(
            "SELECT id,date,balance,currency,fx_rate_usd,earned,source,account_id \
             FROM earnings WHERE platform=?1 ORDER BY id",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let e_rows = e_stmt
        .query_map([&platform], |r| {
            Ok(json!([
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ]))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    for row in e_rows {
        let val = row.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        ctx.update(val.to_string().as_bytes());
    }

    let mut r_stmt = conn
        .prepare(
            "SELECT a.id, a.retired, r.effective, r.canonical FROM source_accounts a \
             LEFT JOIN account_rules r ON r.stream=a.id WHERE a.platform=?1 ORDER BY a.id, r.effective",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let r_rows = r_stmt
        .query_map([&platform], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ]))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    for row in r_rows {
        let val = row.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        ctx.update(val.to_string().as_bytes());
    }

    let has_payouts: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'payouts')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if has_payouts {
        let mut p_stmt = conn
            .prepare(
                "SELECT id, amount, COALESCE(currency, 'USD'), COALESCE(confirmed, 0), \
                        COALESCE(detected_at, '') \
                 FROM payouts WHERE platform=?1 ORDER BY id",
            )
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let p_rows = p_stmt
            .query_map([&platform], |r| {
                Ok(json!([
                    r.get::<_, i64>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                ]))
            })
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        for row in p_rows {
            let val = row.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            ctx.update(val.to_string().as_bytes());
        }
    }

    Ok(StateDigest {
        platform,
        sorted_ids: unique,
        effective,
        digest_hex: hex::encode(ctx.finish().as_ref()),
    })
}

fn format_day(day: cashpilot_earnings::Day) -> Option<String> {
    chrono::DateTime::from_timestamp(day.checked_mul(86_400)?, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
}

fn convert_figures(figures: &cashpilot_earnings::Figures, platform: &str) -> Figures {
    Figures {
        balances: figures.balances.clone(),
        accrued_usd: figures.accrued_usd.unwrap_or(0.0),
        unpriced: if figures.unpriced {
            vec![platform.to_owned()]
        } else {
            Vec::new()
        },
        accrued_native: figures.accrued_native.clone(),
    }
}

/// Build preview figures directly through the shared `cashpilot_earnings::Ledger` so
/// source tie-breaking, native/USD payout allocation, retired streams, and account
/// rules match every other earnings surface.
fn compute_figures(
    conn: &Connection,
    platform: &str,
    proposed_ids: Option<(&[String], &str, &str)>,
) -> Result<(Figures, BTreeMap<String, Figures>), StatusCode> {
    let mut accounts_by_id: HashMap<String, (cashpilot_earnings::Stream, bool)> = HashMap::new();
    let mut a_stmt = conn
        .prepare("SELECT id, source, account_id, retired FROM source_accounts WHERE platform=?1")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let a_rows = a_stmt
        .query_map([platform], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)? != 0,
            ))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    for row in a_rows {
        let (id, source, account_id, retired) =
            row.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if let Some(stream) =
            cashpilot_account_history::normalize_stream(platform, &source, &account_id)
        {
            accounts_by_id.insert(id, (stream, retired));
        }
    }

    let mut e_stmt = conn
        .prepare(
            "SELECT a.id, e.date, e.balance, e.currency, e.fx_rate_usd, e.earned \
             FROM earnings e JOIN source_accounts a USING(platform, source, account_id) \
             WHERE e.platform=?1 ORDER BY e.date, e.id",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let raw_readings: Vec<(String, cashpilot_earnings::Day, cashpilot_earnings::Reading)> = e_stmt
        .query_map([platform], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
                r.get::<_, Option<String>>(3)?
                    .unwrap_or_else(|| "USD".to_owned()),
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<f64>>(5)?,
            ))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .into_iter()
        .filter_map(|(id, date, balance, currency, fx_rate_usd, earned)| {
            let day = cashpilot_earnings::parse_utc_day(&date)?;
            let currency = if currency.trim().is_empty() {
                "USD".to_owned()
            } else {
                currency
            };
            Some((
                id,
                day,
                cashpilot_earnings::Reading {
                    day,
                    balance,
                    currency,
                    earned,
                    fx_rate_usd,
                },
            ))
        })
        .collect();

    let mut r_stmt = conn
        .prepare(
            "SELECT r.stream, r.effective, r.canonical \
             FROM account_rules r JOIN source_accounts a ON a.id = r.stream \
             WHERE a.platform=?1 ORDER BY r.stream, r.effective",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let stored_rules: Vec<(String, String, String)> = r_stmt
        .query_map([platform], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let confirmed_payouts: Vec<cashpilot_earnings::Payout> =
        cashpilot_account_history::load_confirmed_payouts(conn, Some(platform))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .into_iter()
            .map(|(_, p)| p)
            .collect();

    let mut max_reading_day: Option<cashpilot_earnings::Day> = None;
    let mut loaded_streams: BTreeSet<cashpilot_earnings::Stream> = BTreeSet::new();
    let build_ledger = |max_rule_day: Option<cashpilot_earnings::Day>,
                        loaded: &mut BTreeSet<cashpilot_earnings::Stream>,
                        max_day: &mut Option<cashpilot_earnings::Day>|
     -> cashpilot_earnings::Ledger {
        let mut ledger = cashpilot_earnings::Ledger::account_mapping();
        for (id, day, reading) in &raw_readings {
            if let Some((stream, _)) = accounts_by_id.get(id)
                && ledger.upsert(stream, reading.clone()).is_ok()
            {
                *max_day = Some(max_day.map_or(*day, |m| m.max(*day)));
                loaded.insert(stream.clone());
            }
        }
        let mut rules: Vec<(cashpilot_earnings::Stream, cashpilot_earnings::Day, String)> =
            Vec::new();
        for (stream_id, effective, canonical) in &stored_rules {
            if let Some((ids, eff_str, _)) = proposed_ids
                && ids.iter().any(|id| id == stream_id)
                && effective.as_str() >= eff_str
            {
                continue;
            }
            if let Some(day) = cashpilot_earnings::parse_utc_day(effective)
                && max_rule_day.is_none_or(|limit| day <= limit)
                && let Some((stream, _)) = accounts_by_id.get(stream_id)
                && loaded.contains(stream)
                && !canonical.trim().is_empty()
            {
                rules.push((stream.clone(), day, canonical.clone()));
            }
        }
        if let Some((ids, eff_str, canonical)) = proposed_ids
            && let Some(eff_day) = cashpilot_earnings::parse_utc_day(eff_str)
            && max_rule_day.is_none_or(|limit| eff_day <= limit)
            && !canonical.trim().is_empty()
        {
            for stream_id in ids {
                if let Some((stream, _)) = accounts_by_id.get(stream_id)
                    && loaded.contains(stream)
                {
                    rules.push((stream.clone(), eff_day, canonical.to_owned()));
                }
            }
        }
        let _ = ledger.restore_rules(rules);
        for (stream, retired) in accounts_by_id.values() {
            if *retired && loaded.contains(stream) {
                let _ = ledger.retire(stream);
            }
        }
        for payout in &confirmed_payouts {
            let _ = ledger.add_payout(platform, payout.clone());
        }
        ledger
    };

    let ledger = build_ledger(None, &mut loaded_streams, &mut max_reading_day);
    let today_day = Utc::now().timestamp().div_euclid(86_400);
    let through = max_reading_day.map_or(today_day, |d| d.max(today_day));
    let report = ledger.report(platform, through);

    let mut total = convert_figures(&report.total, platform);
    if max_reading_day.is_some_and(|d| d > today_day) {
        let mut ignored_loaded = BTreeSet::new();
        let mut ignored_max = None;
        let current_ledger = build_ledger(Some(today_day), &mut ignored_loaded, &mut ignored_max);
        total.balances = current_ledger.report(platform, through).total.balances;
    }

    let mut days = BTreeMap::new();
    for (&day, fig) in &report.days {
        if let Some(date) = format_day(day) {
            days.insert(date, convert_figures(fig, platform));
        }
    }

    Ok((total, days))
}

fn random_group_id() -> String {
    let mut bytes = [0u8; 16];
    let rng = SystemRandom::new();
    rng.fill(&mut bytes).expect("CSPRNG failed");
    hex::encode(bytes)
}

async fn preview_accounts(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let Ok(selection) = serde_json::from_slice::<Selection>(&body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    let group = random_group_id();
    let res = state.store.with_connection(|conn| {
        let digest = compute_state_digest(conn, &selection.ids, selection.scope, principal.uid)?;
        let (before, old_days) = compute_figures(conn, &digest.platform, None)?;
        let (after, new_days) = compute_figures(
            conn,
            &digest.platform,
            Some((&digest.sorted_ids, &digest.effective, &group)),
        )?;
        let mut changes = Vec::new();
        for (day, old_fig) in &old_days {
            if let Some(new_fig) = new_days.get(day)
                && old_fig != new_fig
            {
                changes.push(json!({
                    "date": day,
                    "before": old_fig,
                    "after": new_fig,
                }));
            }
        }
        let effective_date = match selection.scope {
            Scope::History => old_days
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| digest.effective.clone()),
            Scope::Future => digest.effective.clone(),
        };
        let token = state
            .signer
            .dumps(&(&digest.digest_hex, &group), now_unix_f64() as u64)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok::<Value, StatusCode>(json!({
            "token": token,
            "effective_date": effective_date,
            "before": before,
            "after": after,
            "changes": changes,
        }))
    });

    match res {
        Ok(payload) => (StatusCode::OK, Json(payload)).into_response(),
        Err(status) => status.into_response(),
    }
}

async fn apply_accounts(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> Response {
    let Ok(approval) = serde_json::from_slice::<Approval>(&body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    if !approval.approve || approval.token.len() > 2048 {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let Some((expected_digest, group)) = state.signer.loads::<(String, String)>(
        &approval.token,
        PREVIEW_MAX_AGE_SECS,
        now_unix_f64() as u64,
    ) else {
        return StatusCode::CONFLICT.into_response();
    };

    let res = state
        .store
        .with_connection_mut(|conn| -> Result<(), StatusCode> {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            // An invalidated selection is a stale preview (409); a database failure stays a
            // server error (`app/routers/earning_accounts.py:161-165`).
            let digest = compute_state_digest(&tx, &approval.ids, approval.scope, principal.uid)
                .map_err(|status| {
                    if status == StatusCode::INTERNAL_SERVER_ERROR {
                        status
                    } else {
                        StatusCode::CONFLICT
                    }
                })?;
            if expected_digest.len() != digest.digest_hex.len()
                || !bool::from(
                    expected_digest
                        .as_bytes()
                        .ct_eq(digest.digest_hex.as_bytes()),
                )
            {
                return Err(StatusCode::CONFLICT);
            }
            for id in &approval.ids {
                tx.execute(
                    "DELETE FROM account_rules WHERE stream = ?1 AND effective >= ?2",
                    rusqlite::params![id, &digest.effective],
                )
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                tx.execute(
                    "INSERT INTO account_rules (stream, effective, canonical) VALUES (?1, ?2, ?3)",
                    rusqlite::params![id, &digest.effective, &group],
                )
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            }
            tx.commit().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            Ok(())
        });

    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(status) => status.into_response(),
    }
}

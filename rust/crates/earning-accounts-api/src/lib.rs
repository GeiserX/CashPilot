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

    Ok(StateDigest {
        platform,
        sorted_ids: unique,
        effective,
        digest_hex: hex::encode(ctx.finish().as_ref()),
    })
}

fn usd_rate(currency: &str, raw: Option<f64>) -> Option<f64> {
    if currency == "USD" {
        return Some(1.0);
    }
    raw.filter(|v| v.is_finite() && *v > 0.0)
}

fn is_a_pricing_gap(currency: &str) -> bool {
    !matches!(currency, "GRASS")
}

/// Exact port of `app/earning_accounts.py:readings`.
fn readings_sql(balances: bool, current: bool, preview: bool, platform: bool) -> String {
    let day = if current { "date('now')" } else { "e.date" };
    let mut rules = "SELECT stream,effective,canonical FROM account_rules".to_owned();
    if preview {
        rules.push_str(
            " WHERE effective < :effective OR stream NOT IN (SELECT value FROM json_each(:ids)) \
             UNION ALL SELECT value,:effective,:canonical FROM json_each(:ids)",
        );
    }
    let fallback = if balances {
        "CASE WHEN e.account_id='' THEN 'legacy' ELSE a.id END"
    } else {
        "a.id"
    };
    let partition = if current {
        "platform, series"
    } else {
        "platform, series, date"
    };
    let mut where_parts: Vec<&str> = Vec::new();
    if platform {
        where_parts.push("e.platform=:platform");
    }
    let tagged = if current {
        let plat_filter = if platform {
            "AND platform=:platform"
        } else {
            ""
        };
        where_parts.push("a.retired=0");
        where_parts.push("(e.account_id<>'' OR t.latest_tagged IS NULL OR e.date>t.latest_tagged)");
        format!(
            "LEFT JOIN ( \
                 SELECT platform,source,MAX(date) AS latest_tagged \
                 FROM earnings WHERE account_id<>'' {plat_filter} \
                 GROUP BY platform, source \
             ) t ON t.platform=e.platform AND t.source=e.source"
        )
    } else {
        String::new()
    };
    let predicate = if where_parts.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", where_parts.join(" AND "))
    };
    format!(
        "WITH rules AS ({rules}), intervals AS ( \
           SELECT *, LAG(canonical) OVER changes AS prior, \
                     LEAD(effective) OVER changes AS until \
           FROM rules WINDOW changes AS (PARTITION BY stream ORDER BY effective) \
         ), splits AS ( \
           SELECT prior, json_group_array(DISTINCT effective) AS split_dates \
           FROM intervals WHERE prior IS NOT NULL GROUP BY prior \
         ), registered AS ( \
           SELECT e.platform, e.date, e.balance, e.currency, e.fx_rate_usd, e.earned, \
                  e.source, e.account_id, e.id, \
                  a.id AS stream, r.canonical AS mapped, r.effective AS boundary, s.split_dates, \
                  COALESCE(r.canonical,{fallback}) AS series, COALESCE(r.prior,{fallback}) AS prior_series \
           FROM earnings e JOIN source_accounts a USING(platform,source,account_id) \
           LEFT JOIN intervals r ON r.stream=a.id AND r.effective<={day} AND (r.until IS NULL OR r.until>{day}) \
           LEFT JOIN splits s ON s.prior=r.canonical \
           {tagged} \
           {predicate} \
         ), ranked AS ( \
           SELECT *, ROW_NUMBER() OVER (PARTITION BY {partition} \
               ORDER BY date DESC, CASE WHEN series='legacy' THEN id END DESC, \
                        (source='server') DESC, (earned IS NOT NULL) DESC, source, account_id, id DESC) AS rn \
           FROM registered \
         ) \
         SELECT platform, date, balance, currency, fx_rate_usd, earned, \
                series, prior_series, mapped, boundary, split_dates \
         FROM ranked WHERE rn=1"
    )
}

struct ReadingRow {
    platform: String,
    date: String,
    balance: f64,
    currency: String,
    fx_rate_usd: Option<f64>,
    earned: Option<f64>,
    series: String,
    prior_series: String,
    mapped: Option<String>,
    boundary: Option<String>,
    split_dates: Option<String>,
}

type PrevState = (String, f64, Option<f64>, String);

struct EarnedStep {
    amount: f64,
    rate: Option<f64>,
}

/// Parse a UTC date or timestamp into an epoch day (days since 1970-01-01).
fn parse_utc_day(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp().div_euclid(86_400));
    }
    if trimmed.len() > 10 && trimmed.as_bytes()[10] == b' ' {
        let mut norm = trimmed.to_owned();
        norm.replace_range(10..11, "T");
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&norm) {
            return Some(dt.timestamp().div_euclid(86_400));
        }
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(ndt.and_utc().timestamp().div_euclid(86_400));
        }
    }
    if trimmed.len() == 10
        && let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        && date.to_string() == trimmed
    {
        return date
            .and_hms_opt(0, 0, 0)
            .map(|ndt| ndt.and_utc().timestamp().div_euclid(86_400));
    }
    None
}

struct ConfirmedPayout {
    day: i64,
    amount: f64,
    currency: String,
}

fn load_confirmed_payouts(
    conn: &Connection,
    platform: &str,
) -> Result<Vec<ConfirmedPayout>, StatusCode> {
    let has_payouts: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'payouts')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !has_payouts {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT amount, COALESCE(currency, 'USD'), COALESCE(detected_at, '')
             FROM payouts
             WHERE platform = ?1 AND COALESCE(confirmed, 0) != 0
             ORDER BY detected_at, id",
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = stmt
        .query_map([platform], |r| {
            Ok((
                r.get::<_, f64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut out = Vec::new();
    for row in rows {
        let (amount, raw_ccy, detected_at) = row.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if !amount.is_finite() || amount <= 0.0 {
            continue;
        }
        let Some(day) = parse_utc_day(&detected_at) else {
            continue;
        };
        let unit = raw_ccy.trim();
        out.push(ConfirmedPayout {
            day,
            amount,
            currency: if unit.is_empty() {
                "USD".to_owned()
            } else {
                unit.to_ascii_uppercase()
            },
        });
    }
    Ok(out)
}

fn balance_gain(before: f64, after: f64, payout: f64) -> f64 {
    if payout > 0.0 {
        let raw = after + payout - before;
        let tol = 8.0 * f64::EPSILON * (after.abs() + payout.abs() + before.abs());
        if raw <= tol { 0.0 } else { raw }
    } else {
        (after - before).max(0.0)
    }
}

struct PayoutCandidate<'a> {
    since: i64,
    day: i64,
    currency: &'a str,
    raw_delta: f64,
    tie_key: &'a str,
}

fn allocate_platform_payouts(
    steps: &[PayoutCandidate<'_>],
    payouts: &[ConfirmedPayout],
) -> Vec<f64> {
    let mut assigned = vec![0.0_f64; steps.len()];
    if steps.is_empty() || payouts.is_empty() {
        return assigned;
    }
    struct Eligible {
        payout_idx: usize,
        amount: f64,
        day: i64,
        dropping_count: usize,
        candidates: Vec<usize>,
    }
    let mut pending = Vec::new();
    for (payout_idx, p) in payouts.iter().enumerate() {
        let candidates: Vec<usize> = steps
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.since < p.day && p.day <= s.day && s.currency.eq_ignore_ascii_case(&p.currency)
            })
            .map(|(idx, _)| idx)
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let dropping_count = candidates
            .iter()
            .filter(|&&i| steps[i].raw_delta < 0.0)
            .count();
        pending.push(Eligible {
            payout_idx,
            amount: p.amount,
            day: p.day,
            dropping_count,
            candidates,
        });
    }
    pending.sort_by(|a, b| {
        (a.dropping_count == 0)
            .cmp(&(b.dropping_count == 0))
            .then_with(|| a.dropping_count.cmp(&b.dropping_count))
            .then_with(|| b.amount.total_cmp(&a.amount))
            .then_with(|| a.day.cmp(&b.day))
            .then_with(|| a.payout_idx.cmp(&b.payout_idx))
    });
    for item in pending {
        let best = item.candidates.into_iter().min_by(|&a, &b| {
            let eff_a = steps[a].raw_delta + assigned[a];
            let eff_b = steps[b].raw_delta + assigned[b];
            eff_a
                .total_cmp(&eff_b)
                .then_with(|| (steps[a].day - steps[a].since).cmp(&(steps[b].day - steps[b].since)))
                .then_with(|| steps[a].tie_key.cmp(steps[b].tie_key))
                .then_with(|| steps[a].day.cmp(&steps[b].day))
                .then_with(|| a.cmp(&b))
        });
        if let Some(idx) = best {
            assigned[idx] += item.amount;
        }
    }
    assigned
}

/// Payout-aware port of `app/database.py:_EarnedSteps`.
struct EarnedSteps {
    priced_only: bool,
    previous: HashMap<(String, String), PrevState>,
    pending: HashMap<(String, String), Vec<String>>,
    opening: HashMap<(String, String, String), Option<PrevState>>,
    seen: std::collections::HashSet<(String, String)>,
}

impl EarnedSteps {
    fn new(priced_only: bool) -> Self {
        Self {
            priced_only,
            previous: HashMap::new(),
            pending: HashMap::new(),
            opening: HashMap::new(),
            seen: std::collections::HashSet::new(),
        }
    }

    fn feed(&mut self, row: &ReadingRow, payout: f64) -> Option<EarnedStep> {
        let series = (row.platform.clone(), row.series.clone());
        let mut before = self.previous.get(&series).cloned();

        if let Some(split_json) = row.split_dates.as_deref() {
            if !self.pending.contains_key(&series) {
                let mut dates: Vec<String> = serde_json::from_str(split_json).unwrap_or_default();
                dates.sort_by(|a, b| b.cmp(a));
                self.pending.insert(series.clone(), dates);
            }
            if let Some(pending) = self.pending.get_mut(&series) {
                while let Some(last) = pending.last() {
                    if last.as_str() <= row.date.as_str() {
                        let split_day = pending.pop().unwrap();
                        self.opening.insert(
                            (row.platform.clone(), row.series.clone(), split_day),
                            before.clone(),
                        );
                    } else {
                        break;
                    }
                }
            }
        }

        if !self.seen.contains(&series)
            && let Some(boundary) = row.boundary.as_deref()
            && boundary > "0001-01-01"
        {
            let prior_key = (
                row.platform.clone(),
                row.prior_series.clone(),
                boundary.to_owned(),
            );
            before = if let Some(snap) = self.opening.get(&prior_key) {
                snap.clone()
            } else {
                self.previous
                    .get(&(row.platform.clone(), row.prior_series.clone()))
                    .cloned()
            };
        }
        self.seen.insert(series.clone());

        let currency = if row.currency.is_empty() {
            "USD".to_owned()
        } else {
            row.currency.to_ascii_uppercase()
        };
        let rate = usd_rate(&currency, row.fx_rate_usd);
        if rate.is_none() && self.priced_only {
            self.previous.remove(&series);
            return None;
        }

        let balance = row.balance;
        let earned = row.earned;
        let mut counter = earned;
        if let Some((ref prev_cur, prev_bal, Some(prev_earned), _)) = before
            && prev_cur == &currency
            && earned.is_none()
            && row.mapped.is_some()
        {
            counter = Some(prev_earned + balance_gain(prev_bal, balance, payout));
        }

        self.previous.insert(
            series,
            (currency.clone(), balance, counter, row.date.clone()),
        );

        let (prev_cur, prev_bal, prev_earned, _) = before?;
        if prev_cur != currency {
            return None;
        }

        let amount = match (prev_earned, earned) {
            (Some(pe), Some(ce)) => (ce - pe).max(0.0),
            _ => balance_gain(prev_bal, balance, payout),
        };
        Some(EarnedStep { amount, rate })
    }

    fn discover_payout_allocations(
        rows: &[ReadingRow],
        payouts: &[ConfirmedPayout],
        priced_only: bool,
    ) -> Vec<f64> {
        let mut per_row = vec![0.0_f64; rows.len()];
        if payouts.is_empty() || rows.is_empty() {
            return per_row;
        }
        let mut tracker = Self::new(priced_only);
        struct Cand {
            row_idx: usize,
            since: i64,
            day: i64,
            currency: String,
            raw_delta: f64,
            tie_key: String,
        }
        let mut cands = Vec::new();
        for (row_idx, row) in rows.iter().enumerate() {
            let series = (row.platform.clone(), row.series.clone());
            let mut before = tracker.previous.get(&series).cloned();
            if let Some(split_json) = row.split_dates.as_deref() {
                if !tracker.pending.contains_key(&series) {
                    let mut dates: Vec<String> =
                        serde_json::from_str(split_json).unwrap_or_default();
                    dates.sort_by(|a, b| b.cmp(a));
                    tracker.pending.insert(series.clone(), dates);
                }
                if let Some(pending) = tracker.pending.get_mut(&series) {
                    while let Some(last) = pending.last() {
                        if last.as_str() <= row.date.as_str() {
                            let split_day = pending.pop().unwrap();
                            tracker.opening.insert(
                                (row.platform.clone(), row.series.clone(), split_day),
                                before.clone(),
                            );
                        } else {
                            break;
                        }
                    }
                }
            }
            if !tracker.seen.contains(&series)
                && let Some(boundary) = row.boundary.as_deref()
                && boundary > "0001-01-01"
            {
                let prior_key = (
                    row.platform.clone(),
                    row.prior_series.clone(),
                    boundary.to_owned(),
                );
                before = if let Some(snap) = tracker.opening.get(&prior_key) {
                    snap.clone()
                } else {
                    tracker
                        .previous
                        .get(&(row.platform.clone(), row.prior_series.clone()))
                        .cloned()
                };
            }
            tracker.seen.insert(series.clone());
            let currency = if row.currency.is_empty() {
                "USD".to_owned()
            } else {
                row.currency.to_ascii_uppercase()
            };
            let rate = usd_rate(&currency, row.fx_rate_usd);
            if rate.is_none() && tracker.priced_only {
                tracker.previous.remove(&series);
                continue;
            }
            let counter = if let Some((ref prev_cur, _, Some(prev_earned), _)) = before
                && prev_cur == &currency
                && row.earned.is_none()
                && row.mapped.is_some()
            {
                Some(prev_earned)
            } else {
                row.earned
            };
            tracker.previous.insert(
                series,
                (currency.clone(), row.balance, counter, row.date.clone()),
            );
            if let Some((prev_cur, prev_bal, prev_earned, prev_date)) = before
                && prev_cur == currency
                && !(prev_earned.is_some() && row.earned.is_some())
                && let (Some(since), Some(day)) =
                    (parse_utc_day(&prev_date), parse_utc_day(&row.date))
            {
                cands.push(Cand {
                    row_idx,
                    since,
                    day,
                    currency,
                    raw_delta: row.balance - prev_bal,
                    tie_key: row.series.clone(),
                });
            }
        }
        let payout_cands: Vec<PayoutCandidate<'_>> = cands
            .iter()
            .map(|c| PayoutCandidate {
                since: c.since,
                day: c.day,
                currency: &c.currency,
                raw_delta: c.raw_delta,
                tie_key: &c.tie_key,
            })
            .collect();
        let allocated = allocate_platform_payouts(&payout_cands, payouts);
        for (c, amount) in cands.iter().zip(allocated) {
            per_row[c.row_idx] = amount;
        }
        per_row
    }
}

fn query_reading_rows(
    conn: &Connection,
    sql: &str,
    platform: &str,
    proposed: Option<(&str, &str, &str)>,
) -> Result<Vec<ReadingRow>, StatusCode> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ReadingRow> {
        Ok(ReadingRow {
            platform: r.get(0)?,
            date: r.get(1)?,
            balance: r.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
            currency: r
                .get::<_, Option<String>>(3)?
                .unwrap_or_else(|| "USD".to_owned()),
            fx_rate_usd: r.get(4)?,
            earned: r.get(5)?,
            series: r.get(6)?,
            prior_series: r.get(7)?,
            mapped: r.get(8)?,
            boundary: r.get(9)?,
            split_dates: r.get(10)?,
        })
    };
    let rows = if let Some((ids_json, effective, canonical)) = proposed {
        stmt.query_map(
            rusqlite::named_params! {
                ":platform": platform,
                ":ids": ids_json,
                ":effective": effective,
                ":canonical": canonical,
            },
            map_row,
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    } else {
        stmt.query_map(
            rusqlite::named_params! {
                ":platform": platform,
            },
            map_row,
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    };
    Ok(rows)
}

/// Exact port of `app/routers/earning_accounts.py:_figures`.
fn compute_figures(
    conn: &Connection,
    platform: &str,
    proposed_ids: Option<(&[String], &str, &str)>,
) -> Result<(Figures, BTreeMap<String, Figures>), StatusCode> {
    let ids_json = proposed_ids.map(|(ids, _, _)| serde_json::to_string(ids).unwrap_or_default());
    let proposed_params = match (&ids_json, proposed_ids) {
        (Some(json_str), Some((_, eff, group))) => Some((json_str.as_str(), eff, group)),
        _ => None,
    };
    let is_preview = proposed_params.is_some();

    let mut total = Figures::default();
    let mut days: BTreeMap<String, Figures> = BTreeMap::new();

    for current in [false, true] {
        let sql = readings_sql(true, current, is_preview, true);
        let rows = query_reading_rows(conn, &sql, platform, proposed_params)?;
        for row in rows {
            let figures = if current {
                &mut total
            } else {
                days.entry(row.date.clone()).or_default()
            };
            *figures.balances.entry(row.currency).or_insert(0.0) += row.balance;
        }
    }

    let confirmed_payouts = load_confirmed_payouts(conn, platform)?;
    let mut priced = EarnedSteps::new(true);
    let mut native = EarnedSteps::new(false);
    let sql = format!(
        "{} ORDER BY date, platform, series",
        readings_sql(false, false, is_preview, true)
    );
    let rows = query_reading_rows(conn, &sql, platform, proposed_params)?;
    let priced_alloc = EarnedSteps::discover_payout_allocations(&rows, &confirmed_payouts, true);
    let native_alloc = EarnedSteps::discover_payout_allocations(&rows, &confirmed_payouts, false);
    for (idx, row) in rows.iter().enumerate() {
        let step = priced.feed(row, priced_alloc[idx]);
        let raw = native.feed(row, native_alloc[idx]);
        let cur_upper = if row.currency.is_empty() {
            "USD".to_owned()
        } else {
            row.currency.to_ascii_uppercase()
        };
        let gap = is_a_pricing_gap(&cur_upper) && usd_rate(&cur_upper, row.fx_rate_usd).is_none();
        let day = days.entry(row.date.clone()).or_default();
        for target in [day, &mut total] {
            if let Some(ref r) = raw {
                *target
                    .accrued_native
                    .entry(row.currency.clone())
                    .or_insert(0.0) += r.amount;
            }
            if let Some(ref s) = step
                && let Some(rate) = s.rate
            {
                target.accrued_usd += rate * s.amount;
            }
            if gap {
                target.unpriced = vec![row.platform.clone()];
            }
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

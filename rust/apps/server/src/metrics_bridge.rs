//! Feeds `cashpilot-metrics-api` from the server store: the database half of
//! 3.x `_refresh_gauges` (app/metrics.py:388-486) and the HTTP middleware
//! (app/metrics.py:309-340).
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, LazyLock, Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::Request,
    http::header,
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use cashpilot_pricing::Rates;
use cashpilot_server_auth::{RequestBasePath, should_refuse_csrf};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::ServerStore;
use rusqlite::{Connection, types::ValueRef};
use serde_json::{Map, Value, json};

use crate::live_routes;

/// 3.x `_REFRESH_TTL` (app/metrics.py:41): database gauges refresh at most every 30 s.
const REFRESH_TTL: f64 = 30.0;

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Process start, the `_created` of unlabelled counters (3.x registers them at import).
fn process_start() -> f64 {
    static START: OnceLock<f64> = OnceLock::new();
    *START.get_or_init(unix_now)
}

/// Pin the process start before the first request is served.
pub fn init() {
    process_start();
}

const MAX_HEARTBEAT_WORKER_LABELS: usize = 256;
const MAX_HEARTBEAT_WORKER_LABEL_LEN: usize = 128;
const OVERFLOW_HEARTBEAT_WORKER_LABEL: &str = "other";

#[derive(Default)]
struct HeartbeatWorkerLabels {
    seen: HashSet<String>,
}

impl HeartbeatWorkerLabels {
    fn resolve<'a>(&mut self, worker: &'a str) -> &'a str {
        if worker.len() > MAX_HEARTBEAT_WORKER_LABEL_LEN {
            return OVERFLOW_HEARTBEAT_WORKER_LABEL;
        }
        if self.seen.contains(worker) {
            return worker;
        }
        if self.seen.len() < MAX_HEARTBEAT_WORKER_LABELS {
            self.seen.insert(worker.to_owned());
            return worker;
        }
        OVERFLOW_HEARTBEAT_WORKER_LABEL
    }
}

/// Record one accepted worker heartbeat (`app/metrics.py:record_heartbeat`).
pub fn record_heartbeat(worker: &str) {
    static LABELS: LazyLock<Mutex<HeartbeatWorkerLabels>> = LazyLock::new(Mutex::default);
    let label = {
        let mut labels = LABELS.lock().unwrap_or_else(|e| e.into_inner());
        labels.resolve(worker)
    };
    cashpilot_metrics_api::live::inc("heartbeats_total", &[label], 1.0, unix_now());
}

/// One row as a JSON object, like 3.x `dict(row)`.
fn row_object(row: &rusqlite::Row<'_>, names: &[String]) -> rusqlite::Result<Value> {
    let mut map = Map::new();
    for (index, name) in names.iter().enumerate() {
        let value = match row.get_ref(index)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => json!(n),
            ValueRef::Real(f) => json!(f),
            ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(_) => Value::Null,
        };
        map.insert(name.clone(), value);
    }
    Ok(Value::Object(map))
}

fn query(conn: &Connection, sql: &str) -> Vec<Value> {
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
    stmt.query_map([], |row| row_object(row, &names))
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
}

/// 3.x `earning_accounts.readings(balances=True, current=True)` (app/earning_accounts.py:87-140).
const CURRENT_READINGS: &str = "\
WITH rules AS (SELECT stream,effective,canonical FROM account_rules), intervals AS ( \
  SELECT *, LAG(canonical) OVER changes AS prior, \
            LEAD(effective) OVER changes AS until \
  FROM rules WINDOW changes AS (PARTITION BY stream ORDER BY effective) \
), splits AS ( \
  SELECT prior, json_group_array(DISTINCT effective) AS split_dates \
  FROM intervals WHERE prior IS NOT NULL GROUP BY prior \
), registered AS ( \
  SELECT e.*, a.id AS stream, r.canonical AS mapped, r.effective AS boundary, s.split_dates, \
         COALESCE(r.canonical,CASE WHEN e.account_id='' THEN 'legacy' ELSE a.id END) AS series, \
         COALESCE(r.prior,CASE WHEN e.account_id='' THEN 'legacy' ELSE a.id END) AS prior_series \
  FROM earnings e JOIN source_accounts a USING(platform,source,account_id) \
  LEFT JOIN intervals r ON r.stream=a.id AND r.effective<=date('now') AND (r.until IS NULL OR r.until>date('now')) \
  LEFT JOIN splits s ON s.prior=r.canonical \
  LEFT JOIN ( \
    SELECT platform,source,MAX(date) AS latest_tagged \
    FROM earnings WHERE account_id<>'' \
    GROUP BY platform, source \
  ) t ON t.platform=e.platform AND t.source=e.source \
  WHERE a.retired=0 AND (e.account_id<>'' OR t.latest_tagged IS NULL OR e.date>t.latest_tagged) \
), ranked AS ( \
  SELECT *, ROW_NUMBER() OVER (PARTITION BY platform, series \
      ORDER BY date DESC, CASE WHEN series='legacy' THEN id END DESC, \
               (source='server') DESC, (earned IS NOT NULL) DESC, source, account_id, id DESC) AS rn \
  FROM registered \
) \
SELECT * FROM ranked WHERE rn=1";

/// 3.x `get_earnings_summary` (app/database.py:2467-2485), adjusted for
/// confirmed cash-outs of discontinued services.
fn earnings_summary(conn: &Connection, rates: &Rates) -> Vec<Value> {
    let sql = format!(
        "SELECT platform, SUM(balance) AS balance, currency, MAX(date) AS date, \
           SUM(CASE WHEN fx_rate_usd>0 THEN balance*fx_rate_usd END) AS priced_usd, \
           CASE WHEN COUNT(fx_rate_usd)=COUNT(*) AND MIN(fx_rate_usd)>0 THEN \
             COALESCE(SUM(balance*fx_rate_usd)/NULLIF(SUM(balance),0),MAX(fx_rate_usd)) END AS fx_rate_usd \
         FROM ({CURRENT_READINGS}) GROUP BY platform, currency ORDER BY platform"
    );
    let mut rows = query(conn, &sql);
    let cat = live_routes::load_catalog();
    if let Err(err) =
        crate::store_bridge::adjust_earnings_summary_rows(conn, cat, Some(rates), &mut rows)
    {
        eprintln!("Could not adjust discontinued balances for metrics: {err}");
        return Vec::new();
    }
    rows
}

/// Python `round(x, 1)`: correctly rounded, ties to even on the exact value.
fn round1(value: f64) -> f64 {
    format!("{value:.1}").parse().unwrap_or(value)
}

/// 3.x `_compute_health_scores(7)` (app/database.py:5931-5980).
fn health_scores(conn: &Connection) -> Vec<Value> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT slug, \
           SUM(CASE WHEN event = 'restart' THEN 1 ELSE 0 END), \
           SUM(CASE WHEN event = 'crash' THEN 1 ELSE 0 END), \
           SUM(CASE WHEN event = 'stop' THEN 1 ELSE 0 END), \
           SUM(CASE WHEN event = 'check_ok' THEN 1 ELSE 0 END), \
           SUM(CASE WHEN event IN ('check_ok', 'check_down') THEN 1 ELSE 0 END) \
         FROM health_events WHERE created_at >= datetime('now', '-7 days') \
         GROUP BY slug ORDER BY slug",
    ) else {
        return Vec::new();
    };
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
        ))
    });
    let Ok(rows) = rows else {
        return Vec::new();
    };
    rows.flatten()
        .map(|(slug, restarts, crashes, stops, ok, total)| {
            let mut score =
                100.0 - restarts as f64 * 5.0 - crashes as f64 * 20.0 - stops as f64 * 2.0;
            if total > 0 {
                score = score * 0.4 + (ok as f64 / total as f64) * 100.0 * 0.6;
            }
            let uptime = (total > 0).then(|| round1(ok as f64 / total as f64 * 100.0));
            json!({"slug": slug, "score": round1(score.clamp(0.0, 100.0)), "uptime_pct": uptime})
        })
        .collect()
}

/// The live cache keeps every quote 3.x `float()` accepts, `"nan"`/`"inf"` strings
/// included. JSON has no NaN/infinity (they serialize as `null`), and one `null`
/// would make metrics-api read the whole map as empty. `Rates::server_to_usd` never uses a
/// non-finite quote, so dropping them here changes no conversion.
fn finite_quotes(quotes: &BTreeMap<String, f64>) -> BTreeMap<&str, f64> {
    quotes
        .iter()
        .filter(|(_, q)| q.is_finite())
        .map(|(code, q)| (code.as_str(), *q))
        .collect()
}

/// The database half of one scrape, as the metrics-api snapshot.
/// Live quotes come from the in-memory `LiveRates` refreshed by `Job::ExchangeRates`,
/// matching 3.x `exchange_rates.to_usd` (`app/metrics.py:473`), and fall back to each
/// reading's stored `priced_usd` when quotes are absent (except `UNPRICED_BY_DESIGN`).
pub fn snapshot(conn: &Connection, now: f64, rates: &Rates) -> Value {
    let deployments = query(conn, "SELECT * FROM deployments ORDER BY slug");
    json!({
        "title": "CashPilotClub",
        "version": crate::store_bridge::release().current.as_str(),
        "now": now,
        "workers": query(conn, "SELECT * FROM workers ORDER BY name"),
        "earnings_summary": earnings_summary(conn, rates),
        "fiat": finite_quotes(&rates.fiat),
        "crypto_usd": finite_quotes(&rates.crypto_usd),
        "deployments": deployments,
        "services_available_total": live_routes::load_catalog().services().len(),
        "health_scores": health_scores(conn),
    })
}

/// Last database snapshot and when it was taken (3.x `_last_refresh`).
/// `refresh` lets one scrape at a time rebuild the snapshot, so concurrent
/// cache misses inside one window count a refresh once.
#[derive(Clone, Default)]
pub struct Cache {
    slot: Arc<Mutex<Option<(f64, Value)>>>,
    refresh: Arc<tokio::sync::Mutex<()>>,
}

impl Cache {
    fn fresh(&self, now: f64) -> Option<Value> {
        self.slot
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .filter(|(at, _)| now - at < REFRESH_TTL)
            .map(|(_, data)| data)
    }
}

/// GET /metrics after `enforce_server_auth` passed the token gate (app/metrics.py:342-352).
pub async fn scrape(store: Arc<ServerStore>, cache: Cache, rates: LiveRates) -> Response {
    let now = unix_now();
    let mut data = match cache.fresh(now) {
        Some(data) => data,
        None => {
            let _refreshing = cache.refresh.lock().await;
            // Another scrape may have refreshed while this one waited.
            match cache.fresh(now) {
                Some(data) => data,
                None => {
                    let live_rates = rates.snapshot();
                    let fresh = tokio::task::spawn_blocking(move || {
                        store.with_connection(|conn| snapshot(conn, now, &live_rates))
                    })
                    .await
                    .unwrap_or_else(|_| json!({}));
                    // Counted once per refresh, never per cached scrape (3.x `_refresh_gauges`).
                    cashpilot_metrics_api::live::refreshed(&fresh, now);
                    if let Ok(mut slot) = cache.slot.lock() {
                        *slot = Some((now, fresh.clone()));
                    }
                    fresh
                }
            }
        }
    };
    let start = process_start();
    data["created_at"] = json!(start);
    data["uptime_seconds"] = json!(now - start);
    (
        [(header::CONTENT_TYPE, cashpilot_metrics_api::CONTENT_TYPE)],
        cashpilot_metrics_api::live::exposition(&data),
    )
        .into_response()
}

/// 3.x `_MetricsMiddleware` (app/metrics.py:309-340). In 3.x it is the
/// innermost middleware: it runs after `_SameOriginMiddleware` (app/main.py:4268)
/// and around the routes, whose auth dependencies answer 401/403. The Rust
/// `enforce_server_auth` does both CSRF and route auth, so this layer sits
/// outside it and leaves out only the CSRF refusals 3.x never sees here.
pub async fn track(request: Request, next: Next) -> Response {
    let base_path = request
        .extensions()
        .get::<RequestBasePath>()
        .map(|b| b.0.clone())
        .unwrap_or_default();
    if should_refuse_csrf(request.method(), request.headers(), &base_path) {
        return next.run(request).await;
    }
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    if !cashpilot_metrics_api::live::http_started(&method, &path) {
        return next.run(request).await;
    }
    let started = Instant::now();
    let response = if path == "/metrics/" {
        // Starlette redirect_slashes: any method on /metrics/ gets a 307 to /metrics.
        let mut target = format!("{base_path}/metrics");
        if let Some(query) = request.uri().query() {
            target.push('?');
            target.push_str(query);
        }
        Redirect::temporary(&target).into_response()
    } else {
        next.run(request).await
    };
    cashpilot_metrics_api::live::http_finished(
        &method,
        &path,
        response.status().as_u16(),
        started.elapsed().as_secs_f64(),
        unix_now(),
    );
    response
}

/// 3.x `record_login` (app/metrics.py:567-571): `cashpilot_login_attempts_total{result}`.
/// Harmless while metrics are disabled: the registry is only rendered by GET /metrics.
pub fn record_login(success: bool) {
    let result = if success { "success" } else { "failure" };
    cashpilot_metrics_api::live::inc("login_attempts_total", &[result], 1.0, unix_now());
}

/// 3.x `record_rate_limit` (app/metrics.py:574-578): `cashpilot_login_rate_limited_total`.
pub fn record_rate_limit() {
    cashpilot_metrics_api::live::inc("login_rate_limited_total", &[], 1.0, unix_now());
}

/// 3.x `record_captcha_failure` (app/metrics.py:581-585):
/// `cashpilot_login_captcha_failed_total{reason}`, reason `missing`, `rejected` or `unavailable`.
pub fn record_captcha_failure(reason: &str) {
    cashpilot_metrics_api::live::inc("login_captcha_failed_total", &[reason], 1.0, unix_now());
}

/// Resolve a canonical service label from the catalog or `custom_services` table so
/// raw untrusted client text never becomes a Prometheus label.
fn canonical_service_label(store: &ServerStore, slug: &str) -> String {
    if let Some(svc) = crate::live_routes::load_catalog().get(slug) {
        return svc.slug().to_owned();
    }
    if let Ok(Some(saved)) = store.with_connection(|conn| {
        use rusqlite::OptionalExtension as _;
        conn.query_row(
            "SELECT slug FROM custom_services WHERE slug = ?1",
            [slug],
            |r| r.get::<_, String>(0),
        )
        .optional()
    }) {
        return saved;
    }
    "unknown".to_owned()
}

/// 3.x `record_container_lifecycle` (app/metrics.py:559-564):
/// `cashpilot_container_lifecycle_total{action, service}`.
pub fn record_container_lifecycle(store: &ServerStore, action: &str, slug: &str) {
    let canonical_action = match action {
        "deploy" => "deploy",
        "stop" => "stop",
        "restart" => "restart",
        "start" => "start",
        "remove" => "remove",
        _ => return,
    };
    let service = canonical_service_label(store, slug);
    cashpilot_metrics_api::live::inc(
        "container_lifecycle_total",
        &[canonical_action, &service],
        1.0,
        unix_now(),
    );
}

/// 3.x `record_notify_delivery` (app/metrics.py:550-557):
/// `cashpilot_notify_delivery_total{result}` and `cashpilot_notify_last_success_timestamp`.
pub fn record_notify_delivery(delivered: bool) {
    let now = unix_now();
    let result = if delivered { "success" } else { "error" };
    cashpilot_metrics_api::live::inc("notify_delivery_total", &[result], 1.0, now);
    if delivered {
        cashpilot_metrics_api::live::set("notify_last_success_timestamp", now);
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    /// 3.x values balances at the current quote: a quote change moves the USD gauge.
    #[test]
    fn a_quote_change_moves_the_usd_gauge() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE earnings (id INTEGER PRIMARY KEY, platform TEXT, balance REAL, \
               currency TEXT, date TEXT, source TEXT DEFAULT 'server', account_id TEXT DEFAULT '', \
               earned REAL, fx_rate_usd REAL); \
             CREATE TABLE source_accounts (id TEXT, platform TEXT, source TEXT, account_id TEXT, \
               retired INTEGER DEFAULT 0); \
             CREATE TABLE account_rules (stream TEXT, effective TEXT, canonical TEXT); \
             INSERT INTO source_accounts (id, platform, source, account_id) \
               VALUES ('s1', 'mysterium', 'server', '');  \
             INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd) \
               VALUES ('mysterium', 20, 'MYST', date('now'), 0.05);",
        )
        .unwrap();
        let usd = |quote: f64| {
            let mut rates = cashpilot_pricing::Rates::default();
            rates.crypto_usd.insert("MYST".into(), quote);
            let data = super::snapshot(&conn, 0.0, &rates);
            let text = cashpilot_metrics_api::exposition(&data);
            text.lines()
                .find(|l| l.starts_with("cashpilot_earnings_balance_usd{platform=\"mysterium\"}"))
                .map(str::to_owned)
        };
        assert_eq!(
            usd(0.25).as_deref(),
            Some("cashpilot_earnings_balance_usd{platform=\"mysterium\"} 5.0")
        );
        assert_eq!(
            usd(0.5).as_deref(),
            Some("cashpilot_earnings_balance_usd{platform=\"mysterium\"} 10.0")
        );
        // 3.x multiplies by any quote it holds: a 0 or negative quote prices the holding,
        // and the stored `priced_usd` (20 x 0.05 = 1) is only for a missing quote.
        assert_eq!(
            usd(0.0).as_deref(),
            Some("cashpilot_earnings_balance_usd{platform=\"mysterium\"} 0.0")
        );
        assert_eq!(
            usd(-0.5).as_deref(),
            Some("cashpilot_earnings_balance_usd{platform=\"mysterium\"} -10.0")
        );
    }

    #[test]
    fn login_hooks_feed_the_3x_auth_families() {
        super::record_login(false);
        super::record_rate_limit();
        super::record_captcha_failure("rejected");
        let text = cashpilot_metrics_api::live::exposition(&serde_json::json!({}));
        for line in [
            "# HELP cashpilot_login_captcha_failed_total Login attempts refused by the sign-in CAPTCHA check, by reason\n",
            "cashpilot_login_captcha_failed_total{reason=\"rejected\"} 1.0\n",
            "cashpilot_login_attempts_total{result=\"failure\"} 1.0\n",
            "cashpilot_login_rate_limited_total 1.0\n",
        ] {
            assert!(text.contains(line), "missing {line:?} in\n{text}");
        }
    }

    #[test]
    fn record_heartbeat_bounds_worker_label_cardinality_and_length() {
        let mut table = super::HeartbeatWorkerLabels::default();
        let long_name = "w".repeat(200);
        assert_eq!(table.resolve(&long_name), "other");
        assert_eq!(table.seen.len(), 0);

        for i in 0..super::MAX_HEARTBEAT_WORKER_LABELS {
            let name = format!("fleet-worker-{i}");
            assert_eq!(table.resolve(&name), name.as_str());
        }
        assert_eq!(table.seen.len(), super::MAX_HEARTBEAT_WORKER_LABELS);
        assert_eq!(table.resolve("fleet-worker-0"), "fleet-worker-0");
        assert_eq!(table.resolve("excess-worker-a"), "other");
        assert_eq!(table.resolve("excess-worker-b"), "other");
        assert_eq!(table.seen.len(), super::MAX_HEARTBEAT_WORKER_LABELS);

        // Exercise the global hook with one normal worker and one overlong name so the
        // process-wide table stays clean for other tests in this binary.
        super::record_heartbeat("normal-fleet-box");
        super::record_heartbeat(&long_name);
        let text = cashpilot_metrics_api::live::exposition(&serde_json::json!({}));
        assert!(
            text.contains("cashpilot_heartbeats_total{worker=\"normal-fleet-box\"} 1.0\n"),
            "normal worker name must keep its exact label in:\n{text}"
        );
        assert!(
            !text.contains(&long_name),
            "overlong worker name must not enter the registry"
        );
        assert!(
            text.contains("cashpilot_heartbeats_total{worker=\"other\"}"),
            "overflow worker heartbeats must be counted under worker=\"other\""
        );
    }
}

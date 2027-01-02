//! SQL ports of the Go `internal/store` reads and writes the earnings rows use
//! (`store.go`, `payouts.go`, `removed.go`) at `9aeb83bc`. Every statement keeps
//! Go's text so a Go database reads and writes the same way.

use cashpilot_desktop_app::EarningsRecord;
use cashpilot_desktop_runtime::crypto::MasterKey;
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Go `store.EarningsRecord` with its JSON-hidden fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoredEarnings {
    pub account_id: String,
    pub platform: String,
    pub balance: f64,
    pub currency: String,
    pub error: String,
    pub error_kind: String,
    pub pool_address_hash: String,
    pub fx_rate_usd: Option<f64>,
    pub created_at: String,
}

impl StoredEarnings {
    /// The JSON shape the window gets (Go tags hide account and pool hash).
    pub fn to_record(&self) -> EarningsRecord {
        EarningsRecord {
            platform: self.platform.clone(),
            balance: self.balance,
            currency: self.currency.clone(),
            error: self.error.clone(),
            error_kind: self.error_kind.clone(),
            fx_rate_usd: self.fx_rate_usd,
            created_at: self.created_at.clone(),
        }
    }
}

/// Go `store.Payout` (`internal/store/payouts.go:19-29`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Payout {
    pub id: i64,
    pub platform: String,
    pub amount: f64,
    pub currency: String,
    pub fx_rate_usd: Option<f64>,
    pub method: String,
    pub paid_on: String,
    pub created_at: String,
}

fn valid_rate(rate: Option<f64>) -> Option<f64> {
    rate.filter(|r| r.is_finite() && *r > 0.0)
}

/// Go `ListLatestEarnings` (`store.go:757-790`). A failed or truncated read is
/// empty, as Go returns nil.
pub fn list_latest_earnings(conn: &Connection) -> Vec<StoredEarnings> {
    let read = || -> rusqlite::Result<Vec<StoredEarnings>> {
        let mut stmt = conn.prepare(
            "SELECT e.platform, e.balance, e.currency, e.error, e.error_kind, e.created_at, e.pool_address_hash, e.fx_rate_usd, e.account_id \
             FROM earnings e \
             INNER JOIN ( \
                 SELECT platform, MAX(id) AS mx FROM earnings GROUP BY platform \
             ) latest ON e.id = latest.mx \
             ORDER BY e.platform",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(StoredEarnings {
                platform: row.get(0)?,
                balance: row.get(1)?,
                currency: row.get(2)?,
                error: row.get(3)?,
                error_kind: row.get(4)?,
                created_at: row.get(5)?,
                pool_address_hash: row.get(6)?,
                fx_rate_usd: valid_rate(row.get(7)?),
                account_id: row.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        // Go skips a row that does not scan but fails the whole read on rows.Err().
        for row in rows {
            match row {
                Ok(r) => out.push(r),
                Err(rusqlite::Error::FromSqlConversionFailure(..))
                | Err(rusqlite::Error::InvalidColumnType(..)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    };
    read().unwrap_or_default()
}

/// Go `LatestBalanceCurrency` (`store.go:793-810`).
pub fn latest_balance_currency(
    conn: &Connection,
    platform: &str,
    pool: bool,
    pool_address_hash: &str,
) -> rusqlite::Result<String> {
    conn.query_row(
        "SELECT currency FROM earnings \
         WHERE platform = ?1 AND error = '' AND \
             CASE WHEN ?2 THEN pool_address_hash = ?3 \
             ELSE id > COALESCE((SELECT after_id FROM earnings_currency_cutoffs WHERE platform = ?4), 0) \
             END \
         ORDER BY id DESC LIMIT 1",
        params![platform, pool, pool_address_hash, platform],
        |row| row.get(0),
    )
    .optional()
    .map(Option::unwrap_or_default)
}

/// Go `ListPayouts` (`payouts.go:91-118`): one platform, or all when empty,
/// newest first. Errors are returned: an unread ledger is unknown.
pub fn list_payouts(conn: &Connection, platform: &str) -> rusqlite::Result<Vec<Payout>> {
    let mut stmt = conn.prepare(
        "SELECT id, platform, amount, currency, fx_rate_usd, method, paid_on, created_at \
         FROM payouts \
         WHERE ?1 = '' OR platform = ?2 \
         ORDER BY paid_on DESC, id DESC",
    )?;
    let rows = stmt.query_map(params![platform, platform], payout_row)?;
    rows.collect()
}

fn payout_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Payout> {
    Ok(Payout {
        id: row.get(0)?,
        platform: row.get(1)?,
        amount: row.get(2)?,
        currency: row.get(3)?,
        fx_rate_usd: valid_rate(row.get(4)?),
        method: row.get(5)?,
        paid_on: row.get(6)?,
        created_at: row.get(7)?,
    })
}

/// Go `ListPayoutsInRange`: the payouts of `start` through `end` (`YYYY-MM-DD`), oldest
/// first. An empty `start` has no lower limit.
pub fn payouts_in_range(
    conn: &Connection,
    start: &str,
    end: &str,
) -> rusqlite::Result<Vec<Payout>> {
    let mut stmt = conn.prepare(
        "SELECT id, platform, amount, currency, fx_rate_usd, method, paid_on, created_at \
         FROM payouts WHERE paid_on >= ?1 AND paid_on <= ?2 ORDER BY paid_on, id",
    )?;
    let rows = stmt.query_map([start, end], payout_row)?;
    rows.collect()
}

/// Go `AddPayout` (`payouts.go:48-64`). `now_rfc3339nano` is Go's
/// `time.Now().UTC().Format(time.RFC3339Nano)`; `today` its `2006-01-02`.
pub fn add_payout(
    tx: &Transaction<'_>,
    mut p: Payout,
    today: &str,
    now_rfc3339nano: &str,
) -> rusqlite::Result<Payout> {
    if p.paid_on.is_empty() {
        p.paid_on = today.to_owned();
    }
    p.created_at = now_rfc3339nano.to_owned();
    let rate = valid_rate(p.fx_rate_usd);
    p.fx_rate_usd = rate;
    p.id = tx.query_row(
        "INSERT INTO payouts(platform, amount, currency, fx_rate_usd, method, paid_on, created_at) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7) RETURNING id",
        params![
            p.platform,
            p.amount,
            p.currency,
            rate,
            p.method,
            p.paid_on,
            p.created_at
        ],
        |row| row.get(0),
    )?;
    Ok(p)
}

/// Go `DeletePayout` (`payouts.go:71-80`).
pub fn delete_payout(tx: &Transaction<'_>, id: i64) -> rusqlite::Result<bool> {
    Ok(tx.execute("DELETE FROM payouts WHERE id = ?1", [id])? > 0)
}

/// Whether `slug` is an active (not soft-deleted) user custom service.
pub fn is_active_custom_service(conn: &Connection, slug: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM custom_services WHERE slug = ?1 AND deleted = 0)",
        [slug],
        |row| row.get(0),
    )
}

/// Go `ClearRemoved` (`removed.go:60-63`).
pub fn clear_removed(tx: &Transaction<'_>, slug: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM removed_services WHERE slug = ?1", [slug])?;
    Ok(())
}

/// Go `RecordEvent` (`store.go:662-666`).
pub fn record_event(
    tx: &Transaction<'_>,
    slug: &str,
    event: &str,
    detail: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO runtime_events(slug, event, detail, created_at) VALUES(?1, ?2, ?3, datetime('now'))",
        params![slug, event, detail],
    )?;
    Ok(())
}

/// Save the service detail JSON, replacing any previous breakdown for this service.
pub fn save_service_detail(
    tx: &Transaction<'_>,
    slug: &str,
    detail_json: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO service_details(slug, detail, updated_at) VALUES(?1, ?2, datetime('now')) \
         ON CONFLICT(slug) DO UPDATE SET detail = excluded.detail, updated_at = excluded.updated_at",
        params![slug, detail_json],
    )?;
    Ok(())
}

/// Return the latest successful earnings row for this platform, if any. `account` limits
/// it to one account id.
pub fn latest_successful_earning(
    conn: &Connection,
    platform: &str,
    account: Option<&str>,
) -> rusqlite::Result<Option<StoredEarnings>> {
    conn.query_row(
        "SELECT platform, balance, currency, error, error_kind, created_at, pool_address_hash, fx_rate_usd, account_id \
         FROM earnings \
         WHERE platform = ?1 AND error = '' AND (?2 IS NULL OR account_id=?2) \
         ORDER BY id DESC LIMIT 1",
        params![platform,account],
        |row| {
            Ok(StoredEarnings {
                platform: row.get(0)?,
                balance: row.get(1)?,
                currency: row.get(2)?,
                error: row.get(3)?,
                error_kind: row.get(4)?,
                created_at: row.get(5)?,
                pool_address_hash: row.get(6)?,
                fx_rate_usd: valid_rate(row.get(7)?),
                account_id: row.get(8)?,
            })
        },
    )
    .optional()
}

/// When each service was asked for its balance the last time, whatever the answer was.
pub fn last_asked(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare(
        "SELECT platform, created_at FROM earnings \
         WHERE id IN (SELECT MAX(id) FROM earnings GROUP BY platform)",
    )?
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

/// Go `Store.accountKey`: HMAC-SHA256 of the master key over
/// `desktop/account-lookup/v1` (`store.go:278-280`).
pub fn account_key(master: &MasterKey) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(master.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(b"desktop/account-lookup/v1");
    mac.finalize().into_bytes().into()
}

fn account_lookup(master: &MasterKey, platform: &str, selector: &str) -> Vec<u8> {
    let key = account_key(master);
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&key).expect("HMAC key");
    mac.update(platform.as_bytes());
    mac.update(&[0]);
    mac.update(selector.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// The id of a provider account that was read here before.
pub fn known_account_id(
    conn: &Connection,
    master: &MasterKey,
    platform: &str,
    selector: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT account_id FROM earnings_accounts WHERE platform=?1 AND lookup=?2",
        params![platform, account_lookup(master, platform, selector)],
        |row| row.get(0),
    )
    .optional()
}

/// Go `Store.accountID` (`store.go:709-725`): the installation-local UUID of
/// one provider account, minted on first sight.
pub fn account_id(
    tx: &Transaction<'_>,
    master: &MasterKey,
    platform: &str,
    selector: &str,
) -> rusqlite::Result<String> {
    if let Some(id) = known_account_id(tx, master, platform, selector)? {
        return Ok(id);
    }
    let lookup = account_lookup(master, platform, selector);
    let id = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO earnings_accounts(platform, lookup, account_id) VALUES(?1,?2,?3)",
        params![platform, lookup, id],
    )?;
    Ok(id)
}

/// Go `saveEarnings` (`store.go:734-755`).
pub fn insert_earnings(tx: &Transaction<'_>, record: &mut StoredEarnings) -> rusqlite::Result<()> {
    if !record.balance.is_finite() {
        return Err(rusqlite::Error::InvalidParameterName(
            "non-finite balance".into(),
        ));
    }
    record.fx_rate_usd = valid_rate(record.fx_rate_usd);
    tx.execute(
        "INSERT INTO earnings(platform, balance, currency, error, error_kind, created_at, pool_address_hash, fx_rate_usd, account_id) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            record.platform,
            record.balance,
            record.currency,
            record.error,
            record.error_kind,
            record.created_at,
            record.pool_address_hash,
            record.fx_rate_usd,
            record.account_id
        ],
    )?;
    Ok(())
}

/// Go `store.DailyBalance`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DailyBalance {
    pub account_id: String,
    pub platform: String,
    pub currency: String,
    pub day: String,
    pub balance: f64,
    pub pool_address_hash: String,
    pub fx_rate_usd: Option<f64>,
}

/// Go `ListLatestAccountBalances` (`store.go:841-862`): each account's latest
/// successful reading however old. A failed read is empty, as Go's nil.
pub fn list_latest_account_balances(conn: &Connection) -> Vec<DailyBalance> {
    let read = || -> rusqlite::Result<Vec<DailyBalance>> {
        let mut stmt = conn.prepare(
            "SELECT e.platform, e.currency, date(e.created_at) AS day, e.balance, e.pool_address_hash, e.fx_rate_usd, e.account_id \
             FROM earnings e \
             INNER JOIN ( \
                 SELECT MAX(id) AS mx FROM earnings \
                 WHERE error = '' AND account_id != '' \
                 GROUP BY platform, account_id \
             ) latest ON e.id = latest.mx \
             ORDER BY e.platform, e.account_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DailyBalance {
                platform: row.get(0)?,
                currency: row.get(1)?,
                day: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                balance: row.get(3)?,
                pool_address_hash: row.get(4)?,
                fx_rate_usd: valid_rate(row.get(5)?),
                account_id: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            match row {
                Ok(r) => out.push(r),
                Err(rusqlite::Error::FromSqlConversionFailure(..))
                | Err(rusqlite::Error::InvalidColumnType(..)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    };
    read().unwrap_or_default()
}

/// Go `readDailyBalances(daysBack, now, strict=true)` (`store.go:912-932`):
/// the latest successful row per platform, account and UTC day since the cutoff.
pub fn daily_balances(
    conn: &Connection,
    days_back: i64,
    now_ms: i64,
) -> rusqlite::Result<Vec<DailyBalance>> {
    let since = chrono::DateTime::from_timestamp_millis(now_ms)
        .and_then(|t| t.checked_sub_signed(chrono::Duration::days(days_back)))
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let mut stmt = conn.prepare(
        "SELECT e.platform, e.currency, date(e.created_at) AS day, e.balance, e.pool_address_hash, e.fx_rate_usd, e.account_id \
         FROM earnings e \
         JOIN ( \
             SELECT platform, date(created_at) AS day, MAX(id) AS mx \
             FROM earnings \
             WHERE error = '' AND date(created_at) >= ?1 \
             GROUP BY platform, date(created_at), account_id \
         ) latest \
             ON e.id = latest.mx \
         WHERE e.error = '' \
         ORDER BY day, e.platform, e.id",
    )?;
    let rows = stmt.query_map([since], daily_balance_row)?;
    rows.collect()
}

fn daily_balance_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DailyBalance> {
    Ok(DailyBalance {
        platform: row.get(0)?,
        currency: row.get(1)?,
        day: row.get(2)?,
        balance: row.get(3)?,
        pool_address_hash: row.get(4)?,
        fx_rate_usd: valid_rate(row.get(5)?),
        account_id: row.get(6)?,
    })
}

/// Go `ListIncomeDailyReadings`: the last good row of each UTC day through `end`
/// (`YYYY-MM-DD`, empty for all), for every payout address and account by itself, oldest
/// first.
pub fn income_daily_readings(conn: &Connection, end: &str) -> rusqlite::Result<Vec<DailyBalance>> {
    let mut stmt = conn.prepare(
        "SELECT platform, currency, date(created_at) AS day, balance, pool_address_hash, fx_rate_usd, account_id \
         FROM earnings WHERE id IN ( \
             SELECT MAX(id) FROM earnings \
             WHERE error = '' AND (?1 = '' OR date(created_at) <= ?1) \
             GROUP BY platform, date(created_at), pool_address_hash, account_id \
         ) ORDER BY day, platform, id",
    )?;
    let rows = stmt.query_map([end], daily_balance_row)?;
    rows.collect()
}

/// Go `Deployments()` slugs, strict (`store.go:628-660`).
pub fn deployment_slugs(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT slug FROM deployments ORDER BY slug")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

/// List deployment slugs leniently, skipping any row whose `slug` fails to scan
/// (logging the error) rather than aborting the list.
pub fn list_deployment_slugs_lenient(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT slug FROM deployments ORDER BY slug")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(slug) => out.push(slug),
            Err(
                err @ (rusqlite::Error::FromSqlConversionFailure(..)
                | rusqlite::Error::InvalidColumnType(..)),
            ) => {
                eprintln!("store: skip unreadable deployment row: {err}");
            }
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

/// Go `RemovedSlugs` (`removed.go:67-82`), strict.
pub fn removed_slugs(conn: &Connection) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    let mut stmt = conn.prepare("SELECT slug FROM removed_services")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

/// One fleet device as the reminders read it (Go `FleetDevices()`, strict).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FleetDeviceRow {
    pub name: String,
    pub kind: String,
    pub status: String,
    pub services: Vec<String>,
    pub last_seen: String,
}

/// Go `readFleetDevices(strict=true)` (`store.go:1227-1260`).
pub fn fleet_devices(conn: &Connection) -> Result<Vec<FleetDeviceRow>, String> {
    type Raw = (String, String, String, String, String);
    let read = || -> rusqlite::Result<Vec<Raw>> {
        let mut stmt = conn.prepare(
            "SELECT name, kind, status, services, last_seen FROM fleet_devices ORDER BY kind, name",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        rows.collect()
    };
    let mut out = Vec::new();
    for (name, kind, status, services, last_seen) in read().map_err(|e| e.to_string())? {
        let services: Option<Vec<String>> = serde_json::from_str(&services)
            .map_err(|e| format!("fleet device {name}: its service list does not read ({e})"))?;
        out.push(FleetDeviceRow {
            name,
            kind,
            status,
            services: services.unwrap_or_default(),
            last_seen,
        });
    }
    Ok(out)
}

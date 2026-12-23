use std::collections::BTreeMap;

use cashpilot_store_server::upgrade_to_v4;
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{
    Connection, Result,
    backup::{Backup, StepResult},
    params,
};
use serde::Serialize;

use crate::{Context, HealthCounts, QuietVerdict, Reading, quiet_verdict};

/// The shared migration requires a file. Only the empty schema ever lives
/// there. The caller seeds the in-memory copy after the directory is gone.
pub(crate) fn synthetic_db() -> Result<Connection, Box<dyn std::error::Error + Send + Sync>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("empty.db");
<<<<<<< HEAD
    upgrade_to_v4(&path)?;
=======
    migrate(&path, CredentialMigration::SkipForCompatibility)?;
    cashpilot_store_server::upgrade::upgrade_to_v4(&path)?;
>>>>>>> bf2f0289839fe9fff36bb49bca681f5766703ee4
    let source = Connection::open(path)?;
    let mut db = Connection::open_in_memory()?;
    if !matches!(Backup::new(&source, &mut db)?.step(-1)?, StepResult::Done) {
        return Err("incomplete schema copy".into());
    }
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(db)
}

#[derive(Serialize)]
pub(crate) struct Score {
    slug: String,
    name: String,
    #[serde(flatten)]
    counts: HealthCounts,
    score: f64,
    uptime_pct: Option<f64>,
}

pub(crate) fn scores(
    db: &Connection,
    context: &Context,
    now: DateTime<Utc>,
    days: u8,
) -> Result<Vec<Score>> {
    db.prepare(
        "SELECT slug, SUM(event = 'restart'), SUM(event = 'crash'), SUM(event = 'stop'),
                SUM(event = 'check_ok'), SUM(event IN ('check_ok', 'check_down'))
         FROM health_events
         WHERE created_at >= datetime(?1, 'unixepoch', ?2)
         GROUP BY slug ORDER BY slug",
    )?
    .query_map(params![now.timestamp(), format!("-{days} days")], |row| {
        let slug: String = row.get(0)?;
        let counts = HealthCounts {
            restarts: row.get(1)?,
            crashes: row.get(2)?,
            stops: row.get(3)?,
            uptime_checks: row.get(4)?,
            total_checks: row.get(5)?,
        };
        Ok(Score {
            name: context.names.get(&slug).unwrap_or(&slug).clone(),
            slug,
            counts,
            score: counts.score(),
            uptime_pct: counts.uptime_pct(),
        })
    })?
    .collect()
}

#[derive(Serialize)]
pub(crate) struct Flatline {
    platform: String,
    #[serde(flatten)]
    verdict: QuietVerdict,
    balance: f64,
    currency: String,
    last_recorded: NaiveDate,
}

/// Query one accrual series per account and day (`app/database.py:5646-5666`, `_ACCRUAL`),
/// restricted to platforms that recorded a reading on or after `today`.
pub fn query_flatline_readings(
    db: &Connection,
    today: NaiveDate,
) -> Result<BTreeMap<String, Vec<Reading>>> {
    // The date predicate selects platforms, not rows. A slow service may
    // have last earned well before the window used to estimate its rhythm.
    // One series per account (`_ACCRUAL` in `app/earning_accounts.py:87-140`),
    // so two accounts or moving to an account with a higher balance never mask a flatline.
    let has_accounts: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='source_accounts')",
        [],
        |r| r.get(0),
    )?;
    let sql = if has_accounts {
        "WITH rules AS (SELECT stream, effective, canonical FROM account_rules),
         intervals AS (
             SELECT *, LAG(canonical) OVER changes AS prior,
                       LEAD(effective) OVER changes AS until
             FROM rules WINDOW changes AS (PARTITION BY stream ORDER BY effective)
         ),
         registered AS (
             SELECT e.*, a.id AS stream,
                    COALESCE(r.canonical, a.id) AS series
             FROM earnings e JOIN source_accounts a USING(platform, source, account_id)
             LEFT JOIN intervals r ON r.stream = a.id AND r.effective <= e.date
                  AND (r.until IS NULL OR r.until > e.date)
         ),
         ranked AS (
             SELECT platform, source, account_id, series, date, balance, currency,
                    ROW_NUMBER() OVER (PARTITION BY platform, series, date
                        ORDER BY date DESC, CASE WHEN series = 'legacy' THEN id END DESC,
                                 (source = 'server') DESC, (earned IS NOT NULL) DESC,
                                 source, account_id, id DESC) AS rn
             FROM registered
         )
         SELECT platform, CAST(series AS TEXT) AS flat_series, date, balance, currency
         FROM ranked
         WHERE rn = 1
           AND platform IN (SELECT platform FROM earnings WHERE date >= ?1)
         ORDER BY platform, date, source, account_id, flat_series"
    } else {
        "SELECT platform, source, date, balance, currency
         FROM earnings
         WHERE platform IN (SELECT platform FROM earnings WHERE date >= ?1)
         ORDER BY platform, date, source"
    };
    let mut stmt = db.prepare(sql)?;
    let today_str = today.to_string();
    let mut rows = stmt.query([&today_str])?;
    let mut platforms = BTreeMap::<String, Vec<Reading>>::new();
    while let Some(row) = rows.next()? {
        let raw_day = row.get::<_, String>(2)?;
        let Some(day) = raw_day.get(..10).and_then(|s| s.parse::<NaiveDate>().ok()) else {
            continue;
        };
        let balance = row.get::<_, Option<f64>>(3)?.unwrap_or_default();
        let text_or = |index: usize, default: &str| -> Result<String> {
            Ok(row
                .get::<_, Option<String>>(index)?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default.to_owned()))
        };
        platforms.entry(row.get(0)?).or_default().push(Reading {
            source: text_or(1, "server")?,
            day,
            balance,
            currency: text_or(4, "USD")?.to_uppercase(),
        });
    }
    Ok(platforms)
}

pub(crate) fn flatlines(
    db: &Connection,
    context: &Context,
    today: NaiveDate,
) -> Result<Vec<Flatline>> {
    let platforms = query_flatline_readings(db, today)?;
    Ok(platforms
        .into_iter()
        .filter_map(|(platform, readings)| {
            let quiet = context.quiet_days.get(&platform).copied();
            let verdict = quiet_verdict(&readings, today, quiet, None)?;
            let latest = readings.last()?;
            Some(Flatline {
                platform,
                verdict,
                balance: latest.balance,
                currency: latest.currency.clone(),
                last_recorded: latest.day,
            })
        })
        .collect())
}

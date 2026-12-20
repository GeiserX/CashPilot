//! SQLite persistence for per-container hourly usage and cumulative network baselines.
//!
//! Ported line-for-line from Go `internal/store/usage.go:17-203`.

use cashpilot_store_desktop::Store;
use rusqlite::params;
use std::collections::BTreeMap;

/// How long hourly usage is kept (`internal/store/usage.go:45`, 35 days).
pub const USAGE_RETENTION_SECS: i64 = 35 * 24 * 3600;

/// How long network counter baselines are kept (`internal/store/usage.go:193`, 24 hours).
pub const BASELINE_RETENTION_SECS: i64 = 24 * 3600;

/// One container's aggregated row for one UTC hour (`internal/store/usage.go:50-69`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageHour {
    pub container: String,
    pub hour: i64,
    pub slug: String,
    pub beats: i64,
    pub cpu_sum: f64,
    pub cpu_n: i64,
    pub mem_sum: f64,
    pub mem_n: i64,
    pub rx_bytes: Option<i64>,
    pub tx_bytes: Option<i64>,
    pub net_seconds: f64,
    pub no_counters: i64,
    pub traffic_lost: i64,
}

/// Last cumulative network counters seen for a container id (`internal/store/usage.go:73-76`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageBaseline {
    pub rx: i64,
    pub tx: i64,
    pub seen_at: f64,
}

/// Read baselines, run `fold` inside one write transaction, and upsert both hourly rows
/// and new baselines (`internal/store/usage.go:89-136`).
pub fn record_usage<F>(store: &mut Store, mut fold: F) -> cashpilot_store_desktop::Result<()>
where
    F: FnMut(&BTreeMap<String, UsageBaseline>) -> (Vec<UsageHour>, BTreeMap<String, UsageBaseline>),
{
    store.write(|tx| {
        // Store::write already uses BEGIN IMMEDIATE (taking the write lock before reading),
        // matching Go's `DELETE FROM usage_counters WHERE 0` lock-upgrade (`usage.go:93`).
        let mut baselines = BTreeMap::new();
        {
            let mut stmt =
                tx.prepare("SELECT container_id, rx_bytes, tx_bytes, seen_at FROM usage_counters")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let b = UsageBaseline {
                    rx: row.get(1)?,
                    tx: row.get(2)?,
                    seen_at: row.get(3)?,
                };
                baselines.insert(id, b);
            }
        }

        let (hourly_rows, next_baselines) = fold(&baselines);

        {
            let mut stmt = tx.prepare(
                "INSERT INTO usage_hourly (container, hour, slug, beats, cpu_sum, cpu_n, mem_sum, mem_n, \
                 rx_bytes, tx_bytes, net_seconds, no_counters, traffic_lost) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
                 ON CONFLICT(container, hour) DO UPDATE SET \
                 slug = excluded.slug, \
                 beats = beats + excluded.beats, \
                 cpu_sum = cpu_sum + excluded.cpu_sum, \
                 cpu_n = cpu_n + excluded.cpu_n, \
                 mem_sum = mem_sum + excluded.mem_sum, \
                 mem_n = mem_n + excluded.mem_n, \
                 rx_bytes = CASE WHEN excluded.rx_bytes IS NULL THEN rx_bytes \
                 ELSE COALESCE(rx_bytes, 0) + excluded.rx_bytes END, \
                 tx_bytes = CASE WHEN excluded.tx_bytes IS NULL THEN tx_bytes \
                 ELSE COALESCE(tx_bytes, 0) + excluded.tx_bytes END, \
                 net_seconds = net_seconds + excluded.net_seconds, \
                 no_counters = no_counters + excluded.no_counters, \
                 traffic_lost = traffic_lost + excluded.traffic_lost",
            )?;
            for r in &hourly_rows {
                stmt.execute(params![
                    r.container,
                    r.hour,
                    r.slug,
                    r.beats,
                    r.cpu_sum,
                    r.cpu_n,
                    r.mem_sum,
                    r.mem_n,
                    r.rx_bytes,
                    r.tx_bytes,
                    r.net_seconds,
                    r.no_counters,
                    r.traffic_lost,
                ])?;
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO usage_counters (container_id, rx_bytes, tx_bytes, seen_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(container_id) DO UPDATE SET \
                 rx_bytes = excluded.rx_bytes, \
                 tx_bytes = excluded.tx_bytes, \
                 seen_at = excluded.seen_at",
            )?;
            for (id, b) in &next_baselines {
                stmt.execute(params![id, b.rx, b.tx, b.seen_at])?;
            }
        }

        Ok(())
    })
}

/// Return every hourly row from `since` (Unix seconds) on, ordered by `(container, hour)`
/// (`internal/store/usage.go:157-184`).
pub fn usage_hours(store: &Store, since: i64) -> cashpilot_store_desktop::Result<Vec<UsageHour>> {
    let mut stmt = store.connection().prepare(
        "SELECT container, hour, slug, beats, cpu_sum, cpu_n, mem_sum, mem_n, \
         rx_bytes, tx_bytes, net_seconds, no_counters, traffic_lost \
         FROM usage_hourly WHERE hour >= ?1 ORDER BY container, hour",
    )?;
    let mut rows = stmt.query(params![since])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(UsageHour {
            container: row.get(0)?,
            hour: row.get(1)?,
            slug: row.get(2)?,
            beats: row.get(3)?,
            cpu_sum: row.get(4)?,
            cpu_n: row.get(5)?,
            mem_sum: row.get(6)?,
            mem_n: row.get(7)?,
            rx_bytes: row.get(8)?,
            tx_bytes: row.get(9)?,
            net_seconds: row.get(10)?,
            no_counters: row.get(11)?,
            traffic_lost: row.get(12)?,
        });
    }
    Ok(out)
}

/// Drop hourly rows older than `USAGE_RETENTION_SECS` and baselines older than 24 hours
/// (`internal/store/usage.go:188-196`).
pub fn purge_usage(store: &mut Store, now_unix: i64) -> cashpilot_store_desktop::Result<()> {
    let hour_cutoff = now_unix.saturating_sub(USAGE_RETENTION_SECS);
    let baseline_cutoff = (now_unix.saturating_sub(BASELINE_RETENTION_SECS)) as f64;
    store.write(|tx| {
        tx.execute(
            "DELETE FROM usage_hourly WHERE hour < ?1",
            params![hour_cutoff],
        )?;
        tx.execute(
            "DELETE FROM usage_counters WHERE seen_at < ?1",
            params![baseline_cutoff],
        )?;
        Ok(())
    })
}

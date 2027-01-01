//! Build a shared dashboard from a migrated, synthetic SQLite database.
//! The caller owns the connection, inventory, cached quotes and UTC clock.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use cashpilot_dashboard::{DailyPoint, Dashboard, NativeRow, Status};
use cashpilot_desktop_periods::Periods;
use cashpilot_earnings::{Day, Ledger, Reading, Report, Stream};
use cashpilot_pricing::{Host, Rates};
use cashpilot_readings::{
    DESKTOP_SOURCE, Error as ReadingsError, PoolRow, is_desktop_pool, load_desktop, load_pool,
    load_server,
};
use cashpilot_store_desktop::Store;
use chrono::DateTime;
use rusqlite::{Connection, Transaction, TransactionBehavior};

const CHART_DAYS: usize = 30;

/// Pair each store with its pricing policy. Refresh times are Unix seconds,
/// or `None` if there has been no successful refresh.
#[derive(Clone, Copy)]
pub enum Database<'a> {
    Server {
        db: &'a Connection,
        fiat_updated: Option<i64>,
        crypto_updated: Option<i64>,
    },
    Desktop {
        store: &'a Store,
        display: &'a str,
        updated: Option<i64>,
    },
}

/// Ordered inventory supplied by the host. Only the slug joins to earnings.
#[derive(Clone, Copy, Debug)]
pub struct Service<'a> {
    pub slug: &'a str,
    pub name: &'a str,
    pub status: Status,
}

/// Owned results from one ledger read. Later writes leave this snapshot intact.
#[derive(Debug, PartialEq)]
pub struct Snapshot {
    /// Native rows in inventory order and the pre-bonus valuation.
    pub dashboard: Dashboard,
    /// The report used for each inventory slug, including empty reports.
    pub reports: BTreeMap<String, Report>,
    /// Inclusive UTC day, counted from the Unix epoch.
    pub through: i64,
}

#[derive(Debug)]
pub enum Error {
    InvalidInventory,
    Readings(ReadingsError),
    Ledger(cashpilot_earnings::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInventory => f.write_str("expected unique nonblank service slugs"),
            Self::Readings(error) => write!(f, "cannot load dashboard readings: {error}"),
            Self::Ledger(error) => write!(f, "cannot replay dashboard readings: {error:?}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Readings(error) => Some(error),
            _ => None,
        }
    }
}

fn replay(rows: Vec<(Stream, Reading)>) -> Result<Ledger, Error> {
    // Keep loader order for same-day legacy source ties.
    let mut ledger = Ledger::default();
    for (stream, reading) in rows {
        ledger.upsert(&stream, reading).map_err(Error::Ledger)?;
    }
    Ok(ledger)
}

fn desktop_ledger(store: &Store, inventory: &[Service<'_>], through: i64) -> Result<Ledger, Error> {
    let rows = load_desktop(store).map_err(Error::Readings)?;
    desktop_history(rows, inventory, through)
}

fn desktop_history(
    rows: Vec<(Stream, Reading)>,
    inventory: &[Service<'_>],
    through: i64,
) -> Result<Ledger, Error> {
    let tagged: BTreeSet<_> = rows
        .iter()
        .filter(|(stream, row)| stream.account_id().is_some() && row.day <= through)
        .map(|(stream, _)| stream.platform().to_owned())
        .collect();
    let mut ledger = replay(rows)?;
    for platform in tagged {
        if is_desktop_pool(&platform) && inventory.iter().any(|service| service.slug == platform) {
            // Summing every address would misstate the configured pool balance.
            return Err(Error::Readings(ReadingsError::UnsupportedPool));
        }
        // Desktop #553 excludes unassigned holdings even if a later legacy
        // close exists. Retire only in this as-of view, preserving all gains.
        let legacy = Stream::new(&platform, DESKTOP_SOURCE, None).map_err(Error::Ledger)?;
        if ledger.raw(&legacy).next().is_some() {
            ledger.retire(&legacy).map_err(Error::Ledger)?;
        }
    }
    Ok(ledger)
}

fn server_ledger(db: &Connection) -> Result<Ledger, Error> {
    use cashpilot_account_history::Error as HistoryError;

    // Each loader rechecks its schema. Never retry a failed account read as legacy.
    let version: i32 = db
        .query_row("PRAGMA main.user_version", [], |row| row.get(0))
        .map_err(|error| Error::Readings(ReadingsError::Sqlite(error)))?;
    match version {
        cashpilot_store_server::LEGACY_3X_SCHEMA_PIN => {
            replay(load_server(db).map_err(Error::Readings)?)
        }
        v if cashpilot_store_server::is_supported_account_version(v) => {
            cashpilot_account_history::load(db).map_err(|error| match error {
                HistoryError::UnsupportedSchema => {
                    Error::Readings(ReadingsError::UnsupportedSchema)
                }
                HistoryError::InvalidHistory => Error::Readings(ReadingsError::InvalidReading),
                HistoryError::Sqlite(error) => Error::Readings(ReadingsError::Sqlite(error)),
                HistoryError::Ledger(error) => Error::Ledger(error),
            })
        }
        _ => Err(Error::Readings(ReadingsError::UnsupportedSchema)),
    }
}

/// Read the daily closes through the UTC day containing `now` (Unix seconds).
/// The inventory scopes both the native rows and the pre-bonus valuation.
/// Server v22 restores persisted account rules. Desktop keeps local UUIDs
/// distinct. This blocking call never opens, migrates or writes a database.
pub fn dashboard(
    database: Database<'_>,
    inventory: &[Service<'_>],
    rates: &Rates,
    now: i64,
) -> Result<Dashboard, Error> {
    Ok(snapshot(database, inventory, rates, now)?.dashboard)
}

/// Build the dashboard and retain the reports behind its rows and valuation.
/// Each inventory slug is evaluated once through the UTC day containing `now`
/// (Unix seconds). This uses the same read and validation rules as [`dashboard`].
pub fn snapshot(
    database: Database<'_>,
    inventory: &[Service<'_>],
    rates: &Rates,
    now: i64,
) -> Result<Snapshot, Error> {
    // Ledger reports already contain the recorded prices of winning closes.
    let recorded_usd = BTreeMap::new();
    let through = now.div_euclid(86_400);
    let (ledger, host) = match database {
        Database::Server {
            db,
            fiat_updated,
            crypto_updated,
        } => (
            server_ledger(db)?,
            Host::Server {
                fiat_updated,
                crypto_updated,
                recorded_usd: &recorded_usd,
            },
        ),
        Database::Desktop {
            store,
            display,
            updated,
        } => (
            desktop_ledger(store, inventory, through)?,
            Host::Desktop { display, updated },
        ),
    };

    project(ledger, host, inventory, rates, now)
}

fn project(
    ledger: Ledger,
    host: Host<'_>,
    inventory: &[Service<'_>],
    rates: &Rates,
    now: i64,
) -> Result<Snapshot, Error> {
    let through = now.div_euclid(86_400);
    let mut reports = BTreeMap::new();
    let mut services = Vec::with_capacity(inventory.len());
    for service in inventory {
        if service.slug.trim().is_empty() || reports.contains_key(service.slug) {
            return Err(Error::InvalidInventory);
        }
        let report = ledger.report(service.slug, through);
        services.extend(NativeRow::from_report(
            service.name,
            service.status,
            &report,
        ));
        reports.insert(service.slug.to_owned(), report);
    }
    let by_slug = reports
        .iter()
        .map(|(slug, report)| (slug.as_str(), report))
        .collect();
    let summary = rates.summary(&by_slug, host, now);
    let daily = match host {
        Host::Server { .. } if summary.total.is_some() => {
            server_daily(&reports, through).unwrap_or_default()
        }
        // Desktop needs its own display rates and intraday pool periods.
        _ => Vec::new(),
    };
    let dashboard = Dashboard {
        summary: Some(summary),
        services,
        daily,
    };
    Ok(Snapshot {
        dashboard,
        reports,
        through,
    })
}

/// Use mapped accruals, including their pre-window baselines and closing quotes.
/// A measured zero is distinct from a window without any priced comparisons.
fn server_daily(reports: &BTreeMap<String, Report>, through: Day) -> Option<Vec<DailyPoint>> {
    let first = through + 1 - CHART_DAYS as Day;
    let mut amounts = [0.0_f64; CHART_DAYS];
    let mut observed = false;
    for report in reports.values() {
        for (&day, figures) in report.days.range(first..=through) {
            if let Some(gain) = figures.accrued_usd {
                amounts[(day - first) as usize] += gain;
                observed = true;
            }
        }
    }
    if !observed {
        return None;
    }
    (first..=through)
        .zip(amounts)
        .map(|(day, amount)| {
            if !amount.is_finite() || amount < 0.0 {
                return None;
            }
            let date = DateTime::from_timestamp(day.checked_mul(86_400)?, 0)?;
            Some(DailyPoint {
                date: date.format("%b %d").to_string(),
                amount,
            })
        })
        .collect()
}

/// Read Desktop holdings when the host has resolved the configured pool
/// selectors. A missing, blank or unknown selector contributes no holding.
/// The selected close is for valuation only, never an export baseline.
pub fn desktop_holdings(
    store: &Store,
    display: &str,
    updated: Option<i64>,
    active_hashes: &BTreeMap<&str, &str>,
    inventory: &[Service<'_>],
    rates: &Rates,
    now: i64,
) -> Result<Dashboard, Error> {
    let history = DesktopInputs::load(store, inventory, |slug| {
        selector(active_hashes, slug).map(|_| now.div_euclid(86_400))
    })?;
    history.holdings(display, updated, active_hashes, inventory, rates, now)
}

/// Current Desktop holdings and historical earnings from one SQLite snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopOverview {
    pub dashboard: Dashboard,
    pub periods: Periods,
}

/// Keep calendar projection failures separate from the existing dashboard API.
#[derive(Debug)]
pub enum DesktopOverviewError {
    Dashboard(Error),
    Periods(cashpilot_desktop_periods::Error),
}

impl fmt::Display for DesktopOverviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dashboard(error) => fmt::Display::fmt(error, f),
            Self::Periods(error) => write!(f, "cannot project Desktop earnings: {error}"),
        }
    }
}

impl std::error::Error for DesktopOverviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dashboard(error) => Some(error),
            Self::Periods(error) => Some(error),
        }
    }
}

/// Read the same holdings as [`desktop_holdings`] plus the selected services'
/// historical earnings. Selectors affect only current balances. Each pool's
/// full sequence of successful observations supplies its address periods.
pub fn desktop_overview(
    store: &Store,
    display: &str,
    updated: Option<i64>,
    active_hashes: &BTreeMap<&str, &str>,
    inventory: &[Service<'_>],
    rates: &Rates,
    now: i64,
) -> Result<DesktopOverview, DesktopOverviewError> {
    // The Desktop month ends at the latest observation. Apply the as-of day
    // separately to holdings, even when the file contains future observations.
    let history = DesktopInputs::load(store, inventory, |_| Some(Day::MAX))
        .map_err(DesktopOverviewError::Dashboard)?;
    let through = now.div_euclid(86_400);
    let display = match display.trim() {
        "" => "USD",
        unit => unit,
    };
    let period_payouts: Vec<cashpilot_desktop_periods::DesktopPayout<'_>> = history
        .payouts
        .iter()
        .map(|(platform, p)| cashpilot_desktop_periods::DesktopPayout {
            platform,
            day: p.day,
            amount: p.amount,
            currency: &p.currency,
        })
        .collect();
    let periods = cashpilot_desktop_periods::project_with_payouts(
        &history.rows,
        &history.pools,
        &period_payouts,
        through,
        rates,
        display,
    )
    .map_err(DesktopOverviewError::Periods)?;
    // Desktop also returns a zero total and 30 zero periods on an empty install.
    // Check the underlying observations before consuming them for holdings.
    let window = through + 1 - CHART_DAYS as Day..=through;
    let observed = history
        .rows
        .iter()
        .map(|(_, reading)| reading)
        .chain(history.pools.iter().map(|row| &row.reading))
        .any(|reading| {
            window.contains(&reading.day)
                && rates
                    .to_display(reading.balance, &reading.currency, display)
                    .is_some()
        });
    let mut dashboard = history
        .holdings(display, updated, active_hashes, inventory, rates, now)
        .map_err(DesktopOverviewError::Dashboard)?;
    if observed
        && dashboard
            .summary
            .as_ref()
            .is_some_and(|s| s.total.is_some())
        && periods
            .daily
            .iter()
            .all(|point| point.amount.is_finite() && point.amount >= 0.0)
    {
        dashboard.daily = periods
            .daily
            .iter()
            .map(|point| DailyPoint {
                date: point.day.clone(),
                amount: point.amount,
            })
            .collect();
    }
    Ok(DesktopOverview { dashboard, periods })
}

fn selector<'a>(active_hashes: &BTreeMap<&str, &'a str>, slug: &str) -> Option<&'a str> {
    active_hashes
        .get(slug)
        .copied()
        .filter(|hash| !hash.trim().is_empty())
}

struct DesktopInputs {
    rows: Vec<(Stream, Reading)>,
    pools: Vec<PoolRow>,
    payouts: Vec<(String, cashpilot_earnings::Payout)>,
}

impl DesktopInputs {
    fn load(
        store: &Store,
        inventory: &[Service<'_>],
        pool_through: impl Fn(&str) -> Option<Day>,
    ) -> Result<Self, Error> {
        let slugs: BTreeSet<_> = inventory.iter().map(|service| service.slug).collect();
        if slugs.len() != inventory.len() || slugs.iter().any(|slug| slug.trim().is_empty()) {
            return Err(Error::InvalidInventory);
        }

        let db = store.connection();
        let sqlite = |error| Error::Readings(ReadingsError::Sqlite(error));
        let tx = db
            .is_autocommit()
            .then(|| Transaction::new_unchecked(db, TransactionBehavior::Deferred))
            .transpose()
            .map_err(sqlite)?;
        let mut rows = load_desktop(store).map_err(Error::Readings)?;
        rows.retain(|(stream, _)| {
            slugs.contains(stream.platform()) && !is_desktop_pool(stream.platform())
        });
        // Pool daily closes lose same-day switches. Keep each provider's
        // ordered observations together for both projections.
        let mut pools = Vec::new();
        for slug in slugs.iter().copied().filter(|slug| is_desktop_pool(slug)) {
            if let Some(through) = pool_through(slug) {
                pools.extend(load_pool(store, slug, through).map_err(Error::Readings)?);
            }
        }
        let mut payouts = Vec::new();
        let has_payouts: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'payouts')",
                [],
                |row| row.get(0),
            )
            .map_err(sqlite)?;
        if has_payouts {
            let mut stmt = db
                .prepare("SELECT platform, amount, currency, paid_on FROM main.payouts ORDER BY paid_on, id")
                .map_err(sqlite)?;
            let mut prows = stmt.query([]).map_err(sqlite)?;
            while let Some(row) = prows.next().map_err(sqlite)? {
                let platform: String = row.get(0).map_err(sqlite)?;
                if !slugs.contains(platform.as_str()) {
                    continue;
                }
                let amount: f64 = row.get(1).map_err(sqlite)?;
                let currency: String = row.get(2).map_err(sqlite)?;
                let paid_on: String = row.get(3).map_err(sqlite)?;
                if let Some(day) = cashpilot_earnings::parse_utc_day(&paid_on)
                    && amount.is_finite()
                    && amount > 0.0
                {
                    payouts.push((
                        platform,
                        cashpilot_earnings::Payout {
                            day,
                            amount,
                            currency,
                        },
                    ));
                }
            }
        }
        if let Some(tx) = tx {
            tx.commit().map_err(sqlite)?;
        }
        Ok(Self {
            rows,
            pools,
            payouts,
        })
    }

    fn holdings(
        self,
        display: &str,
        updated: Option<i64>,
        active_hashes: &BTreeMap<&str, &str>,
        inventory: &[Service<'_>],
        rates: &Rates,
        now: i64,
    ) -> Result<Dashboard, Error> {
        let through = now.div_euclid(86_400);
        let mut ledger = desktop_history(self.rows, inventory, through)?;
        for history in self
            .pools
            .chunk_by(|a, b| a.stream.platform() == b.stream.platform())
        {
            let Some(hash) = selector(active_hashes, history[0].stream.platform()) else {
                continue;
            };
            let end = history.partition_point(|row| row.reading.day <= through);
            if let Some(row) = cashpilot_desktop_pools::active(&history[..end], hash) {
                ledger
                    .upsert(&row.stream, row.reading.clone())
                    .map_err(Error::Ledger)?;
            }
        }
        let host = Host::Desktop { display, updated };
        Ok(project(ledger, host, inventory, rates, now)?.dashboard)
    }
}

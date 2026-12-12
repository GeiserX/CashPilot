//! Build a shared dashboard from a migrated, synthetic SQLite database.
//! The caller owns the connection, inventory, cached quotes and UTC clock.

use std::{collections::BTreeMap, fmt};

use cashpilot_dashboard::{Dashboard, NativeRow, Status};
use cashpilot_earnings::Ledger;
use cashpilot_pricing::{Host, Rates};
use cashpilot_readings::{load_desktop, load_server};
use cashpilot_store_desktop::Store;
use rusqlite::Connection;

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

#[derive(Debug)]
pub enum Error {
    InvalidInventory,
    Readings(cashpilot_readings::Error),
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

/// Read the daily closes through the UTC day containing `now` (Unix seconds).
/// The inventory scopes both the native rows and the pre-bonus valuation.
/// This blocking call never opens, migrates or writes a database. Both stores
/// are legacy-only. The loader rejects account-tagged schemas.
pub fn dashboard(
    database: Database<'_>,
    inventory: &[Service<'_>],
    rates: &Rates,
    now: i64,
) -> Result<Dashboard, Error> {
    // Ledger reports already contain the recorded prices of winning closes.
    let recorded_usd = BTreeMap::new();
    let (rows, host) = match database {
        Database::Server {
            db,
            fiat_updated,
            crypto_updated,
        } => (
            load_server(db),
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
        } => (load_desktop(store), Host::Desktop { display, updated }),
    };

    // Keep loader order for same-day legacy source ties.
    let mut ledger = Ledger::default();
    for (stream, reading) in rows.map_err(Error::Readings)? {
        ledger.upsert(&stream, reading).map_err(Error::Ledger)?;
    }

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
        reports.insert(service.slug, report);
    }
    let by_slug = reports
        .iter()
        .map(|(&slug, report)| (slug, report))
        .collect();
    Ok(Dashboard {
        summary: Some(rates.summary(&by_slug, host, now)),
        services,
    })
}

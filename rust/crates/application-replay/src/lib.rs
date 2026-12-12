//! In-process server replay over disposable synthetic data. Never serve this router.
#![forbid(unsafe_code)]

use std::{num::NonZeroU32, sync::Arc, time::Duration};

use axum::Router;
use cashpilot_earnings_api as earnings;
use cashpilot_fleet::worker::{Account, Registry};
use cashpilot_health::Server;
use cashpilot_notification_api as notifications;
use cashpilot_store_server::{CredentialMigration, migrate};
use chrono::{DateTime, Utc};
use rusqlite::{
    Connection,
    backup::{Backup, StepResult},
};

type Error = Box<dyn std::error::Error + Send + Sync>;

const NOW: i64 = 1_735_689_600; // 2025-01-01 00:00:00 UTC
const INTERVAL_MINUTES: u32 = 5;

fn clock() -> DateTime<Utc> {
    DateTime::from_timestamp(NOW, 0).expect("fixed replay date")
}

// The migrator requires a filename. Only the empty schema exists on disk.
// Give each adapter its own database and drop the temporary directory here.
fn stores() -> Result<(Connection, Connection), Error> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("empty.db");
    migrate(&path, CredentialMigration::SkipForCompatibility)?;
    let source = Connection::open(path)?;
    let copy = || -> Result<Connection, Error> {
        let mut db = Connection::open_in_memory()?;
        if !matches!(Backup::new(&source, &mut db)?.step(-1)?, StepResult::Done) {
            return Err("incomplete replay schema copy".into());
        }
        db.pragma_update(None, "foreign_keys", true)?;
        Ok(db)
    };
    Ok((copy()?, copy()?))
}

/// Build a fresh synthetic server application. Router clones share adapter state.
/// Use each adapter's own trusted request extensions. No caller is installed here.
pub fn routes() -> Result<Router, Error> {
    let (preferences, alerts) = stores()?;
    let fixture = notifications::Fixture::new(notifications::Clock {
        utc: clock(),
        local: None,
        last_run_age_seconds: 0,
        interval_minutes: INTERVAL_MINUTES,
    });
    let snapshot = Arc::new(
        earnings::Snapshot::new(&[], earnings::Context::default())
            .map_err(|_| "invalid empty earnings snapshot")?,
    );
    let income = cashpilot_income_api::Fixture::new(NOW.div_euclid(86_400));
    let heartbeat = cashpilot_heartbeat_api::routes(
        Registry::new(1),
        "0.0.0".into(),
        Account {
            measured_usd: Default::default(),
            shared: Default::default(),
        },
    );
    let health = cashpilot_health::routes(|| async {
        let observation = Server {
            scheduler_running: true,
            collection_interval_minutes: NonZeroU32::new(INTERVAL_MINUTES).unwrap(),
            collection_age_ms: 0,
            database_readable: true,
        };
        Some((observation, Duration::ZERO))
    });

    // Standalone fallback handlers also intercept unrelated paths when merged.
    Ok(cashpilot_server_application::routes()
        .merge(earnings::demo_router(
            move || Some(snapshot.clone()),
            || NOW,
        ))
        .merge(cashpilot_net_earnings::demo_router(|_| {
            Some(Default::default())
        }))
        .merge(cashpilot_income_api::routes(income, |_| Ok(())).reset_fallback())
        .merge(cashpilot_payout_api::demo_router(
            Default::default(),
            clock,
            |_| Ok(()),
        )?)
        .merge(cashpilot_reading_health::demo_router(
            Default::default(),
            clock,
            |_| Ok(()),
        )?)
        .merge(notifications::routes(alerts, fixture)?.reset_fallback())
        .merge(cashpilot_preferences_api::routes(preferences))
        .merge(heartbeat)
        .merge(health.reset_fallback()))
}

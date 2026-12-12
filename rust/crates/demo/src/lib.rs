//! Native, offline dashboard and earnings snapshots from disposable SQLite databases.
#![cfg(not(target_family = "wasm"))]

use cashpilot_collectors::{Context, Input, Output, Response, parse};
use cashpilot_dashboard::{Dashboard, Status};
use cashpilot_dashboard_store::{Database, Error, Service, Snapshot, desktop_overview, snapshot};
use cashpilot_earnings::Stream;
use cashpilot_pricing::Rates;
use cashpilot_readings::{DESKTOP_SOURCE, write_desktop, write_server};
use cashpilot_store_desktop::Store;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use tempfile::{Builder, TempDir};

const DAY: i64 = 86_400;
const DESKTOP_DISPLAY: &str = "USD";
const REPOCKET: &str = include_str!("../../../compat/collectors/fixtures/repocket.json");
const GRASS: &str = include_str!("../../../compat/collectors/fixtures/grass.json");

const INVENTORY: [Service<'static>; 3] = [
    Service {
        slug: "repocket",
        name: "Repocket",
        status: Status::Unknown,
    },
    Service {
        slug: "grass",
        name: "Grass",
        status: Status::Unknown,
    },
    Service {
        slug: "packetstream",
        name: "PacketStream",
        status: Status::Unknown,
    },
];

fn scratch() -> Result<TempDir, &'static str> {
    let mut builder = Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder
        .prefix("cashpilot-demo-")
        .tempdir()
        .map_err(|_| "cannot create demo directory")
}

#[derive(Deserialize)]
struct Fixture {
    slug: String,
    arguments: Value,
    now_unix: Option<i64>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    responses: Vec<JsonResponse>,
}

#[derive(Deserialize)]
struct JsonResponse {
    method: String,
    path_suffix: String,
    status: u16,
    json: Value,
}

fn replay(
    source: &str,
    mut write: impl FnMut(&Stream, &Output, i64) -> Result<(), cashpilot_readings::Error>,
) -> Result<(), &'static str> {
    // Two adjacent UTC dates preserve the measured zero as a separate close.
    for (json, id, at) in [
        (REPOCKET, "zero", DAY - 1),
        (REPOCKET, "desktop-success", DAY),
        (GRASS, "success", DAY),
    ] {
        let fixture: Fixture = serde_json::from_str(json).map_err(|_| "invalid demo fixture")?;
        let case = fixture
            .cases
            .into_iter()
            .find(|case| case.id == id)
            .ok_or("missing demo case")?;
        let responses = case
            .responses
            .into_iter()
            .map(|r| Response {
                method: r.method,
                path_suffix: r.path_suffix,
                status: r.status,
                json: r.json,
                text: None,
                final_path: None,
            })
            .collect();
        let input = Input::new(
            fixture.arguments,
            fixture.now_unix,
            Context::default(),
            responses,
        );
        let output = parse(&fixture.slug, input).map_err(|_| "cannot replay demo case")?;
        let stream = Stream::new(&fixture.slug, source, None).map_err(|_| "invalid demo stream")?;
        write(&stream, &output, at).map_err(|_| "cannot store demo reading")?;
    }
    Ok(())
}

fn with_server<T>(
    read: impl FnOnce(Database<'_>) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let dir = scratch()?;
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).map_err(|_| "cannot migrate server demo")?;
    let db = Connection::open(&path).map_err(|_| "cannot open server demo")?;
    replay("server", |stream, output, at| {
        write_server(&db, stream, output, at, None)
    })?;
    db.close().map_err(|_| "cannot close server demo")?;

    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "cannot reopen server demo")?;
    read(Database::Server {
        db: &db,
        fiat_updated: Some(DAY),
        crypto_updated: Some(DAY),
    })
}

/// One synthetic Desktop store, reopened in query-only mode for repeated reads.
pub struct DesktopFixture {
    // Fields drop in declaration order. Release SQLite before removing its files.
    store: Store,
    dir: TempDir,
}

impl DesktopFixture {
    /// Seed a new private temporary directory with the bundled collector cases.
    pub fn new() -> Result<Self, &'static str> {
        Self::open(scratch()?)
    }

    fn open(dir: TempDir) -> Result<Self, &'static str> {
        // On an early return each local handle drops before the directory argument.
        let mut store = Store::open(dir.path()).map_err(|_| "cannot initialize desktop demo")?;
        replay(DESKTOP_SOURCE, |stream, output, at| {
            write_desktop(&mut store, stream, output, at, None)
        })?;
        store.close().map_err(|_| "cannot close desktop demo")?;

        let store = Store::open(dir.path()).map_err(|_| "cannot reopen desktop demo")?;
        store
            .connection()
            .execute_batch("PRAGMA query_only = ON")
            .map_err(|_| "cannot make desktop demo read-only")?;
        Ok(Self { store, dir })
    }

    fn database(&self) -> Database<'_> {
        Database::Desktop {
            store: &self.store,
            display: DESKTOP_DISPLAY,
            updated: Some(DAY),
        }
    }

    /// Project native holdings and the calendar together at the fixed demo time.
    pub fn dashboard(&self) -> Result<Dashboard, &'static str> {
        desktop_overview(
            &self.store,
            DESKTOP_DISPLAY,
            Some(DAY),
            &Default::default(),
            &INVENTORY,
            &Rates::default(),
            DAY,
        )
        .map(|view| view.dashboard)
        .map_err(|_| "cannot project the desktop demo")
    }

    /// Attempt directory removal even if closing the connection fails.
    pub fn close(self) -> Result<(), &'static str> {
        let closed = self.store.close().map_err(|_| "cannot close desktop demo");
        let removed = self.dir.close().map_err(|_| "cannot remove desktop demo");
        closed.and(removed)
    }
}

fn demo_snapshot(database: Database<'_>) -> Result<Snapshot, &'static str> {
    let data = snapshot(database, &INVENTORY, &Rates::default(), DAY).map_err(|err| match err {
        Error::InvalidInventory => "invalid demo inventory",
        Error::Ledger(_) => "invalid demo reading",
        Error::Readings(_) => match database {
            Database::Server { .. } => "cannot load server demo",
            Database::Desktop { .. } => "cannot load desktop demo",
        },
    })?;

    // An absent service still produces a row. Require both fixture readings,
    // while leaving PacketStream intentionally unknown.
    let measured = |name: &str, unit: &str| {
        data.dashboard.services.iter().any(|row| {
            row.name == name && row.currency.as_deref() == Some(unit) && row.balance.is_some()
        })
    };
    if !measured("Repocket", "USD") {
        return Err("missing demo USD balance");
    }
    if !measured("Grass", "GRASS") {
        return Err("missing demo points");
    }
    Ok(data)
}

/// Read the dashboard and its reports together from a fresh, reopened server demo.
pub fn server_snapshot() -> Result<Snapshot, &'static str> {
    with_server(demo_snapshot)
}

/// Read the dashboard and its reports together from a fresh, reopened Desktop demo.
pub fn desktop_snapshot() -> Result<Snapshot, &'static str> {
    demo_snapshot(DesktopFixture::new()?.database())
}

/// Return just the dashboard from [`server_snapshot`].
pub fn server_dashboard() -> Result<Dashboard, &'static str> {
    Ok(server_snapshot()?.dashboard)
}

/// Read holdings and the Desktop calendar together for the native window.
/// The export snapshot keeps the unmodified ledger and has no calendar series.
pub fn desktop_dashboard() -> Result<Dashboard, &'static str> {
    DesktopFixture::new()?.dashboard()
}

#[cfg(test)]
fn both_stores<T>(read: impl Fn(Database<'_>) -> T) -> [T; 2] {
    [
        with_server(|db| Ok(read(db))).unwrap(),
        read(DesktopFixture::new().unwrap().database()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_dashboard::Valuation;
    use cashpilot_dashboard_store::dashboard;
    use cashpilot_store_desktop::DATABASE_NAME;

    #[test]
    fn desktop_fixture_removes_the_directory_after_failed_initialization() {
        let dir = scratch().unwrap();
        let path = dir.path().to_owned();
        std::fs::write(path.join(DATABASE_NAME), [0xff; 512]).unwrap();
        assert_eq!(
            DesktopFixture::open(dir).err(),
            Some("cannot initialize desktop demo")
        );
        assert!(!path.try_exists().unwrap());
    }

    #[test]
    fn desktop_fixture_reuses_the_query_only_store_until_close() {
        let fixture = DesktopFixture::new().unwrap();
        let path = fixture.dir.path().to_owned();
        assert!(path.join(DATABASE_NAME).is_file());
        let db = fixture.store.connection();
        let query_only: bool = db
            .query_row("PRAGMA query_only", [], |row| row.get(0))
            .unwrap();
        assert!(query_only);
        let first = fixture.dashboard().unwrap();
        assert_eq!(fixture.dashboard().unwrap(), first);
        let rows: i64 = db
            .query_row("SELECT count(*) FROM earnings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 3);
        fixture.close().unwrap();
        assert!(!path.try_exists().unwrap());
    }

    #[test]
    fn desktop_fixture_removes_the_directory_on_drop() {
        let fixture = DesktopFixture::new().unwrap();
        let path = fixture.dir.path().to_owned();
        assert!(path.join(DATABASE_NAME).is_file());
        drop(fixture);
        assert!(!path.try_exists().unwrap());
    }

    #[test]
    fn snapshots_keep_the_reports_behind_each_dashboard() {
        let server = server_snapshot().unwrap();
        let desktop = desktop_snapshot().unwrap();
        assert_eq!(server.dashboard, server_dashboard().unwrap());
        let native = desktop_dashboard().unwrap();
        assert_eq!(desktop.dashboard.services, native.services);
        assert_eq!(desktop.dashboard.summary, native.summary);
        assert!(desktop.dashboard.daily.is_empty());
        assert_eq!(server.dashboard.daily, native.daily);
        assert_eq!(server.through, 1);
        assert_eq!(desktop.through, 1);
        assert_eq!(server.reports, desktop.reports);
        assert_eq!(server.reports.len(), INVENTORY.len());
        assert!(server.reports["packetstream"].days.is_empty());
        assert_eq!(server.reports["repocket"].days[&0].balances["USD"], 0.0);
        assert_eq!(server.reports["repocket"].days[&1].balances["USD"], 6.25);
        assert_eq!(server.reports["grass"].days[&1].balances["GRASS"], 420.0);
    }

    #[test]
    fn both_stores_preserve_the_zero_before_the_current_balance() {
        for previous in
            both_stores(|db| dashboard(db, &INVENTORY, &Rates::default(), DAY - 1).unwrap())
        {
            assert_eq!(previous.services[0].balance, Some(0.0));
            assert_eq!(previous.services[0].currency.as_deref(), Some("USD"));
            assert_eq!(previous.services[1].balance, None);
            assert_eq!(previous.services[2].balance, None);
            assert_eq!(
                previous.summary.unwrap().valuation(),
                Valuation::Priced(0.0)
            );
        }
    }

    #[test]
    fn grass_stays_native_even_with_a_spurious_quote() {
        let mut rates = Rates::default();
        rates.crypto_usd.insert("GRASS".into(), 10.0);
        for data in both_stores(|db| dashboard(db, &INVENTORY, &rates, DAY).unwrap()) {
            assert_eq!(data.services[1].balance, Some(420.0));
            assert_eq!(data.services[1].currency.as_deref(), Some("GRASS"));
            let summary = data.summary.unwrap();
            assert_eq!(summary.valuation(), Valuation::Priced(6.25));
            assert!(summary.unpriced_platforms.is_empty());
        }
    }

    #[test]
    fn both_hosts_send_the_same_valuation_and_native_rows() {
        fn roundtrip(data: Dashboard) -> Dashboard {
            let decoded: Dashboard =
                serde_json::from_slice(&serde_json::to_vec(&data).unwrap()).unwrap();
            assert_eq!(decoded, data);
            decoded
        }

        let data = roundtrip(server_dashboard().unwrap());
        let desktop = roundtrip(desktop_dashboard().unwrap());
        assert_eq!(data.services, desktop.services);
        assert_eq!(data.daily, desktop.daily);
        assert_eq!(data.daily.len(), 30);
        assert_eq!(data.daily[29].date, "Jan 02");
        assert_eq!(data.daily[29].amount, 6.25);
        assert!(data.daily[..29].iter().all(|point| point.amount == 0.0));
        let desktop_summary = desktop.summary.unwrap();
        assert_eq!(desktop_summary.has_readings, None);
        assert_eq!(desktop_summary.valuation(), Valuation::Priced(6.25));
        assert!(desktop_summary.unpriced_platforms.is_empty());
        let summary = data.summary.unwrap();
        assert_eq!(summary.valuation(), Valuation::Priced(6.25));
        assert_eq!(summary.display_currency.as_deref(), Some("USD"));
        assert!(summary.unpriced_platforms.is_empty());
        assert_eq!(summary.has_readings, Some(true));
        assert_eq!(summary.total_known, Some(true));
        assert!(!summary.rates_stale);
        let rows: Vec<_> = data
            .services
            .iter()
            .map(|row| {
                assert_eq!(row.status, Status::Unknown);
                (row.name.as_str(), row.balance, row.currency.as_deref())
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("Repocket", Some(6.25), Some("USD")),
                ("Grass", Some(420.0), Some("GRASS")),
                ("PacketStream", None, None),
            ]
        );
    }
}

#[cfg(test)]
mod reports;

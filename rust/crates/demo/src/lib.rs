//! Native, offline dashboard examples backed by disposable SQLite databases.
#![cfg(not(target_family = "wasm"))]

use cashpilot_collectors::{Context, Input, Output, Response, parse};
use cashpilot_dashboard::{Dashboard, NativeRow, Status};
use cashpilot_earnings::{Ledger, Reading, Stream};
use cashpilot_pricing::{Host, Rates};
use cashpilot_readings::{DESKTOP_SOURCE, load_desktop, load_server, write_desktop, write_server};
use cashpilot_store_desktop::Store;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use tempfile::{Builder, TempDir};

const DAY: i64 = 86_400;
const REPOCKET: &str = include_str!("../../../compat/collectors/fixtures/repocket.json");
const GRASS: &str = include_str!("../../../compat/collectors/fixtures/grass.json");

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

fn server_readings() -> Result<Vec<(Stream, Reading)>, &'static str> {
    let dir = scratch()?;
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).map_err(|_| "cannot migrate server demo")?;
    let db = Connection::open(&path).map_err(|_| "cannot open server demo")?;
    replay("server", |stream, output, at| {
        write_server(&db, stream, output, at, None)
    })?;
    db.close().map_err(|_| "cannot close server demo")?;

    let db = Connection::open(path).map_err(|_| "cannot reopen server demo")?;
    load_server(&db).map_err(|_| "cannot load server demo")
}

fn desktop_readings() -> Result<Vec<(Stream, Reading)>, &'static str> {
    let dir = scratch()?;
    // Store::open migrates the Desktop schema before accepting writes.
    let mut store = Store::open(dir.path()).map_err(|_| "cannot initialize desktop demo")?;
    replay(DESKTOP_SOURCE, |stream, output, at| {
        write_desktop(&mut store, stream, output, at, None)
    })?;
    store.close().map_err(|_| "cannot close desktop demo")?;

    let store = Store::open(dir.path()).map_err(|_| "cannot reopen desktop demo")?;
    load_desktop(&store).map_err(|_| "cannot load desktop demo")
}

fn dashboard(rows: Vec<(Stream, Reading)>, host: Host<'_>) -> Result<Dashboard, &'static str> {
    let mut ledger = Ledger::default();
    for (stream, reading) in rows {
        ledger
            .upsert(&stream, reading)
            .map_err(|_| "invalid demo reading")?;
    }
    let repocket = ledger.report("repocket", 1);
    let grass = ledger.report("grass", 1);
    let packetstream = ledger.report("packetstream", 1);

    // Repocket is the only source of current USD. Grass points have no price.
    repocket
        .latest(Some("USD"))
        .ok_or("missing demo USD balance")?;
    grass.latest(Some("GRASS")).ok_or("missing demo points")?;
    let mut services = NativeRow::from_report("Repocket", Status::Unknown, &repocket);
    services.extend(NativeRow::from_report("Grass", Status::Unknown, &grass));
    services.extend(NativeRow::from_report(
        "PacketStream",
        Status::Unknown,
        &packetstream,
    ));
    let reports = BTreeMap::from([
        ("repocket", &repocket),
        ("grass", &grass),
        ("packetstream", &packetstream),
    ]);
    Ok(Dashboard {
        summary: Some(Rates::default().summary(&reports, host, DAY)),
        services,
    })
}

/// Replay the bundled examples through a fresh server database.
pub fn server_dashboard() -> Result<Dashboard, &'static str> {
    dashboard(
        server_readings()?,
        Host::Server {
            fiat_updated: Some(DAY),
            crypto_updated: Some(DAY),
            recorded_usd: &BTreeMap::new(),
        },
    )
}

/// Replay the bundled examples through a fresh Desktop database.
pub fn desktop_dashboard() -> Result<Dashboard, &'static str> {
    dashboard(
        desktop_readings()?,
        Host::Desktop {
            updated: Some(DAY),
            display: "USD",
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_dashboard::Valuation;

    #[test]
    fn both_stores_preserve_the_zero_before_the_current_balance() {
        for rows in [server_readings().unwrap(), desktop_readings().unwrap()] {
            let history: Vec<_> = rows
                .iter()
                .filter(|(stream, _)| stream.platform() == "repocket")
                .map(|(_, reading)| (reading.day, reading.balance))
                .collect();
            assert_eq!(history, [(0, 0.0), (1, 6.25)]);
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

//! Observe one end date on the driver's private copy of a #553 Desktop fixture.
#![forbid(unsafe_code)]

use cashpilot_desktop_pools::{active, income_steps};
use cashpilot_earnings::Report;
use cashpilot_income_export::{Error as ExportError, Provider, Request, Service, parse_day};
use cashpilot_readings::{PoolRow, load_pool};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use serde_json::{Map, Value, json};
use std::{env, error::Error, io, path::Path};

fn fixture() -> Result<Store, Box<dyn Error>> {
    let work = env::current_dir()?;
    let root = work.parent().ok_or("missing fixture root")?;
    let path = work.join(DATABASE_NAME);
    let temporary = Path::new("/tmp").canonicalize()?;
    if root.parent() != Some(temporary.as_path())
        || !root
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("cashpilot-desktop-pools-"))
        || work != root.join("rust")
        || path.is_symlink()
        || !path.is_file()
    {
        return Err("expected a private Desktop pool fixture".into());
    }
    Ok(Store::open_with_accounts(work)?)
}

fn observation(row: &PoolRow) -> Value {
    json!({
        "id": row.id,
        "platform": row.stream.platform(),
        "source": row.stream.source(),
        "account": row.stream.account_id(),
        "pool": row.pool_hash,
        "day": row.reading.day,
        "balance": row.reading.balance,
        "currency": row.reading.currency,
        "earned": row.reading.earned,
        "rate": row.reading.fx_rate_usd,
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [start, end, hashes @ ..] = args.as_slice() else {
        return Err("expected export start, end and pool labels".into());
    };
    let through = parse_day(end).map_err(|_| "invalid end day")?;
    let request =
        Request::desktop(start, end, "USD", through).map_err(|_| "invalid Desktop request")?;
    let store = fixture()?;
    let before = store.connection().total_changes();
    let mut pools = Map::new();
    let mut reports = Vec::new();
    for slug in ["supportxmr", "ocean"] {
        let rows = load_pool(&store, slug, through)?;
        let selected: Map<_, _> = hashes
            .iter()
            .map(|hash| {
                (
                    hash.clone(),
                    active(&rows, hash).map_or(Value::Null, observation),
                )
            })
            .collect();
        pools.insert(
            slug.to_owned(),
            json!({
                "rows": rows.iter().map(observation).collect::<Vec<_>>(),
                "active": selected,
            }),
        );
        let mut report = Report::default();
        report.steps = income_steps(&rows);
        reports.push((slug, report));
    }
    if store.connection().total_changes() != before {
        return Err("pool replay wrote to the database".into());
    }
    store.close()?;

    let providers: Vec<_> = reports
        .iter()
        .map(|(slug, report)| Provider {
            service: Service {
                slug,
                category: "",
                pool: true,
            },
            report,
        })
        .collect();
    let csv = request
        .build(&providers, &[], |_, _, _| {
            Err(ExportError::RatesUnavailable)
        })
        .map_err(|_| "Desktop income export failed")?;
    serde_json::to_writer(
        io::stdout().lock(),
        &json!({
            "pools": pools,
            "csv": csv.chunks.concat(),
        }),
    )?;
    Ok(())
}

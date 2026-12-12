//! Run one operation on the differential driver's disposable Desktop copy.
#![forbid(unsafe_code)]

use cashpilot_desktop_accounts::{Batch, confirm, pending, upgrade};
use cashpilot_store_desktop::{DATABASE_NAME, Store};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::{env, error::Error, io, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let work = env::current_dir()?;
    let root = work.parent().ok_or("missing fixture root")?;
    let args: Vec<_> = env::args().skip(1).collect();
    let use_store = matches!(
        args.first().map(String::as_str),
        Some("store-add" | "store-pending")
    );
    let path = work.join(if use_store {
        DATABASE_NAME
    } else {
        "fixture.db"
    });
    let temporary = Path::new("/tmp").canonicalize()?;
    if root.parent() != Some(temporary.as_path())
        || !root
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("cashpilot-desktop-accounts-"))
        || work != root.join("rust")
        || path.is_symlink()
        || !path.is_file()
    {
        return Err("expected a private Desktop fixture".into());
    }

    if use_store {
        let mut store = Store::open_with_accounts(&work)?;
        if !store.has_accounts() {
            return Err("Desktop opened without account imports".into());
        }
        match args.as_slice() {
            [op] if op == "store-add" => store.write(|tx| {
                tx.execute(
                    "INSERT INTO earnings(platform,account_id,created_at,balance,currency,
                                          pool_address_hash,fx_rate_usd)
                     VALUES('honeygain','rust','2025-03-01T11:00:00Z',7.5,'EUR','pool-rust',1.25)",
                    [],
                )?;
                Ok(())
            })?,
            [op, target, client, days, now] if op == "store-pending" => {
                let db = store.connection();
                let before = db.total_changes();
                let batch = pending(db, target, client, days.parse()?, now.parse()?)?;
                if db.total_changes() != before {
                    return Err("pending wrote to the database".into());
                }
                print_batch(batch)?;
            }
            _ => return Err("invalid Desktop store operation".into()),
        }
        store.close()?;
        return Ok(());
    }

    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    match args.as_slice() {
        [op] if op == "upgrade" => upgrade(&mut db)?,
        [op, target, client, through] if op == "confirm" => {
            confirm(&mut db, target, client, through.parse()?)?;
        }
        [op, target, client, days, now] if op == "pending" => {
            let batch = pending(&db, target, client, days.parse()?, now.parse()?)?;
            if db.total_changes() != 0 {
                return Err("pending wrote to the database".into());
            }
            print_batch(batch)?;
        }
        _ => return Err("expected upgrade, confirm or pending".into()),
    }
    db.close().map_err(|(_, err)| err)?;
    Ok(())
}

fn print_batch(batch: Batch) -> Result<(), Box<dyn Error>> {
    // Match the exported Go DailyBalance fields, preserving order and nil rates.
    let rows: Vec<_> = batch
        .rows
        .iter()
        .map(|row| {
            json!({
                "Platform": row.platform,
                "Currency": row.currency,
                "Day": row.day,
                "AccountID": row.account_id,
                "PoolAddressHash": row.pool_address_hash,
                "Balance": row.balance,
                "FxRateUSD": row.fx_rate_usd,
            })
        })
        .collect();
    serde_json::to_writer(
        io::stdout().lock(),
        &json!({"rows": rows, "through": batch.through}),
    )?;
    Ok(())
}

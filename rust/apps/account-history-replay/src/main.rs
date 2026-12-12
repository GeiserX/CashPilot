//! Reopen a closed synthetic Python database and report from the restored ledger.
#![forbid(unsafe_code)]

use cashpilot_earnings::{Day, Figures, Ledger, Stream};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{env, error::Error, io};

const PLATFORM: &str = "grass";

fn figures(f: &Figures) -> Value {
    let unpriced = if f.unpriced { vec![PLATFORM] } else { vec![] };
    json!({
        "balances": f.balances,
        "accrued_native": f.accrued_native,
        "accrued_usd": f.accrued_usd.unwrap_or_default(),
        "unpriced": unpriced,
    })
}

fn snapshot(ledger: &Ledger, streams: &[Stream], today: Day) -> Value {
    let mut raw = Vec::new();
    for stream in streams {
        for row in ledger.raw(stream) {
            raw.push(json!([
                stream.source(),
                stream.account_id(),
                row.day,
                row.balance,
                row.currency,
                row.earned,
                row.fx_rate_usd
            ]));
        }
    }

    // Name each group by its first member in stable stream order. This also
    // distinguishes a pending link from two streams with no decision at all.
    let groups: Vec<_> = (today - 1..=today + 1)
        .map(|day| {
            let ids: Vec<_> = streams.iter().map(|s| ledger.group(s, day)).collect();
            ids.iter()
                .map(|id| id.and_then(|_| ids.iter().position(|other| other == id)))
                .collect::<Vec<_>>()
        })
        .collect();

    let report = ledger.report(PLATFORM, today);
    let services: Vec<_> = report
        .total
        .balances
        .iter()
        .map(|(currency, balance)| {
            json!([
                currency,
                balance,
                report.previous.get(currency).copied().unwrap_or_default(),
                report.delta.get(currency).copied().unwrap_or_default(),
                report.largest[currency],
                report.latest_day(currency),
            ])
        })
        .collect();
    let days: Vec<_> = report
        .days
        .iter()
        .map(|(day, f)| json!([day, figures(f)]))
        .collect();
    let steps: Vec<_> = report
        .steps
        .iter()
        .map(|s| json!([s.day, s.since, s.currency, s.amount, s.closing_rate_usd]))
        .collect();
    json!({
        "raw": raw,
        "groups": groups,
        "total": figures(&report.total),
        "days": days,
        "latest": report.latest(None),
        "dashboard_usd": report.latest(Some("USD")).unwrap_or_default(),
        "today_usd": report.days.get(&today).and_then(|day| day.accrued_usd).unwrap_or_default(),
        "account_count": report.account_count,
        "services": services,
        "accrued_usd": report.total.accrued_usd,
        "steps": steps,
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let today: Day = env::args()
        .nth(1)
        .ok_or("expected UTC day since epoch")?
        .parse()?;
    // The driver requires a complete checkpoint and no other open handles.
    let db = Connection::open_with_flags(
        "file:cashpilot.db?mode=ro&immutable=1",
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let ledger = cashpilot_account_history::load(&db)?;
    // Discover only the keys needed to enumerate Ledger::raw. Every result
    // value, including readings hidden by a mapping, comes from the ledger.
    let mut keys = db.prepare(
        "SELECT DISTINCT source, NULLIF(account_id, '') FROM earnings
         WHERE platform = ?1 ORDER BY source, account_id",
    )?;
    let mut streams = Vec::new();
    let mut rows = keys.query([PLATFORM])?;
    while let Some(row) = rows.next()? {
        let source: String = row.get(0)?;
        let id: Option<String> = row.get(1)?;
        streams.push(Stream::new(PLATFORM, &source, id.as_deref()).map_err(|_| "invalid stream")?);
    }
    let output = snapshot(&ledger, &streams, today);
    if db.total_changes() != 0 {
        return Err("replay modified the database".into());
    }
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}

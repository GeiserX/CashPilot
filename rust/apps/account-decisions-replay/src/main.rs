//! Run owner decisions against the driver's disposable copy of a v22 fixture.
#![forbid(unsafe_code)]

use std::{collections::BTreeMap, env, io};

use cashpilot_account_decisions::{Caller, Clock, Error, Review, Scope, Selection, Service};
use cashpilot_account_history::load;
use cashpilot_earnings::{Day, Figures};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const OWNER: Caller = Caller::Owner(7);
const FILE: &str = "decision-fixture.sqlite";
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

fn review(r: &Review) -> Value {
    let changes: Vec<_> = r
        .changes
        .iter()
        .map(|change| {
            json!({
                "date": change.day,
                "before": figures(&change.before),
                "after": figures(&change.after),
            })
        })
        .collect();
    json!({
        "effective_date": r.effective_day,
        "before": figures(&r.before),
        "after": figures(&r.after),
        "changes": changes,
    })
}

// A second connection sees committed data while the service owns its connection.
fn report(db: &Connection, through: Day, boundary: bool) -> Result<Value> {
    let r = load(db)?.report(PLATFORM, through);
    let days: Vec<_> = r.days.iter().map(|(d, f)| json!([d, figures(f)])).collect();
    let steps: Vec<_> = r
        .steps
        .iter()
        .map(|s| json!([s.day, s.since, s.currency, s.amount, s.closing_rate_usd]))
        .collect();
    let mut result = json!({"days": days, "steps": steps, "accrued_usd": r.total.accrued_usd});
    if !boundary {
        result["total"] = figures(&r.total);
        result["latest"] = json!(r.latest(None));
        result["dashboard_usd"] = json!(r.latest(Some("USD")).unwrap_or_default());
    }
    Ok(result)
}

fn snapshot(service: &mut Service<'_, impl Clock>, db: &Connection, today: Day) -> Result<Value> {
    let mut result = report(db, today, false)?;
    let mut groups = BTreeMap::new();
    let mut group = |key: Option<String>| {
        key.map(|id| {
            let index = groups.len();
            *groups.entry(id).or_insert(index)
        })
    };
    let accounts: Vec<_> = service
        .accounts(OWNER)?
        .into_iter()
        .map(|row| {
            let active = group(row.canonical_id);
            let pending = group(row.pending_canonical_id);
            json!({
                "platform": row.platform,
                "source": row.source_label,
                "account_id": row.account_id,
                "first_date": row.first_date,
                "last_date": row.last_date,
                "balance": row.balance,
                "currency": row.currency,
                "canonical_id": active,
                "pending_canonical_id": pending,
                "pending_date": row.pending_date,
            })
        })
        .collect();
    result["accounts"] = json!(accounts);
    Ok(result)
}

fn rejected<T>(result: std::result::Result<T, Error>) -> Result<u16> {
    match result {
        Err(Error::StalePreview) => Ok(409),
        Err(Error::InvalidSelection | Error::NotApproved) => Ok(422),
        Err(error) => Err(error.into()),
        Ok(_) => Err("unexpected acceptance".into()),
    }
}

fn decide(
    service: &mut Service<'_, impl Clock>,
    db: &Connection,
    today: Day,
    case: &str,
) -> Result<Value> {
    let version = || db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0));
    let mut before = version()?;
    let mut result = json!({"initial": snapshot(service, db, today)?});
    let ids = service
        .accounts(OWNER)?
        .into_iter()
        .filter(|a| case != "split" || a.source_label == "Server")
        .map(|a| a.id)
        .collect();
    let scope = if matches!(case, "future" | "split") {
        Scope::Future
    } else {
        Scope::History
    };
    let mut selection = Selection { ids, scope };
    let mut preview = service.preview(OWNER, &selection)?;
    result["preview"] = review(preview.review());
    result["previewed"] = snapshot(service, db, today)?;

    if case == "history" {
        let mut roles = Vec::new();
        for caller in [Caller::Anonymous, Caller::Reader, Caller::Worker] {
            if !matches!(service.accounts(caller), Err(Error::OwnerRequired))
                || !matches!(
                    service.preview(caller, &selection),
                    Err(Error::OwnerRequired)
                )
                || !matches!(
                    service.confirm(caller, &selection, &mut preview, true),
                    Err(Error::OwnerRequired)
                )
            {
                return Err("expected owner requirement".into());
            }
            roles.push(if caller == Caller::Anonymous {
                401
            } else {
                403
            });
        }
        result["roles"] = json!(roles);
        let duplicate = Selection {
            ids: vec![selection.ids[0].clone(); 2],
            scope,
        };
        result["duplicate"] = json!(rejected(service.preview(OWNER, &duplicate))?);
        let mut future = selection.clone();
        future.scope = Scope::Future;
        let mut subset = selection.clone();
        subset.ids.truncate(1);
        let mut refusals = Vec::new();
        for (caller, request, approve) in [
            (OWNER, &future, true),
            (Caller::Owner(8), &selection, true),
            (OWNER, &subset, true),
            (OWNER, &selection, false),
        ] {
            refusals.push(rejected(service.confirm(
                caller,
                request,
                &mut preview,
                approve,
            ))?);
        }
        result["refusals"] = json!(refusals);
        result["refused"] = snapshot(service, db, today)?;
    }

    if version()? != before {
        return Err("listing, preview or refusal committed a write".into());
    }
    match case {
        "stale" => {
            db.execute(
                "INSERT INTO earnings(platform, source, balance, date, daily_low)
                        VALUES ('grass', 'third', 99, date(?1 * 86400, 'unixepoch'), 99)",
                [today],
            )?;
            before = version()?;
            result["stale"] = json!(rejected(service.confirm(
                OWNER,
                &selection,
                &mut preview,
                true
            ))?);
        }
        "rollback" => {
            match service.confirm(OWNER, &selection, &mut preview, true) {
                Err(Error::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
                    if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER => {}
                Err(error) => return Err(error.into()),
                Ok(()) => return Err("expected second insertion to fail".into()),
            }
            result["rollback"] = json!(true);
        }
        _ => {
            selection.ids.reverse();
            service.confirm(OWNER, &selection, &mut preview, true)?;
            result["approved"] = json!(true);
            before = version()?;
            result["confirmed"] = snapshot(service, db, today)?;
            result["reuse"] = json!(rejected(service.confirm(
                OWNER,
                &selection,
                &mut preview,
                true
            ))?);
        }
    }
    result["final"] = snapshot(service, db, today)?;
    if version()? != before {
        return Err("rejected confirmation committed a write".into());
    }
    Ok(result)
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let case = args.next().ok_or("expected case")?;
    let today: Day = args.next().ok_or("expected UTC day")?.parse()?;
    // Reject a day whose timestamp cannot be represented before any fixture opens.
    let now = today.checked_mul(86_400).ok_or("UTC day out of range")?;
    if !matches!(
        case.as_str(),
        "history" | "legacy" | "future" | "split" | "stale" | "rollback"
    ) {
        return Err("unknown case".into());
    }
    let open = || Connection::open_with_flags(FILE, OpenFlags::SQLITE_OPEN_READ_WRITE);
    let mut writer = open()?;
    let observer = open()?;
    let mut service = Service::new(&mut writer, move || now);
    let mut output = json!({});
    if case == "split" {
        output["link"] = decide(&mut service, &observer, today, "history")?;
    }
    output["decision"] = decide(&mut service, &observer, today, &case)?;
    if matches!(case.as_str(), "future" | "split") {
        let count = observer.execute(
            "INSERT INTO earnings(platform, source, account_id, balance, date, daily_low)
             SELECT platform, source, account_id, 13, date(?1 * 86400, 'unixepoch'),
                    CASE WHEN source='server' THEN 13 END
             FROM source_accounts WHERE platform='grass' ORDER BY source DESC",
            [today + 1],
        )?;
        if count != 2 {
            return Err("expected two effective-day closes".into());
        }
        output["boundary"] = report(&observer, today + 1, true)?;
    }
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}

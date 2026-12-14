use cashpilot_account_history::Error as HistoryError;
use cashpilot_account_schema::SCHEMA_VERSION;
use cashpilot_earnings::{self as earnings, Stream};
use rusqlite::{Connection, OptionalExtension, Transaction, params, types::ValueRef};
use sha2::{Digest, Sha256};

use super::{Account, Error, Scope, Selection, StreamId};

pub(super) fn check_schema(db: &Connection) -> Result<(), Error> {
    let version: i32 = db.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !matches!(version, SCHEMA_VERSION | 23) {
        return Err(Error::History(HistoryError::UnsupportedSchema));
    }
    Ok(())
}

pub(super) fn date(db: &Connection, now: i64, tomorrow: bool) -> Result<String, Error> {
    let offset = if tomorrow { "+1 day" } else { "+0 days" };
    db.query_row(
        "SELECT date(?1, 'unixepoch', ?2)",
        params![now, offset],
        |row| row.get::<_, Option<String>>(0),
    )?
    .filter(|date| date.as_str() >= "0001-01-01")
    .ok_or(Error::InvalidClock)
}

pub(super) fn accounts(db: &Connection, now: i64) -> Result<Vec<Account>, Error> {
    let today = date(db, now, false)?;
    let mut stmt = db.prepare(
        "WITH recent AS (
             SELECT a.id, a.retired, e.platform, e.source, nullif(e.account_id, '') AS account_id,
                    min(e.date) OVER (PARTITION BY a.id) AS first_date,
                    e.date AS last_date, e.balance, e.currency,
                    row_number() OVER (PARTITION BY a.id ORDER BY e.date DESC) AS pos
             FROM main.earnings e JOIN main.source_accounts a USING(platform,source,account_id)
             WHERE e.date <= ?1
         )
         SELECT r.id, r.platform, r.source, r.account_id, r.first_date, r.last_date,
                r.balance, r.currency, r.retired,
                CASE WHEN r.source='server' THEN 'Server'
                     ELSE 'Worker #' || coalesce(CAST(w.id AS TEXT),substr(r.id,1,8)) END AS label,
                (SELECT canonical FROM main.account_rules WHERE stream=r.id AND effective<=?1
                 ORDER BY effective DESC LIMIT 1),
                p.canonical, p.effective
         FROM recent r LEFT JOIN main.workers w ON w.client_id=r.source
         LEFT JOIN main.account_rules p ON p.stream=r.id AND p.effective=(
             SELECT min(effective) FROM main.account_rules WHERE stream=r.id AND effective>?1
         )
         WHERE r.pos=1 ORDER BY r.platform, label, r.id",
    )?;
    let mut rows = stmt.query([today])?;
    let mut accounts = Vec::new();
    while let Some(row) = rows.next()? {
        let platform: String = row.get(1)?;
        let account_id: Option<String> = row.get(3)?;
        // Do not return arbitrary local labels if the snapshot is malformed.
        Stream::new(&platform, &row.get::<_, String>(2)?, account_id.as_deref())
            .map_err(|e| Error::History(HistoryError::Ledger(e)))?;
        accounts.push(Account {
            id: StreamId(row.get(0)?),
            platform,
            account_id,
            first_date: row.get(4)?,
            last_date: row.get(5)?,
            balance: row.get(6)?,
            currency: row.get(7)?,
            retired: row.get(8)?,
            source_label: row.get(9)?,
            canonical_id: row.get(10)?,
            pending_canonical_id: row.get(11)?,
            pending_date: row.get(12)?,
        });
    }
    Ok(accounts)
}

// Ledger::preview also checks that every stream has a retained close through today.
pub(super) fn resolve(
    db: &Connection,
    selection: &Selection,
) -> Result<earnings::Selection, Error> {
    let mut stmt = db.prepare(
        "SELECT platform, source, nullif(account_id, '') FROM main.source_accounts WHERE id=?1",
    )?;
    let mut streams = Vec::with_capacity(selection.ids.len());
    for id in &selection.ids {
        let (platform, source, local): (String, String, Option<String>) = stmt
            .query_row([id.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?
            .ok_or(Error::InvalidSelection)?;
        streams.push(
            Stream::new(&platform, &source, local.as_deref())
                .map_err(|_| Error::InvalidSelection)?,
        );
    }
    Ok(earnings::Selection {
        streams,
        scope: selection.scope,
    })
}

// Hash typed, length-delimited values in stable key order. Include hidden
// readings, registrations without closes and scheduled rules. Snapshot
// equality is deliberately local to a platform, unlike PRAGMA data_version.
pub(super) fn revision(db: &Connection, platform: &str) -> Result<[u8; 32], Error> {
    let mut digest = Sha256::new();
    for sql in [
        "SELECT * FROM main.earnings WHERE platform=?1 ORDER BY id",
        "SELECT a.id, a.platform, a.source, a.account_id, a.retired, r.effective, r.canonical
         FROM main.source_accounts a LEFT JOIN main.account_rules r ON r.stream=a.id
         WHERE a.platform=?1 ORDER BY a.id, r.effective",
    ] {
        let mut stmt = db.prepare(sql)?;
        let width = stmt.column_count();
        digest.update((width as u64).to_le_bytes());
        let mut rows = stmt.query([platform])?;
        while let Some(row) = rows.next()? {
            digest.update([1]);
            for index in 0..width {
                let value = row.get_ref(index)?;
                digest.update([value.data_type() as u8]);
                match value {
                    ValueRef::Null => {}
                    ValueRef::Integer(n) => digest.update(n.to_le_bytes()),
                    ValueRef::Real(n) => digest.update(n.to_le_bytes()),
                    ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                        digest.update((bytes.len() as u64).to_le_bytes());
                        digest.update(bytes);
                    }
                }
            }
        }
        digest.update([0]);
    }
    Ok(digest.finalize().into())
}

pub(super) fn save(tx: &Transaction<'_>, selection: &Selection, now: i64) -> Result<(), Error> {
    let mode: String = tx.query_row("PRAGMA main.journal_mode", [], |row| row.get(0))?;
    if mode == "off" {
        return Err(Error::JournalingDisabled);
    }
    let effective = match selection.scope {
        Scope::History => String::from("0001-01-01"),
        Scope::Future => date(tx, now, true)?,
    };
    let canonical: String =
        tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
    let mut delete =
        tx.prepare("DELETE FROM main.account_rules WHERE stream=?1 AND effective>=?2")?;
    let mut insert =
        tx.prepare("INSERT INTO main.account_rules(stream,effective,canonical) VALUES (?1,?2,?3)")?;
    for id in &selection.ids {
        delete.execute(params![id.as_str(), effective])?;
    }
    for id in &selection.ids {
        if insert.execute(params![id.as_str(), effective, canonical])? != 1 {
            return Err(Error::IncompleteWrite);
        }
    }
    Ok(())
}

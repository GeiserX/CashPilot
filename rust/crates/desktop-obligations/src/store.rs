//! Go `internal/store/obligations.go` statements, unchanged.

use crate::State;
use rusqlite::{Connection, Transaction, params};

/// Go `ObligationState` row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateRow {
    pub slug: String,
    pub rule: String,
    pub state: State,
}

/// Go `ObligationAnchor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnchorRow {
    pub slug: String,
    pub rule: String,
    pub account_id: String,
    pub anchor_at: String,
    pub anchor_censored: bool,
}

/// Go `nullable`: `""` is NULL.
fn nullable(s: Option<&str>) -> Option<&str> {
    s.filter(|v| !v.is_empty())
}

/// Go `ListObligationState`: errors are returned, never an empty list.
pub fn list_state(conn: &Connection) -> rusqlite::Result<Vec<StateRow>> {
    let mut stmt = conn.prepare(
        "SELECT slug, rule, COALESCE(anchor_at, ''), anchor_censored, COALESCE(done_for, ''), \
                COALESCE(done_at, ''), COALESCE(snoozed_until, ''), muted \
         FROM obligation_state ORDER BY slug, rule",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(StateRow {
            slug: r.get(0)?,
            rule: r.get(1)?,
            state: State {
                anchor_at: r.get(2)?,
                anchor_censored: r.get(3)?,
                done_for: r.get(4)?,
                done_at: r.get(5)?,
                snoozed_until: r.get(6)?,
                muted: r.get(7)?,
            },
        })
    })?;
    rows.collect()
}

/// Go `ListObligationAnchors`.
pub fn list_anchors(conn: &Connection) -> rusqlite::Result<Vec<AnchorRow>> {
    let mut stmt = conn.prepare(
        "SELECT slug, rule, account_id, COALESCE(anchor_at, ''), anchor_censored \
         FROM obligation_anchors ORDER BY slug, rule, account_id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(AnchorRow {
            slug: r.get(0)?,
            rule: r.get(1)?,
            account_id: r.get(2)?,
            anchor_at: r.get(3)?,
            anchor_censored: r.get(4)?,
        })
    })?;
    rows.collect()
}

/// Go `SetObligationAccountAnchor`.
pub fn set_account_anchor(
    tx: &Transaction<'_>,
    slug: &str,
    rule: &str,
    account_id: &str,
    anchor_at: &str,
    censored: bool,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO obligation_anchors(slug, rule, account_id, anchor_at, anchor_censored) VALUES(?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT(slug, rule, account_id) DO UPDATE SET anchor_at = excluded.anchor_at, \
             anchor_censored = excluded.anchor_censored, updated_at = datetime('now')",
        params![slug, rule, account_id, nullable(Some(anchor_at)), censored],
    )?;
    Ok(())
}

/// Go `SetObligationAction`: `None` keeps the stored value; anchors untouched.
pub fn set_action(
    tx: &Transaction<'_>,
    slug: &str,
    rule: &str,
    change: &crate::Change,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO obligation_state(slug, rule, done_for, done_at, snoozed_until, muted) \
         VALUES(?1, ?2, ?3, ?4, ?5, COALESCE(?6, 0)) \
         ON CONFLICT(slug, rule) DO UPDATE SET \
             done_for = COALESCE(?3, done_for), \
             done_at = COALESCE(?4, done_at), \
             snoozed_until = COALESCE(?5, snoozed_until), \
             muted = COALESCE(?6, muted), \
             updated_at = datetime('now')",
        params![
            slug,
            rule,
            nullable(change.done_for.as_deref()),
            nullable(change.done_at.as_deref()),
            nullable(change.snoozed_until.as_deref()),
            change.muted
        ],
    )?;
    Ok(())
}

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_notifications::{Plan, RowAction};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

use crate::{Error, Result, Store, stamp};

pub const COOLDOWN_HOURS: u32 = 24;
pub const RETENTION_DAYS: u32 = 400;

// The server stores UTC seconds or fractional seconds. Right-pad the
// fraction for comparison only, preserving original timestamps on disk.
const ALERT_TIME: &str =
    "substr(created_at,1,19) || '.' || substr(substr(created_at,21) || '000000000',1,9)";

fn cutoff(now: DateTime<Utc>, age: TimeDelta) -> String {
    // An interval older than the representable range precedes every row.
    now.checked_sub_signed(age)
        .map(|t| t.format("%Y-%m-%d %H:%M:%S%.9f").to_string())
        .unwrap_or_default()
}

/// Public kind and subject, display text, and optional private evidence.
/// The database default is 24 hours. Producers can override it per call.
pub struct Alert<'a> {
    pub kind: &'a str,
    pub subject: &'a str,
    pub message: &'a str,
    pub category: Option<&'a str>,
    pub refused_at: Option<DateTime<Utc>>,
    pub account_evidence: Option<&'a Value>,
    pub cooldown_hours: u32,
}

impl<'a> Alert<'a> {
    pub fn new(kind: &'a str, subject: &'a str, message: &'a str) -> Self {
        Self {
            kind,
            subject,
            message,
            category: None,
            refused_at: None,
            account_evidence: None,
            cooldown_hours: COOLDOWN_HOURS,
        }
    }
}

/// Private restoration data. Only the separate bell entries are for display.
#[derive(Clone, PartialEq, Eq)]
pub struct HistoryRow {
    pub kind: String,
    pub subject: String,
    pub message: String,
    pub category: Option<String>,
    pub refused_at: Option<String>,
    pub account_evidence: Option<String>,
    pub created_at: String,
}

#[derive(Debug)]
#[must_use]
pub struct Settlement {
    pub retry: bool,
    pub release_worker_floor: bool,
    pub row_released: bool,
    /// Failed deletion still permits a pending claim or deferred push to retry.
    pub release_error: Option<Error>,
}

impl Store<'_> {
    /// Return the delivery's row ID on insert or pending retry. A suppressed
    /// duplicate still refreshes the text and evidence on the newest matching row.
    pub fn record_alert(&mut self, alert: &Alert<'_>, now: DateTime<Utc>) -> Result<Option<i64>> {
        let kind = alert.kind;
        let disabled = kind == "account_disabled";
        let category = alert.category.filter(|value| {
            if disabled {
                matches!(*value, "collector" | "log")
            } else {
                matches!(*value, "auth" | "transient" | "shape")
            }
        });
        let message = if kind == "flatline" {
            alert.message.to_owned()
        } else if matches!(kind, "obligation" | "reminder") {
            self.masks.redact_untruncated(alert.message)
        } else {
            self.masks.redact(alert.message)
        };
        let (refused, evidence, created) = if disabled {
            let refused = alert.refused_at.map(|time| {
                let precision = if time.timestamp_subsec_micros() == 0 {
                    SecondsFormat::Secs
                } else {
                    SecondsFormat::Micros
                };
                time.to_rfc3339_opts(precision, false)
            });
            (
                refused,
                alert
                    .account_evidence
                    .map(serde_json::to_string)
                    .transpose()?,
                now.format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            )
        } else {
            (None, None, stamp(now))
        };
        // Serialize lookup and write so concurrent writers cannot both insert.
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let recent: Option<(i64, bool)> = tx
            .query_row(
                &format!(
                    "SELECT id, push_pending FROM alerts
                     WHERE kind=?1 AND subject=?2 AND ({ALERT_TIME}) > ?3
                     ORDER BY id DESC LIMIT 1"
                ),
                params![
                    kind,
                    alert.subject,
                    cutoff(now, TimeDelta::hours(alert.cooldown_hours.into()))
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let delivery = if let Some((id, pending)) = recent {
            tx.execute(
                "UPDATE alerts SET category=?1, message=?2, refused_at=?3, account_evidence=?4,
                   created_at=CASE WHEN kind='account_disabled' AND category IS NOT ?1 AND ?1='collector'
                                   THEN ?5 ELSE created_at END
                 WHERE id=?6",
                params![category, message, refused, evidence, created, id],
            )?;
            pending.then_some(id)
        } else {
            tx.execute(
                "INSERT INTO alerts (kind,subject,message,category,push_pending,refused_at,account_evidence,created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![kind, alert.subject, message, category, disabled || kind=="claim", refused, evidence, created],
            )?;
            Some(tx.last_insert_rowid())
        };
        tx.commit()?;
        Ok(delivery)
    }

    pub fn alert_push_pending(&self, id: i64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM alerts WHERE id=?1 AND push_pending=1)",
            [id],
            |row| row.get(0),
        )?)
    }

    pub fn acknowledge_alert_push(&self, id: i64) -> Result<()> {
        self.db.execute(
            "UPDATE alerts SET push_pending=0 WHERE id=?1 AND push_pending=1",
            [id],
        )?;
        Ok(())
    }

    pub fn mark_alert_push_pending(&self, id: i64) -> Result<bool> {
        Ok(self
            .db
            .execute("UPDATE alerts SET push_pending=1 WHERE id=?1", [id])?
            == 1)
    }

    pub fn delete_alert(&self, id: i64) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM alerts WHERE id=?1", [id])? == 1)
    }

    /// Apply the shared plan for this attempt. Supply the exact row ID returned
    /// by record_alert, even if recovery replaced it during delivery.
    pub fn settle(&self, id: i64, plan: &Plan<'_>, delivered: usize) -> Result<Settlement> {
        let mut row_released = false;
        let mut release_error = None;
        match plan.row_action(delivered) {
            RowAction::Keep => self.acknowledge_alert_push(id)?,
            RowAction::KeepPending => match self.mark_alert_push_pending(id) {
                Ok(marked) => row_released = marked,
                Err(error) => release_error = Some(error),
            },
            RowAction::Release => match self.delete_alert(id) {
                Ok(deleted) => row_released = deleted,
                Err(error) => release_error = Some(error),
            },
        }
        Ok(Settlement {
            retry: plan.should_retry(delivered, row_released),
            release_worker_floor: plan.release_worker_floor(delivered),
            row_released,
            release_error,
        })
    }

    pub fn list_alerts(&self, limit: u32) -> Result<Vec<HistoryRow>> {
        let mut query = self.db.prepare(
            "SELECT kind,subject,message,category,refused_at,account_evidence,created_at
             FROM alerts ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = query.query_map([limit], |row| {
            Ok(HistoryRow {
                kind: row.get(0)?,
                subject: row.get(1)?,
                message: row.get(2)?,
                category: row.get(3)?,
                refused_at: row.get(4)?,
                account_evidence: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn alert_subjects(&self, kind: &str) -> Result<BTreeSet<String>> {
        let mut query = self
            .db
            .prepare("SELECT DISTINCT subject FROM alerts WHERE kind=?1")?;
        let rows = query.query_map([kind], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn alert_first_times(&self, kind: &str) -> Result<BTreeMap<String, String>> {
        let mut query = self.db.prepare(
            "SELECT subject, MIN(created_at) FROM alerts WHERE kind=?1 GROUP BY subject",
        )?;
        let rows = query.query_map([kind], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Recovery clears all historical matches, including older cooldown windows.
    pub fn clear_alerts(&self, kind: Option<&str>, subject: Option<&str>) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM alerts WHERE (?1 IS NULL OR kind=?1) AND (?2 IS NULL OR subject=?2)",
            params![kind, subject],
        )?)
    }

    pub fn move_worker_alerts(&self, old: &str, new: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE alerts SET subject=?2 WHERE subject=?1 AND kind IN ('worker','docker')",
            [old, new],
        )?)
    }

    /// The server purges old history during maintenance, independently of reads.
    pub fn trim_alerts(&self, now: DateTime<Utc>) -> Result<usize> {
        Ok(self.db.execute(
            &format!("DELETE FROM alerts WHERE ({ALERT_TIME}) < ?1"),
            [cutoff(now, TimeDelta::days(RETENTION_DAYS.into()))],
        )?)
    }
}

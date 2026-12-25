use std::collections::HashSet;

use cashpilot_notifications::{DeviceMasks, Group, group_of};
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::Value;

use crate::{HistoryRow, Result, Store, stamp};

const RESTORE_ROWS: usize = 100;
const ACTIVITY_ROWS: u32 = 500;

#[derive(Debug, Serialize)]
pub struct Bell {
    pub alerts: Vec<Entry>,
    pub badge_off: Vec<&'static str>,
    pub collected: bool,
    pub last_run_age_seconds: u64,
    pub collection_stale: bool,
}

impl Bell {
    pub fn badge_count(&self) -> usize {
        self.alerts
            .iter()
            .filter(|entry| !self.badge_off.contains(&entry.kind.as_str()))
            .count()
    }
}

#[derive(Debug, Serialize)]
pub struct Entry {
    pub kind: String,
    pub platform: String,
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The stored subject of a worker, Docker, proxied or stall alert. The
    /// router hashes it into `focus_id`. Each entry carries its own, so
    /// filtering out one restored alert never changes another one's focus.
    #[serde(skip)]
    pub focus_target: Option<String>,
}

impl Entry {
    pub fn group(&self) -> Option<&'static Group> {
        group_of(&self.kind)
    }

    fn from_row(row: &HistoryRow, platform: String, masks: &DeviceMasks) -> Self {
        // Legacy notices and collector rows can predate redaction. Mask before clipping.
        let mut error = if matches!(row.kind.as_str(), "notice" | "collector") {
            masks.redact(&row.message)
        } else {
            row.message.clone()
        };
        if let Some((end, _)) = error.char_indices().nth(200) {
            error.truncate(end);
            error.push_str("...");
        }
        Self {
            kind: row.kind.clone(),
            platform,
            error,
            category: if row.kind == "account_disabled" || row.kind.starts_with("activity_") {
                None
            } else {
                row.category.clone().filter(|category| !category.is_empty())
            },
            focus_target: (matches!(row.kind.as_str(), "worker" | "docker" | "proxied" | "stall")
                && !row.subject.is_empty())
            .then(|| row.subject.clone()),
        }
    }

    fn failure(platform: &str, error: &str) -> Self {
        Self {
            kind: "collector".into(),
            platform: platform.into(),
            error: error.into(),
            category: None,
            focus_target: None,
        }
    }
}

fn time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.with_timezone(&Utc))
        .or_else(|| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|at| at.and_utc())
        })
}

// The last successful balance supersedes older evidence. A collector at
// the same instant still counts, but a non-renewing refusal must be newer.
fn still_disabled(row: &HistoryRow, read: Option<DateTime<Utc>>) -> bool {
    let Some(source) = row.category.as_deref() else {
        return true;
    };
    let evidence = row
        .account_evidence
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    let collector = evidence["collector_at"]
        .as_str()
        .and_then(time)
        .or_else(|| time(&row.created_at));
    if source == "collector" && collector.zip(read).is_none_or(|(at, read)| at >= read) {
        return true;
    }
    let active = |at: Option<DateTime<Utc>>| at.zip(read).is_none_or(|(at, read)| at > read);
    if let Some(copies) = evidence["copies"].as_array() {
        return copies.iter().any(|item| {
            let Some([worker, name, at, renewing]) = item.as_array().map(Vec::as_slice) else {
                return false;
            };
            (worker.is_null() || worker.is_i64())
                && name.is_string()
                && (renewing.as_bool() == Some(true) || active(at.as_str().and_then(time)))
        });
    }
    (source == "log" || row.refused_at.is_some())
        && active(row.refused_at.as_deref().and_then(time))
}

impl Store<'_> {
    pub fn record_collection_attempt(&self, succeeded: bool) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO collection_status (id,succeeded) VALUES (1,?1)",
            [succeeded],
        )?;
        Ok(())
    }

    pub fn last_collection_attempt(&self) -> Result<Option<bool>> {
        Ok(self
            .db
            .query_row(
                "SELECT succeeded FROM collection_status WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn balance_read(&self, subject: &str) -> Result<Option<DateTime<Utc>>> {
        let stored: Option<String> = self
            .db
            .query_row(
                "SELECT value FROM config WHERE key=?1",
                [format!("_balance_read_at:{subject}")],
                |row| row.get(0),
            )
            .optional()?;
        Ok(stored.as_deref().and_then(time))
    }

    fn platform(&self, row: &HistoryRow) -> Result<String> {
        let subject = row.subject.as_str();
        match row.kind.as_str() {
            "worker" | "docker" => {
                let name: Option<String> = self
                    .db
                    .query_row(
                        "SELECT name FROM workers WHERE client_id=?1",
                        [subject],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(name.unwrap_or_else(|| subject.to_owned()))
            }
            "proxied" | "stall" => Ok(subject
                .rsplit_once('@')
                .map(|(slug, _)| slug)
                .filter(|slug| !slug.is_empty())
                .unwrap_or(subject)
                .to_owned()),
            _ => Ok(subject.to_owned()),
        }
    }

    fn restore(&self, rows: &[HistoryRow]) -> Result<Vec<Entry>> {
        let mut seen = HashSet::new();
        let mut disabled = HashSet::new();
        let mut causes = Vec::new();
        let mut alerts = Vec::new();
        for row in rows.iter().take(RESTORE_ROWS) {
            let kind = row.kind.as_str();
            if !matches!(
                kind,
                "collector"
                    | "retention"
                    | "payout"
                    | "flatline"
                    | "worker"
                    | "notice"
                    | "container"
                    | "missing"
                    | "account_disabled"
                    | "proxied"
                    | "docker"
                    | "stall"
            ) || !seen.insert((kind, row.subject.as_str()))
            {
                continue;
            }
            if kind == "account_disabled" {
                if still_disabled(row, self.balance_read(&row.subject)?) {
                    disabled.insert(row.subject.as_str());
                    causes.push(Entry::from_row(row, row.subject.clone(), self.masks));
                }
            } else {
                alerts.push(Entry::from_row(row, self.platform(row)?, self.masks));
            }
        }
        alerts.retain(|entry| {
            !matches!(entry.kind.as_str(), "collector" | "container")
                || !disabled.contains(entry.platform.as_str())
        });
        alerts.extend(causes);
        Ok(alerts)
    }

    /// Read the bell and the rows used to display it from one SQLite snapshot.
    pub fn bell_with<T>(
        &self,
        owner: bool,
        now: DateTime<Utc>,
        age_seconds: u64,
        interval_minutes: u32,
        read: impl FnOnce(&rusqlite::Connection) -> T,
    ) -> Result<(Bell, T)> {
        let tx = self.db.unchecked_transaction()?;
        let bell = self.bell(owner, now, age_seconds, interval_minutes)?;
        let related = read(&tx);
        tx.commit()?;
        Ok((bell, related))
    }

    /// Reconstruct the persisted part of the bell. Reading does not acknowledge
    /// pushes or mutate history. Supply monotonic age separately from UTC.
    pub fn bell(
        &self,
        owner: bool,
        now: DateTime<Utc>,
        age_seconds: u64,
        interval_minutes: u32,
    ) -> Result<Bell> {
        let badge_off = self.preferences()?.badge_off_kinds();
        let history = self.list_alerts(if owner {
            ACTIVITY_ROWS
        } else {
            RESTORE_ROWS as u32
        });
        let rows = history.as_deref().unwrap_or_default();
        let mut alerts = self.restore(rows)?;
        let attempt = self.last_collection_attempt()?;
        let collected = attempt.is_some()
            || !alerts.is_empty()
            || self
                .db
                .query_row("SELECT EXISTS(SELECT 1 FROM earnings)", [], |r| {
                    r.get::<_, bool>(0)
                })?;
        if history.is_err() {
            eprintln!("Could not read saved alerts");
            alerts.push(Entry::failure(
                "alerts",
                "Could not restore saved alerts. See server logs.",
            ));
        }
        if attempt == Some(false) {
            alerts.retain(|entry| entry.platform != "collection");
            alerts.push(Entry::failure(
                "collection",
                "Collection run failed — see server logs",
            ));
        }
        // Activity is refreshed separately, after establishing collection state.
        if owner {
            let cutoff = stamp(
                now.checked_sub_signed(TimeDelta::days(1))
                    .unwrap_or(DateTime::<Utc>::MIN_UTC),
            );
            let mut subjects = HashSet::new();
            for row in rows {
                if row.kind.starts_with("activity_")
                    && row.created_at >= cutoff
                    && subjects.insert(row.subject.as_str())
                {
                    let platform = row.subject.split(':').nth(1).unwrap_or(&row.subject);
                    alerts.push(Entry::from_row(row, platform.to_owned(), self.masks));
                }
            }
        }
        Ok(Bell {
            alerts,
            badge_off,
            collected,
            last_run_age_seconds: age_seconds,
            // The server allows 2.5 collection intervals before declaring a stall.
            collection_stale: age_seconds > u64::from(interval_minutes) * 150,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HistoryRow;

    #[test]
    fn collector_row_stored_before_redaction_is_redacted_on_read() {
        let secret_val = format!("{}{}", "tok_", "0123456789abcdef");
        let row = HistoryRow {
            refused_at: None,
            account_evidence: None,
            kind: "collector".into(),
            subject: "earnapp".into(),
            message: format!("provider failed (token={secret_val})"),
            category: Some("auth".into()),
            created_at: "2026-12-22 00:00:00".into(),
        };
        let entry = Entry::from_row(
            &row,
            "earnapp".into(),
            &DeviceMasks::from_catalog(std::iter::empty(), None),
        );
        assert!(
            !entry.error.contains(&secret_val),
            "raw stored collector token leaked: {}",
            entry.error
        );
        assert!(entry.error.contains("<redacted>"), "got: {}", entry.error);
    }
}

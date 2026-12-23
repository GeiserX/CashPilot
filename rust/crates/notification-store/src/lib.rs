//! Blocking notification persistence for injected, migrated synthetic server
//! databases. The caller supplies all times, policy inputs and delivery counts.

mod bell;
mod history;

pub use bell::{Bell, Entry};
pub use history::{Alert, COOLDOWN_HOURS, HistoryRow, RETENTION_DAYS, Settlement};

use cashpilot_notifications::{CONFIG_KEY, DeviceMasks, Preferences};
use cashpilot_store_server::is_supported_reader_version;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::fmt;

#[derive(Debug)]
pub enum Error {
    UnsupportedSchema,
    InvalidSettings(String),
    Json(serde_json::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSchema => f.write_str("unsupported notification schema"),
            Self::InvalidSettings(reason) => f.write_str(reason),
            Self::Json(_) => f.write_str("notification encoding failed"),
            Self::Sqlite(err) => match err {
                rusqlite::Error::SqliteFailure(code, Some(msg)) => {
                    write!(
                        f,
                        "notification database operation failed ({:?}: {msg})",
                        code.code
                    )
                }
                rusqlite::Error::SqliteFailure(code, None) => {
                    write!(
                        f,
                        "notification database operation failed ({:?})",
                        code.code
                    )
                }
                other => write!(f, "notification database operation failed ({other})"),
            },
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(e) => Some(e),
            Self::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn stamp(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%d %H:%M:%S").to_string()
}

pub struct Store<'a> {
    db: &'a mut Connection,
    masks: &'a DeviceMasks,
}

impl<'a> Store<'a> {
    /// Borrow a synthetic server connection. This never opens or migrates a file.
    pub fn new(db: &'a mut Connection, masks: &'a DeviceMasks) -> Result<Self> {
        let version: i32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let columns: i32 = db.query_row(
            "SELECT count(*) FROM pragma_table_info('alerts')
             WHERE name IN ('id','kind','subject','message','category','push_pending',
                            'refused_at','account_evidence','created_at')",
            [],
            |row| row.get(0),
        )?;
        if !is_supported_reader_version(version) || columns != 9 {
            return Err(Error::UnsupportedSchema);
        }
        Ok(Self { db, masks })
    }

    /// Missing or invalid saved JSON restores the shared defaults.
    pub fn preferences(&self) -> Result<Preferences> {
        let stored: Option<String> = self
            .db
            .query_row(
                "SELECT value FROM config WHERE key = ?1",
                [CONFIG_KEY],
                |row| row.get(0),
            )
            .optional()?;
        Ok(Preferences::load(stored.as_deref()))
    }

    /// Call after owner authorization. Publish the returned snapshot only on success.
    pub fn save_preferences(
        &mut self,
        raw: &Value,
        actor: &str,
        uid: i64,
        now: DateTime<Utc>,
    ) -> Result<Preferences> {
        let settings = Preferences::normalize(raw).map_err(Error::InvalidSettings)?;
        let json = serde_json::to_string(&settings)?;
        let at = stamp(now);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            params![CONFIG_KEY, json, at],
        )?;
        tx.execute(
            "INSERT INTO audit_events (created_at, action, target, outcome, actor, actor_uid)
             VALUES (?1, 'notifications_saved', 'notifications', 'ok', ?2, ?3)",
            params![at, actor.chars().take(300).collect::<String>(), uid],
        )?;
        tx.commit()?;
        Ok(settings)
    }
}

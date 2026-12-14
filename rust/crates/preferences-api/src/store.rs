//! Synchronous equivalents of app/database.py's user_preferences helpers.

use rusqlite::{Connection, OptionalExtension, Result, params};
use serde::Serialize;

/// The stored row has metadata and an integer flag, unlike the initial GET.
#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Preferences {
    pub user_id: i64,
    pub setup_mode: String,
    pub selected_categories: String,
    pub timezone: String,
    pub setup_completed: i64,
    pub theme: Option<String>,
    pub language: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// None leaves a column alone. Some("auto") clears the saved language.
#[derive(Debug, Default)]
pub struct PreferencesUpdate<'a> {
    pub setup_mode: Option<&'a str>,
    pub selected_categories: Option<&'a str>,
    pub timezone: Option<&'a str>,
    pub setup_completed: Option<bool>,
    pub theme: Option<&'a str>,
    pub language: Option<&'a str>,
}

/// Borrow a migrated synthetic server connection. The caller owns transactions
/// and foreign-key configuration. HTTP validation lives outside this store.
pub struct Store<'a> {
    db: &'a Connection,
}

impl<'a> Store<'a> {
    pub fn new(db: &'a Connection) -> Self {
        Self { db }
    }

    pub fn get(&self, uid: i64) -> Result<Option<Preferences>> {
        self.db
            .query_row(
                "SELECT user_id, setup_mode, selected_categories, timezone, setup_completed,
                    theme, language, created_at, updated_at
             FROM user_preferences WHERE user_id = ?1",
                [uid],
                |row| {
                    Ok(Preferences {
                        user_id: row.get(0)?,
                        setup_mode: row.get(1)?,
                        selected_categories: row.get(2)?,
                        timezone: row.get(3)?,
                        setup_completed: row.get(4)?,
                        theme: row.get(5)?,
                        language: row.get(6)?,
                        created_at: row.get(7)?,
                        updated_at: row.get(8)?,
                    })
                },
            )
            .optional()
    }

    /// One upsert so concurrent, disjoint edits cannot replace each other.
    pub fn save(&self, uid: i64, patch: &PreferencesUpdate<'_>) -> Result<()> {
        self.db.execute(
            "INSERT INTO user_preferences
                (user_id, setup_mode, selected_categories, timezone, setup_completed, theme, language, updated_at)
             VALUES (?1, COALESCE(?2, 'fresh'), COALESCE(?3, '[]'), COALESCE(?4, 'UTC'),
                     COALESCE(?5, 0), ?6, NULLIF(?7, 'auto'), datetime('now'))
             ON CONFLICT(user_id) DO UPDATE SET
                setup_mode = COALESCE(?2, setup_mode),
                selected_categories = COALESCE(?3, selected_categories),
                timezone = COALESCE(?4, timezone),
                setup_completed = COALESCE(?5, setup_completed),
                theme = COALESCE(?6, theme),
                language = CASE WHEN ?7 IS NULL THEN language ELSE NULLIF(?7, 'auto') END,
                updated_at = datetime('now')",
            params![
                uid,
                patch.setup_mode,
                patch.selected_categories,
                patch.timezone,
                patch.setup_completed,
                patch.theme,
                patch.language,
            ],
        )?;
        Ok(())
    }

    /// Unlike save, this helper never creates a missing row.
    pub fn mark_setup_completed(&self, uid: i64) -> Result<()> {
        self.db.execute(
            "UPDATE user_preferences SET setup_completed = 1, updated_at = datetime('now')
             WHERE user_id = ?1",
            [uid],
        )?;
        Ok(())
    }
}

//! What the bell says about new images (Go `imageUpdateNotifications`,
//! `app_image_updates.go:367-397`).

use crate::app::CatalogEntryMeta;
use crate::i18n;
use crate::notifications::Notification;
use crate::state::DeploymentRecord;
use cashpilot_store_desktop::Store;

/// The newest row of each deployed service, the newest first. A later look that found the service
/// in order has cleared its rows, and then nothing is said.
pub(crate) fn image_update_notifications(
    store: &Store,
    locale: &str,
    deployments: &[DeploymentRecord],
    catalog: &[CatalogEntryMeta],
) -> Result<Vec<Notification>, String> {
    let failed = |e: rusqlite::Error| format!("failed to read image_updates: {e}");
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT slug, result, detail FROM image_updates
             WHERE id IN (SELECT MAX(id) FROM image_updates GROUP BY slug) AND cleared = 0
             ORDER BY id DESC",
        )
        .map_err(failed)?;
    let rows = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(failed)?;
    let rows = rows.collect::<Result<Vec<(String, String, String)>, _>>();
    let deployed = |slug: &str| deployments.iter().any(|d| d.slug == slug);
    let mut items = Vec::new();
    for (slug, result, detail) in rows.map_err(failed)? {
        let (level, title) = match result.as_str() {
            "rolled_back" => ("error", "go.imageupdates.notify.undone"),
            "failed" => ("warning", "go.imageupdates.notify.failed"),
            "available" => ("info", "go.imageupdates.notify.available"),
            "skipped" => ("info", "go.imageupdates.notify.skipped"),
            _ => continue,
        };
        if !deployed(&slug) {
            continue;
        }
        let entry = catalog.iter().find(|m| m.slug == slug);
        let name = entry.map_or(slug.as_str(), |m| m.name.as_str());
        let message = match result.as_str() {
            "available" => i18n::t(locale, "go.imageupdates.notify.availableMessage", &[]),
            _ => detail,
        };
        items.push(Notification {
            level: level.to_owned(),
            title: i18n::t(locale, title, &[("name", name)]),
            message,
            runtime: false,
            reminder: None,
            dynamic: None,
        });
    }
    Ok(items)
}

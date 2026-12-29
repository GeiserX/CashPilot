//! The device of a deploy at its provider.

use cashpilot_desktop_fleet::db;
use cashpilot_desktop_fleet::store_fleet::delete_pending_device_link;
use cashpilot_desktop_fleet::{
    DEVICE_LINK_CALL_TIMEOUT, DeviceLinkRegistrar, RegisterOutcome, drop_other_device_links,
    new_pending_device_link, upsert_pending_device_link,
};
use chrono::Utc;
use std::collections::BTreeMap;

use super::Fleet;

impl Fleet {
    /// Add the device that was just deployed to the account of the user, where the provider can
    /// (Go `registerDevice`). The deploy is done, so nothing here fails it: without a clear "added"
    /// the user reads the manual step. Answers whether that changed for the window.
    pub(crate) async fn register_device(
        &self,
        slug: &str,
        creds: &BTreeMap<String, String>,
    ) -> bool {
        let Ok(app) = self.app() else {
            return false;
        };
        let mut entries = app.engines().catalog.entries().into_iter();
        let Some(link) = entries.find(|e| e.slug == slug).and_then(|e| e.device_link) else {
            return false;
        };
        let id = creds.get(&link.id_env).map_or("", |id| id.trim());
        let db = self.db.as_ref();
        let wrong = |e| eprintln!("device links: {slug}: {e}");
        // This deploy replaced any other device.
        let _ = db::write(db, |c| drop_other_device_links(c, slug, id)).map_err(wrong);

        let before = self.devices.added_to(slug, creds);
        let call = app.cancellation_token().child_token();
        let asked = self.links.register_device(slug, creds, call.clone());
        // Go takes a provider that does not answer in time for a refusal. It said nothing, so it is
        // asked again later, as the retry does.
        let asked = tokio::time::timeout(DEVICE_LINK_CALL_TIMEOUT, asked).await;
        call.cancel();
        let added = match asked.unwrap_or(RegisterOutcome::RetryLater) {
            RegisterOutcome::Added => {
                let done = db::write(db, |c| delete_pending_device_link(c, slug, id));
                let _ = done.map_err(wrong);
                Some(id)
            }
            RegisterOutcome::RetryLater => {
                let row = new_pending_device_link(slug, id, Utc::now().timestamp());
                let _ = db::write(db, |c| upsert_pending_device_link(c, &row)).map_err(wrong);
                None
            }
            // A row of an earlier try stays, as in Go: this can also be an outage, and only a
            // confirmed addition or a day ends the retry.
            RegisterOutcome::Failed => None,
        };
        // `links` noted an added one, with the login that it was asked with.
        if added.is_none() {
            self.devices.set_added(slug, creds, None);
        }
        before.as_deref() != added
    }
}

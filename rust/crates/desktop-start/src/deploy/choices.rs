//! What the user decides about a service without a deploy.

use cashpilot_desktop_fence::consent::{
    ConsentService, Consents, FileConfig, accept_session_risk, revoke_session_risk,
};
use cashpilot_desktop_services::image_updates::app_dir_of;
use cashpilot_desktop_services::{CustomDefinition, CustomServiceView};
use chrono::Utc;

use super::Deploys;
use super::form::manual_only;

impl Deploys {
    /// The user accepts the notice `text_version` of `slug` (Go `AcceptSessionRisk`). Answers with
    /// every notice that is accepted. It waits for the lock of the settings, so not on a worker.
    pub fn accept_risk(&self, slug: &str, text_version: &str) -> Result<Consents, String> {
        let known = |slug: &str| {
            let service = self.services.get_service(slug).ok()?;
            let platforms = service.raw["platforms"].as_array();
            let platforms = platforms.into_iter().flatten();
            let platforms = platforms.filter_map(|p| Some(p.as_str()?.to_owned()));
            let collector = service.raw["collector"]["type"].as_str();
            Some(ConsentService {
                manual_only: manual_only(&service),
                collector_type: collector.unwrap_or_default().to_owned(),
                platforms: platforms.collect(),
                name: service.name,
                category: service.category,
            })
        };
        let now = Utc::now().timestamp();
        self.with_settings(|file| accept_session_risk(true, file, known, slug, text_version, now))
    }

    /// Go `RevokeSessionRisk`.
    pub fn revoke_risk(&self, slug: &str) -> Result<Consents, String> {
        self.with_settings(|file| revoke_session_risk(true, file, slug))
    }

    /// Change the saved settings, and have this app use them.
    fn with_settings(
        &self,
        change: impl FnOnce(&FileConfig) -> Result<Consents, String>,
    ) -> Result<Consents, String> {
        self.app.ready()?;
        let all = change(&FileConfig::new(app_dir_of(&self.app)?))?;
        self.app.reload_config()?;
        Ok(all)
    }

    /// The Compose file of these services for a computer with `arch`, and none means this one (Go
    /// `ExportCompose`, before its dialog). It has the names of the logins and no value.
    pub async fn compose_file(&self, slugs: &[String], arch: &str) -> Result<String, String> {
        self.services.export_compose(slugs, arch, None).await
    }

    /// Go `ListCustomServices`.
    pub fn list_custom_services(&self) -> Result<Vec<CustomServiceView>, String> {
        self.services.list_custom_services()
    }

    /// Add a service of the user (`slug` is empty) or change one (Go `SaveCustomService`).
    pub fn save_custom_service(
        &self,
        slug: &str,
        definition: &CustomDefinition,
    ) -> Result<CustomServiceView, String> {
        let saved = self.services.save_custom_service(slug, definition)?;
        self.earnings_catalog
            .upsert_custom(crate::custom_service_meta(&saved.slug, &saved.name));
        self.app.emit_changed();
        Ok(saved)
    }

    /// Go `DeleteCustomService`.
    pub async fn delete_custom_service(&self, slug: &str) -> Result<(), String> {
        self.services.delete_custom_service(slug).await?;
        self.earnings_catalog.remove_custom(slug);
        self.app.emit_changed();
        Ok(())
    }
}

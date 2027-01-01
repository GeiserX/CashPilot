//! What the Secure VM on Linux asks the app: which earners can go in, what runs on this computer, and
//! the deploy of one from the login that the user saved.

use crate::Desktop;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::securevm::{
    LINUX_VM_SLUGS, SecureVmTerms, VmDeploy, linux_vm_refusal, linux_vm_terms,
};
use cashpilot_desktop_fleet::catalog_spec::{
    LeadServiceMeta, SpecInput, build_deploy_spec, deploy_timeout, device_name,
};
use cashpilot_desktop_fleet::worker_api::NO_CONTAINER;
use cashpilot_desktop_services::lifecycle::list_deployments;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// The first deploy of an earner downloads its image into the VM.
const FIRST_DOWNLOAD: Duration = Duration::from_secs(600);

/// An earner that can go in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VmEarner {
    pub slug: String,
    pub name: String,
    /// The app deployed it on this computer.
    pub here: bool,
    /// What the user has to know before the start, when the terms do not mention virtual machines.
    pub terms: Option<SecureVmTerms>,
}

impl Desktop {
    /// The earners that are on offer, by name.
    pub fn vm_earners(&self) -> Vec<VmEarner> {
        let here = self.deployed_here().unwrap_or_default();
        let catalog = self.parts.docker.catalog.shared_catalog();
        let all = catalog.visible();
        let all = all.filter(|s| LINUX_VM_SLUGS.contains(&s.slug()));
        let mut all: Vec<VmEarner> = all
            .filter_map(|s| {
                Some(VmEarner {
                    terms: linux_vm_terms(s.slug(), &s.data()["terms"])?,
                    slug: s.slug().to_owned(),
                    name: s.data()["name"].as_str().unwrap_or(s.slug()).to_owned(),
                    here: here.contains(s.slug()),
                })
            })
            .collect();
        all.sort_by_key(|e| e.name.to_lowercase());
        all
    }

    fn deployed_here(&self) -> Result<BTreeSet<String>, String> {
        let rows = list_deployments(&self.app)?;
        Ok(rows.into_iter().map(|row| row.slug).collect())
    }

    /// The services with a copy on this computer: those that the app deployed, also while Docker is
    /// off, and those that Docker has of CashPilotClub.
    pub async fn copies_here(&self) -> Result<BTreeSet<String>, String> {
        let mut here = self.deployed_here()?;
        if self.app.runtime_status().await.available {
            let all = self
                .app
                .engines()
                .runtime
                .list(self.app.cancellation_token());
            let all = all.await.map_err(|e| e.to_string())?;
            here.extend(all.into_iter().map(|c| c.slug));
        }
        Ok(here)
    }

    /// The deploy of `slug` for the worker in the VM, which has this client id. It says that no
    /// container is there yet, so the worker never replaces one.
    pub fn vm_deploy(&self, slug: &str, client_id: &str) -> Result<VmDeploy, String> {
        let catalog = self.parts.docker.catalog.shared_catalog();
        let service = catalog
            .get(slug)
            .filter(|_| LINUX_VM_SLUGS.contains(&slug))
            .filter(|s| linux_vm_terms(slug, &s.data()["terms"]).is_some())
            .ok_or_else(|| say(linux_vm_refusal(slug), &[]))?;
        let service = LeadServiceMeta::from_catalog(service);
        let stored = self.app.get_credentials(slug).map_err(|e| e.to_string())?;
        let given = |key: &str| stored.get(key).is_some_and(|v| !v.trim().is_empty());
        let mut needed = service.env_vars.iter().filter(|v| v.required);
        if needed.any(|v| v.default.trim().is_empty() && !given(&v.key)) {
            return Err(say("go.linuxvm.saveSettings", &[]));
        }
        let prefix = self.app.live_config()?.hostname_prefix;
        let input = SpecInput {
            typed: &BTreeMap::new(),
            stored: &stored,
            local_hostname: &cashpilot_desktop_app::device_hostname(),
            device_name: &device_name(&prefix, client_id, 0),
            // The VM runs on no other kind of computer.
            worker_arch: "amd64",
            worker_features: &[],
            worker_gpu_grants: None,
            custom_image: "",
        };
        let mut spec = build_deploy_spec(&service, &input)?;
        spec.expected_container = NO_CONTAINER.to_owned();
        let secret = service.env_vars.iter().filter(|v| v.secret);
        let hide = secret.filter_map(|v| spec.env.get(&v.key).cloned());
        Ok(VmDeploy {
            hide: hide.collect(),
            body: serde_json::to_vec(&spec).map_err(|e| e.to_string())?,
            timeout: deploy_timeout(service.stop_timeout).max(FIRST_DOWNLOAD),
        })
    }
}

//! A deploy that the user asks for in the window, with everything around it: the logins, the
//! refusals before anything is touched, the device at its provider, and the first balance
//! (Go `deployVia`, app.go).

use crate::ip_checks::line_to_judge;
use cashpilot_desktop_app::i18n::{join, say};
use cashpilot_desktop_app::{DeploymentRecord, DesktopApp, RuntimeStatus, WalletReport};
use cashpilot_desktop_earnings::{EarningsApp, scrub_credentials};
use cashpilot_desktop_fleet::hub::FleetRateLimiter;
use cashpilot_desktop_services::preflight::PreflightReport;
use cashpilot_desktop_services::{
    DeployFailure, DeployOptions, Deployed, Logins, Reached, ServiceManager, ServiceRecord,
    deploy_rules, is_custom_slug, lifecycle,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

mod choices;
mod form;
mod wallet;

pub use cashpilot_desktop_fence::consent::Consents;
pub use form::{CopyLimit, copy_limit};
use wallet::GENERATE;
pub use wallet::{NewWallet, WalletChoice, WalletDeploy, WalletOutcome};

use crate::fleet::Fleet;

type Values = BTreeMap<String, String>;

/// Before the text of a deploy that failed after its first copy ran with the new logins. The page
/// looks for it, and forgets what was typed (Go `savedPartialDeployError`).
const LOGINS_SAVED: &str = "[deploy_credentials_saved] ";

/// What the user chose next to the logins.
#[derive(Debug, Clone, Default)]
pub struct Choice {
    /// `None` keeps the image of the deployment, `""` goes back to the one of the catalog.
    pub image: Option<String>,
    /// `None` keeps the number of copies.
    pub instances: Option<u32>,
    /// The proxy that the user agreed to leave.
    pub leave_route: Option<i64>,
    /// Only a service that keeps its wallet in a file reads it.
    pub wallet: WalletChoice,
}

/// A deploy that did not do all of it.
struct Failed {
    why: String,
    /// What it did with the wallet, when a copy runs with it.
    wallet: Option<WalletReport>,
    /// There can be a new wallet, and nobody knows.
    new_wallet: bool,
}

impl From<String> for Failed {
    fn from(why: String) -> Self {
        Self {
            why,
            wallet: None,
            new_wallet: false,
        }
    }
}

/// Go `AdminStep`. Only a program that runs without Docker needs a rule of the firewall, and this
/// build runs none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AdminStep {
    pub needed: bool,
}

pub struct Deploys {
    app: Arc<DesktopApp>,
    services: Arc<ServiceManager>,
    earnings: Arc<EarningsApp>,
    fleet: Arc<Fleet>,
    /// One deploy of a service at a time, from its logins to its first balance.
    turns: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The questions for the words of a wallet.
    reveals: FleetRateLimiter,
    /// The services with a new wallet whose words nobody has written down yet.
    unwritten: Mutex<BTreeSet<String>>,
}

impl Deploys {
    pub(crate) fn new(
        app: Arc<DesktopApp>,
        services: Arc<ServiceManager>,
        earnings: Arc<EarningsApp>,
        fleet: Arc<Fleet>,
    ) -> Self {
        Self {
            app,
            services,
            earnings,
            fleet,
            turns: Mutex::default(),
            reveals: wallet::reveals(),
            unwritten: Mutex::default(),
        }
    }

    /// What could keep the service from earning on this computer. While the IP checks know
    /// nothing about its line, the report names that among what it did not check.
    pub async fn preflight(&self, slug: &str) -> Result<PreflightReport, String> {
        // Another process can have added a service of the user.
        self.services.reload_custom_overlay()?;
        let status = self.status().await;
        let arch = status.tools.get("daemon.arch").cloned();
        let arch = arch.unwrap_or_default();
        let line = line_to_judge(&self.app);
        self.services.preflight_service(slug, &arch, line).await
    }

    pub fn admin_step(&self, slug: &str) -> Result<AdminStep, String> {
        self.services.reload_custom_overlay()?;
        self.service(slug)?;
        Ok(AdminStep::default())
    }

    /// Deploy `slug` with the logins that the user typed. None at all means the saved ones.
    pub async fn deploy(
        &self,
        slug: &str,
        typed: &Values,
        choice: Choice,
    ) -> Result<DeploymentRecord, String> {
        let done = self.run(slug, typed, choice).await;
        done.map(|d| d.record).map_err(|failed| failed.why)
    }

    async fn run(&self, slug: &str, typed: &Values, choice: Choice) -> Result<Deployed, Failed> {
        let _work = self.app.running().begin()?;
        self.services.reload_custom_overlay()?;
        self.service(slug)?;
        // Before it waits for another deploy: a save that the user makes meanwhile is newer.
        let saves = self.explicit_saves(slug)?;
        let turn = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(turns.entry(slug.to_owned()).or_default())
        };
        let cancel = self.app.cancellation_token();
        let Some(_turn) = cancel.run_until_cancelled(turn.lock()).await else {
            return Err(say("go.runtime.lock.closing", &[]).into());
        };
        // The user can have changed it meanwhile, and what runs is what is saved now.
        self.services.reload_custom_overlay()?;
        let service = self.service(slug)?;

        // Go gives a service of the user its saved definition only.
        let creds = if is_custom_slug(slug) {
            Values::new()
        } else {
            self.earnings.with_saved_secrets(slug, typed, true)?
        };
        let checked = self.refuse(&service, &creds, &choice).await;
        let instances = checked.inspect_err(|e| self.app.emit_error("deploy", e))?;

        let (wallet_mode, wallet_phrase) = choice.wallet.into_parts();
        // Any other service has no wallet to lose.
        let new_wallet = deploy_rules::seed_file_hint(&service)
            .filter(|_| wallet_mode == GENERATE)
            .map(|hint| hint.path);
        let opts = DeployOptions {
            image: choice.image,
            instances,
            leave_route: choice.leave_route,
            saves_seen: Some(saves),
            wallet_mode,
            wallet_phrase,
            ..DeployOptions::default()
        };
        // Without typed logins nothing is saved.
        let nothing = Values::new();
        let values = if typed.is_empty() { &nothing } else { &creds };
        // When nobody can tell whether there is a new wallet, its words count.
        let maybe_new = |failed: &DeployFailure| {
            new_wallet.as_ref().is_some_and(|file| {
                failed.reached == Reached::Unknown || wallet::stays(&failed.message, file)
            })
        };
        // It tells the window its errors itself.
        let done = match self.services.deploy(slug, values, opts).await {
            Ok(done) => {
                self.settle_words(slug, done.wallet.as_ref(), false);
                done
            }
            Err(failed) => {
                let new_wallet = maybe_new(&failed);
                self.settle_words(slug, failed.wallet.as_ref(), new_wallet);
                if failed.reached != Reached::Refused {
                    self.app.emit_changed();
                }
                return Err(Failed {
                    new_wallet,
                    wallet: failed.wallet,
                    why: self.with_logins(slug, typed, failed.message, failed.logins),
                });
            }
        };
        self.app.emit_changed();
        let mut left = done.volumes_left.clone();
        if let Logins::NotSaved(why) = &done.logins {
            // What asks the provider later reads the saved logins, and those are of another account.
            left.insert(0, why.clone());
        } else {
            if self.fleet.register_device(slug, &done.used.0).await {
                self.app.emit_changed();
            }
            if self.earnings.collects(slug) {
                self.earnings.start_post_deploy_collect(slug);
            }
        }
        if left.is_empty() {
            return Ok(done);
        }
        Err(Failed {
            why: left.join("\n"),
            wallet: done.wallet,
            new_wallet: false,
        })
    }

    /// Why a deploy failed, and what became of the logins.
    fn with_logins(&self, slug: &str, typed: &Values, why: String, logins: Logins) -> String {
        let fields = self.earnings.credential_fields(slug);
        let secret = |(key, value): (&String, &String)| {
            fields.get(key) == Some(&true) && !value.trim().is_empty()
        };
        match logins {
            Logins::Saved if typed.iter().any(secret) => {
                let text = say("go.app.credentials.savedForRetry", &[("error", &why)]);
                format!("{LOGINS_SAVED}{text}")
            }
            Logins::NotSaved(unsaved) => join(&why, &unsaved),
            _ => why,
        }
    }

    fn service(&self, slug: &str) -> Result<ServiceRecord, String> {
        self.app.ready()?;
        let known = self.services.get_service(slug);
        known.map_err(|_| say("go.app.unknownService", &[("slug", slug)]))
    }

    /// What stops a deploy before something is touched or saved, else how many copies to ask for.
    /// `ServiceManager` refuses more: also a secret while the user wants secrets in a file.
    async fn refuse(
        &self,
        service: &ServiceRecord,
        creds: &Values,
        choice: &Choice,
    ) -> Result<Option<u32>, String> {
        let before = lifecycle::get_deployment(&self.app, &service.slug)?;
        let instances = form::check(service, creds, choice, before.as_ref())
            .map_err(|e| scrub_credentials(&e, creds))?;
        let status = self.status().await;
        if status.available {
            return Ok(instances);
        }
        if self.app.cancellation_token().is_cancelled() {
            return Err(say("go.runtime.lock.closing", &[]));
        }
        // This engine does not tell apart a Docker that is not installed yet.
        let gap = match status.reason.as_str() {
            "" | "not-installed" => "go.app.dockerGap.notInstalled",
            _ => "go.app.dockerGap.notReady",
        };
        let args = [("os", std::env::consts::OS), ("name", &service.name)];
        let gap = say(gap, &args);
        Err(say("go.app.dockerGap.refused", &[("gap", &gap)]))
    }

    /// Nothing is available any more when the app closes.
    async fn status(&self) -> RuntimeStatus {
        let runtime = &self.app.engines().runtime;
        let cancel = self.app.cancellation_token();
        let status = runtime.status(cancel.clone());
        let status = cancel.run_until_cancelled(status).await;
        status.unwrap_or_default()
    }

    fn explicit_saves(&self, slug: &str) -> Result<u64, String> {
        let saves = self.app.lock_explicit_credential_saves()?;
        Ok(saves.get(slug).copied().unwrap_or(0))
    }
}

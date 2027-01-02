//! A deploy that the user asks for in the window, with everything around it: the logins, the
//! refusals before anything is touched, the device at its provider, and the first balance
//! (Go `deployVia`, app.go).

use crate::ip_checks::line_to_judge;
use cashpilot_desktop_app::i18n::{join, say};
use cashpilot_desktop_app::{DeploymentRecord, DesktopApp, RuntimeStatus, WalletReport};
use cashpilot_desktop_earnings::{EarningsApp, scrub_credentials};
use cashpilot_desktop_fleet::hub::FleetRateLimiter;
use cashpilot_desktop_native::native::NATIVE_RUNTIME_KIND;
use cashpilot_desktop_services::preflight::PreflightReport;
use cashpilot_desktop_services::{
    DeployFailure, DeployOptions, Deployed, Logins, Reached, ServiceManager, ServiceRecord,
    UsedLogins, deploy_rules, is_custom_slug, lifecycle,
};
use cashpilot_docker_engine::api::on_heap;
use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

mod choices;
mod form;
mod wallet;

pub use cashpilot_desktop_fence::consent::Consents;
pub use form::{CopyLimit, copy_limit};
use wallet::GENERATE;
pub use wallet::{NewWallet, WalletChoice, WalletDeploy, WalletOutcome};

use crate::fleet::Fleet;
use crate::native::{Asked, Native, Target, Wanted};
pub use cashpilot_desktop_native::firewall::AdminStep;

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
    /// The firewall change or restored volume the user agreed to.
    pub approval: Option<AdminStep>,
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

pub struct Deploys {
    app: Arc<DesktopApp>,
    services: Arc<ServiceManager>,
    earnings: Arc<EarningsApp>,
    fleet: Arc<Fleet>,
    native: Arc<Native>,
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
        native: Arc<Native>,
    ) -> Self {
        Self {
            app,
            services,
            earnings,
            fleet,
            native,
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
        let service = self.service(slug)?;
        let in_docker = !self.native.takes(&service, None).await?;
        let report = self
            .services
            .preflight_service(slug, &arch, line, in_docker);
        report.await
    }

    /// The change that a deploy asks the user about before it begins.
    pub async fn admin_step(&self, slug: &str) -> Result<AdminStep, String> {
        self.services.reload_custom_overlay()?;
        let service = self.service(slug)?;
        match self.native.target(&service, None).await? {
            Target::Program => self.native.admin_step(&service),
            Target::Offline => Ok(Native::offline_step(&self.native.admin_step(&service)?)),
            Target::Docker => Ok(AdminStep::default()),
            Target::Restored(step) => Ok(step),
        }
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

    fn run(
        &self,
        slug: &str,
        typed: &Values,
        choice: Choice,
    ) -> Pin<Box<impl Future<Output = Result<Deployed, Failed>>>> {
        on_heap(|| self.run_now(slug, typed, choice))
    }

    async fn run_now(
        &self,
        slug: &str,
        typed: &Values,
        mut choice: Choice,
    ) -> Result<Deployed, Failed> {
        let _work = self.app.running().begin()?;
        self.services.reload_custom_overlay()?;
        let asked = self
            .native
            .asked(&self.service(slug)?, choice.image.clone());
        // Before it waits for another deploy: a save that the user makes meanwhile is newer.
        let saves = self.explicit_saves(slug)?;
        let turn = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(turns.entry(slug.to_owned()).or_default())
        };
        let Some(_turn) = asked.cancel.run_until_cancelled(turn.lock()).await else {
            return Err(asked.ended().unwrap_or_default().into());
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
        let target = self
            .native
            .target(&service, choice.image.as_deref())
            .await
            .inspect_err(|e| self.app.emit_error("deploy", e))?;
        let offline_approval = choice
            .approval
            .as_ref()
            .is_some_and(|s| s.kind == "mystnodes-offline");
        if matches!(target, Target::Offline) != offline_approval {
            return Err(say("go.runtime.mystnodes.conflict", &[]).into());
        }
        let restored_volume = match &target {
            Target::Restored(step) if step.approved_by(choice.approval.as_ref()) => {
                // The exact catalog pin is a request for the ordinary fenced deploy.
                // Every other override still goes through the existing refusal.
                if choice.image.as_ref() == Some(&service.docker.image) {
                    choice.image = None;
                }
                Some(step.volume_id.clone())
            }
            Target::Restored(_) => return Err(say("go.runtime.mystnodes.conflict", &[]).into()),
            _ if choice
                .approval
                .as_ref()
                .is_some_and(|s| s.kind == "mystnodes-volume") =>
            {
                return Err(say("go.runtime.mystnodes.conflict", &[]).into());
            }
            _ => None,
        };
        let program = matches!(target, Target::Program | Target::Offline);
        let checked = self.refuse(&service, &creds, &choice, program).await;
        let instances = checked.inspect_err(|e| self.app.emit_error("deploy", e))?;
        if program {
            let done = self.run_program(&service, creds, typed, choice.approval, saves, &asked);
            return self.after(slug, done.await?).await;
        }

        let (wallet_mode, wallet_phrase) = choice.wallet.into_parts();
        // Any other service has no wallet to lose.
        let new_wallet = deploy_rules::seed_file_hint(&service)
            .filter(|_| wallet_mode == GENERATE)
            .map(|hint| hint.path);
        let opts = DeployOptions {
            image: choice.image,
            restored_volume,
            instances,
            leave_route: choice.leave_route,
            saves_seen: Some(saves),
            ended: Some(asked.cancel.clone()),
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
        let done = match on_heap(|| self.services.deploy(slug, values, opts)).await {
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
        self.after(slug, done).await
    }

    /// Run `service` without Docker.
    async fn run_program(
        &self,
        service: &ServiceRecord,
        creds: Values,
        typed: &Values,
        approval: Option<AdminStep>,
        saves: u64,
        asked: &Asked,
    ) -> Result<Deployed, String> {
        // An empty field is the default of the program, as with the ports of a container.
        let mut env = creds.clone();
        env.retain(|_, value| !value.trim().is_empty());
        let wanted = Wanted {
            service,
            env,
            approval,
            asked,
        };
        let done = self.native.deploy(wanted).await.map_err(|e| {
            let e = scrub_credentials(&e, &creds);
            // The user ended it: whoever waits for the deploy reads that, and nobody else.
            if asked.ended().as_ref() != Some(&e) {
                self.app.emit_error("deploy", &e);
            }
            self.app.emit_changed();
            e
        });
        let record = done?;
        let nothing = Values::new();
        let values = if typed.is_empty() { &nothing } else { &creds };
        let logins = self.services.save_deployed_logins(service, values, saves);
        if let Logins::NotSaved(why) = &logins {
            self.app.emit_error("credentials", why);
        }
        Ok(Deployed {
            record,
            logins,
            volumes_left: Vec::new(),
            wallet: None,
            used: UsedLogins(creds),
        })
    }

    /// What follows a deploy that runs.
    async fn after(&self, slug: &str, done: Deployed) -> Result<Deployed, Failed> {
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
        program: bool,
    ) -> Result<Option<u32>, String> {
        let before = lifecycle::get_deployment(&self.app, &service.slug)?;
        let instances = form::check(service, creds, choice, before.as_ref())
            .map_err(|e| scrub_credentials(&e, creds))?;
        if program {
            let name = ("name", service.name.as_str());
            if choice
                .image
                .as_deref()
                .is_some_and(|i| !i.trim().is_empty())
            {
                return Err(say("go.runtime.native.noContainer", &[name]));
            }
            if instances.is_some_and(|n| n > 1) {
                let runtime = ("runtime", NATIVE_RUNTIME_KIND);
                return Err(say("go.services.onceOnRuntime", &[name, runtime]));
            }
            return Ok(instances);
        }
        let status = self.status().await;
        if status.available {
            return Ok(instances);
        }
        if self.app.cancellation_token().is_cancelled() {
            return Err(say("go.runtime.lock.closing", &[]));
        }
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
        let cancel = self.app.cancellation_token();
        let status = cancel.run_until_cancelled(self.app.runtime_status()).await;
        status.unwrap_or_default()
    }

    fn explicit_saves(&self, slug: &str) -> Result<u64, String> {
        let saves = self.app.lock_explicit_credential_saves()?;
        Ok(saves.get(slug).copied().unwrap_or(0))
    }
}

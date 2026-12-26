//! A service that keeps its wallet in a file: a deploy with the choice of the user, and the words
//! of the wallet for its owner (Go `wallet_app.go`). Who has the words has the money, so no answer
//! but the one to the owner's own question holds them.

use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{DeploymentRecord, WalletReport, WalletWords};
use cashpilot_desktop_fleet::hub::FleetRateLimiter;
use cashpilot_desktop_services::lifecycle::record_runtime_event;
use cashpilot_desktop_services::{Deployed, deploy_rules};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::{Choice, Deploys, Failed, Values};

pub(super) const GENERATE: &str = "generate";
/// Go `walletRevealLimit` and `walletRevealWindow`. A refused question counts too.
const REVEALS: usize = 3;
const REVEAL_MINUTES: u64 = 10;

/// Whether a failed deploy says that the wallet it made is still in its file: the engine could not
/// take it back out. `docker-engine` (`wallet_stays`) has only this text for it.
pub(super) fn stays(why: &str, file: &str) -> bool {
    why.contains(&format!("The new wallet stays in {file}"))
}

pub(super) fn reveals() -> FleetRateLimiter {
    FleetRateLimiter::new(REVEALS, Duration::from_secs(REVEAL_MINUTES * 60))
}

/// Which wallet the service gets: `keep` (also when empty), `import` with its words, or `generate`.
#[derive(Clone, Default, Deserialize)]
pub struct WalletChoice {
    mode: String,
    #[serde(default)]
    phrase: String,
}

impl WalletChoice {
    pub fn new(mode: &str, phrase: String) -> Self {
        let mode = mode.to_owned();
        Self { mode, phrase }
    }

    pub(super) fn into_parts(self) -> (String, String) {
        (self.mode, self.phrase)
    }
}

impl fmt::Debug for WalletChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WalletChoice({:?}, <redacted>)", self.mode)
    }
}

/// Whether the user has to write down the words of a wallet that nobody has seen yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NewWallet {
    No,
    Made,
    /// Nobody knows. The question for the words tells it.
    Unknown,
}

/// Go `WalletOutcome`, with a sign for a new wallet in the place of its words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletOutcome {
    pub created: bool,
    pub migrated: bool,
    pub address: String,
    pub new_wallet: NewWallet,
}

/// Go `WalletDeployResult`. A deploy can fail and still leave a new wallet with money to come, or
/// the one of the user in the place of a new one. So that failure is part of the answer, next to the
/// wallet. Go loses the words there.
#[derive(Debug, Clone, Serialize)]
pub struct WalletDeploy {
    pub deployment: Option<DeploymentRecord>,
    pub wallet: Option<WalletOutcome>,
    /// Empty when everything worked.
    pub error: String,
}

fn outcome(report: WalletReport) -> WalletOutcome {
    WalletOutcome {
        created: report.created,
        migrated: report.migrated,
        address: report.address,
        new_wallet: if report.generated {
            NewWallet::Made
        } else {
            NewWallet::No
        },
    }
}

fn answer(done: Result<Deployed, Failed>) -> Result<WalletDeploy, String> {
    let failed = match done {
        Ok(done) => {
            return Ok(WalletDeploy {
                deployment: Some(done.record),
                wallet: done.wallet.map(outcome),
                error: String::new(),
            });
        }
        Err(failed) => failed,
    };
    let mut wallet = outcome(failed.wallet.unwrap_or_default());
    if failed.new_wallet && wallet.new_wallet == NewWallet::No {
        wallet.new_wallet = NewWallet::Unknown;
    }
    if wallet.new_wallet == NewWallet::No && !wallet.created {
        return Err(failed.why);
    }
    Ok(WalletDeploy {
        deployment: None,
        wallet: Some(wallet),
        error: failed.why,
    })
}

impl Deploys {
    /// [`Self::deploy`] for a service that keeps its wallet in a file (Go `DeployServiceWallet`).
    pub async fn deploy_wallet(
        &self,
        slug: &str,
        typed: &Values,
        choice: Choice,
    ) -> Result<WalletDeploy, String> {
        answer(self.run(slug, typed, choice).await)
    }

    /// Whether the words of `slug` can be read without its name from now on, by what its deploy did
    /// with the wallet. The deploy can have failed after that. `maybe_new`: nobody can tell.
    pub(super) fn settle_words(&self, slug: &str, did: Option<&WalletReport>, maybe_new: bool) {
        if maybe_new || did.is_some_and(|w| w.generated) {
            self.unwritten().insert(slug.to_owned());
        } else if did.is_some_and(|w| w.created) {
            // It is another wallet, which the owner has the words of.
            self.unwritten().remove(slug);
        }
    }

    /// The owner wrote the words of the new wallet down, or does not want to.
    pub fn words_written(&self, slug: &str) {
        self.unwritten().remove(slug);
    }

    fn unwritten(&self) -> MutexGuard<'_, BTreeSet<String>> {
        let unwritten = self.unwritten.lock();
        unwritten.unwrap_or_else(PoisonError::into_inner)
    }

    /// The words of the wallet, for its owner to write down (Go `RevealWalletSeed`). They type the
    /// name of the service first, and may try three times in ten minutes. This stops a slip and a
    /// glance at the screen, not someone who has this account of the computer.
    ///
    /// A wallet that this app just made is different: nobody has its words yet, and money can go
    /// to it. Go gives them with the answer of the deploy. Here the page asks without a name, as
    /// often as it needs to, until [`Self::words_written`].
    pub async fn reveal_wallet(&self, slug: &str, typed: &str) -> Result<WalletWords, String> {
        let service = self.service(slug)?;
        if deploy_rules::seed_file_hint(&service).is_none() {
            return Err(say("go.app.wallet.noSeed", &[("name", &service.name)]));
        }
        let note = |event: &str, detail: &str| record_runtime_event(&self.app, slug, event, detail);
        let first_look = typed.is_empty() && self.unwritten().contains(slug);
        if !first_look && !self.reveals.allow(slug, Instant::now()) {
            note("wallet_reveal_refused", "too many tries");
            let (times, minutes) = (REVEALS.to_string(), REVEAL_MINUTES.to_string());
            let args = [("times", times.as_str()), ("minutes", &minutes)];
            return Err(say("go.app.wallet.tooMany", &args));
        }
        let typed = typed.trim().to_lowercase();
        if !first_look && typed != service.name.to_lowercase() && typed != slug.to_lowercase() {
            note("wallet_reveal_refused", "the typed name did not match");
            return Err(say("go.app.wallet.revealName", &[]));
        }
        let words = self.services.read_wallet_words(slug).await;
        match &words {
            Ok(_) => note(
                "wallet_revealed",
                "the wallet seed phrase was shown in the window",
            ),
            Err(e) => note("wallet_reveal_error", e),
        }
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_desktop_services::{Logins, UsedLogins};

    fn report(generated: bool) -> Option<WalletReport> {
        Some(WalletReport {
            created: true,
            generated,
            address: "public".to_owned(),
            ..WalletReport::default()
        })
    }

    fn done(wallet: Option<WalletReport>) -> Result<Deployed, Failed> {
        Ok(Deployed {
            record: DeploymentRecord::default(),
            logins: Logins::Saved,
            volumes_left: vec![],
            wallet,
            used: UsedLogins::default(),
        })
    }

    fn failed(wallet: Option<WalletReport>, new_wallet: bool) -> Result<Deployed, Failed> {
        Err(Failed {
            why: "no".to_owned(),
            wallet,
            new_wallet,
        })
    }

    /// The step to write the words down comes for each new wallet, also after a deploy that
    /// failed, and never for one that the user has already.
    #[test]
    fn a_new_wallet_always_shows_and_an_old_one_never_does() {
        let shown = |done| answer(done).unwrap().wallet.map(|w| w.new_wallet);
        assert_eq!(shown(done(report(true))), Some(NewWallet::Made));
        assert_eq!(shown(done(report(false))), Some(NewWallet::No));
        assert_eq!(shown(done(None)), None);
        assert_eq!(shown(failed(report(true), false)), Some(NewWallet::Made));
        assert_eq!(shown(failed(None, true)), Some(NewWallet::Unknown));
        assert_eq!(answer(failed(None, false)).unwrap_err(), "no");
        // The page forgets the new one that was there before.
        let brought = answer(failed(report(false), false)).unwrap();
        assert_eq!(brought.error, "no");
        assert_eq!(brought.wallet.unwrap().new_wallet, NewWallet::No);
        let failed = answer(failed(report(true), false)).unwrap();
        assert_eq!(failed.error, "no");
        assert_eq!(
            serde_json::to_value(failed.wallet).unwrap(),
            serde_json::json!({
                "created": true, "migrated": false, "address": "public", "newWallet": "made"
            })
        );
    }

    #[test]
    fn a_pasted_phrase_is_not_printed() {
        let choice = WalletChoice::new("import", "a b c".to_owned());
        let printed = format!(
            "{:?}",
            Choice {
                wallet: choice,
                ..Choice::default()
            }
        );
        assert!(printed.contains("import") && !printed.contains("a b c"));
    }
}

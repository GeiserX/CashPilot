//! The manager's and the window's side of a wallet seed kept in a file: Go
//! `internal/services/wallet.go` and `wallet_app.go` (bindings S09
//! `DeployServiceWallet` and S10 `RevealWalletSeed`).
//!
//! The phrase reaches the window twice at most: once when a new wallet is made, and
//! each time the owner asks to reveal it. Neither is stored, logged or put in history.

use crate::i18n::{Arg, t, ts};
use crate::seedfile::{self, SeedClient, SeedError, SeedService, WalletRequest, WalletResult};
use crate::siaseed;
use cashpilot_desktop_app::ERR_STILL_STARTING;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The store calls the wallet steps make (Go `store.Store`).
pub trait WalletStore: Send + Sync {
    fn get_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String>;
    fn set_wallet_address(&self, slug: &str, address: &str) -> Result<(), String>;
    fn record_event(&self, slug: &str, event: &str, detail: &str);
    /// Go `ScrubCredential`: (changed, busy).
    fn scrub_credential(&self, slug: &str, key: &str) -> Result<(bool, bool), String>;
}

/// Go `seedKey` (services/wallet.go:27-32).
pub fn seed_key(svc: &SeedService) -> String {
    svc.seed_var().map(|v| v.key.clone()).unwrap_or_default()
}

/// Go `Manager.HasSeedFile` (services/wallet.go:35-38).
pub fn has_seed_file(svc: Option<&SeedService>) -> bool {
    svc.is_some_and(|s| !seed_key(s).is_empty())
}

/// Go `Manager.CredentialsToSave` (services/wallet.go:44-54): values without a typed
/// seed, and the legacy seed key ("" when the service has no seed file).
pub fn credentials_to_save(
    svc: Option<&SeedService>,
    values: &BTreeMap<String, String>,
) -> (BTreeMap<String, String>, String) {
    let Some(svc) = svc else {
        return (values.clone(), String::new());
    };
    let key = seed_key(svc);
    if key.is_empty() {
        return (values.clone(), String::new());
    }
    (seedfile::strip_seed_vars(svc, values), key)
}

/// Go `Manager.walletFor` (services/wallet.go:67-91): the request a deploy hands the
/// runtime, with the seed Desktop stored before the file existed.
pub fn wallet_for(
    store: &dyn WalletStore,
    svc: &SeedService,
    slug: &str,
    credentials: &BTreeMap<String, String>,
    asked: Option<&WalletRequest>,
) -> Result<(Option<WalletRequest>, BTreeMap<String, String>), SeedError> {
    let key = seed_key(svc);
    if key.is_empty() {
        return Ok((None, credentials.clone()));
    }
    let mut req = WalletRequest {
        mode: seedfile::WALLET_KEEP.to_owned(),
        ..Default::default()
    };
    if let Some(asked) = asked {
        req.mode = asked.mode.clone();
        req.phrase = asked.phrase.clone();
        if req.mode.is_empty() {
            req.mode = seedfile::WALLET_KEEP.to_owned();
        }
    }
    req.stored = credentials.get(&key).cloned().unwrap_or_default();
    if req.stored.is_empty()
        && let Ok(stored) = store.get_credentials(slug)
    {
        req.stored = stored.get(&key).cloned().unwrap_or_default();
    }
    seedfile::check_wallet_request(svc, Some(&req))?;
    Ok((Some(req), seedfile::strip_seed_vars(svc, credentials)))
}

/// Go `Manager.afterWallet` (services/wallet.go:96-112).
pub fn after_wallet(
    store: &dyn WalletStore,
    slug: &str,
    svc: &SeedService,
    result: Option<&WalletResult>,
) {
    let Some(result) = result else {
        return;
    };
    if let Err(e) = store.set_wallet_address(slug, &result.address) {
        store.record_event(
            slug,
            "wallet_error",
            &format!("the wallet address could not be recorded: {e}"),
        );
    }
    forget_stored_seed(store, slug, svc, &result.address);
    if result.migrated {
        store.record_event(
            slug,
            "wallet_moved",
            "the wallet seed phrase moved out of the app and the container's settings into the node's data volume",
        );
    } else if result.created && !result.phrase.is_empty() {
        store.record_event(
            slug,
            "wallet_created",
            "a new wallet was created in the node's data volume",
        );
    } else if result.created {
        store.record_event(
            slug,
            "wallet_imported",
            "the pasted wallet seed phrase was written into the node's data volume",
        );
    }
}

/// Go `Manager.forgetStoredSeed` (services/wallet.go:119-144).
pub fn forget_stored_seed(store: &dyn WalletStore, slug: &str, svc: &SeedService, address: &str) {
    let key = seed_key(svc);
    let Ok(stored) = store.get_credentials(slug) else {
        return;
    };
    if key.is_empty() {
        return;
    }
    let Some(value) = stored.get(&key) else {
        return;
    };
    let words = svc
        .seed_var()
        .map_or(0, |v| usize::try_from(v.spec.words).unwrap_or(0));
    if siaseed::problem(value, words).is_empty() {
        let same = siaseed::address(value);
        if same
            .as_ref()
            .map_or(true, |s| address.is_empty() || s != address)
        {
            store.record_event(
                slug,
                "wallet_stored_differs",
                "the app still holds an older wallet seed phrase that is not the wallet in the node's data volume, so it was kept",
            );
            return;
        }
    }
    match store.scrub_credential(slug, &key) {
        Err(e) => store.record_event(
            slug,
            "wallet_error",
            &format!("the old stored copy of the wallet seed phrase could not be deleted: {e}"),
        ),
        Ok((_, true)) => store.record_event(
            slug,
            "wallet_error",
            "the old stored copy of the wallet seed phrase was deleted, but the database log was busy, so an older copy may stay in it until the next checkpoint",
        ),
        Ok(_) => {}
    }
}

/// Go `Manager.RevealWalletSeed` (services/wallet.go:148-161). `reader` is `None`
/// when the slug's runtime cannot read a seed file (Go: not a `runtime.SeedReader`).
pub async fn manager_reveal_wallet_seed(
    svc: Option<&SeedService>,
    slug: &str,
    reader: Option<&dyn SeedClient>,
) -> Result<String, SeedError> {
    let Some(svc) = svc else {
        return Err(SeedError::Text(ts(
            "go.services.unknownService",
            &[("slug", slug)],
        )));
    };
    if seed_key(svc).is_empty() {
        return Err(SeedError::Text(ts(
            "go.services.wallet.noSeed",
            &[("name", &svc.name)],
        )));
    }
    let Some(reader) = reader else {
        return Err(SeedError::Text(format!(
            "this runtime cannot read {}'s wallet file",
            svc.name
        )));
    };
    seedfile::read_wallet_seed(reader, slug, svc).await
}

/// Go `WalletChoice` (wallet_app.go:22-25).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletChoice {
    pub mode: String,
    pub phrase: String,
}

/// Go `WalletOutcome` (wallet_app.go:30-35).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletOutcome {
    pub created: bool,
    pub migrated: bool,
    pub address: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phrase: String,
}

/// Go `WalletDeployResult` (wallet_app.go:38-42).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WalletDeployResult<D> {
    pub deployment: D,
    pub wallet: Option<WalletOutcome>,
}

/// Go `DeployServiceWallet` (wallet_app.go:46-60). `deploy` is Go's
/// `a.deployService(slug, values, DeployOptions{Image, Instances, Wallet}, true)`.
pub async fn deploy_service_wallet<D, F, Fut>(
    choice: WalletChoice,
    deploy: F,
) -> Result<WalletDeployResult<D>, String>
where
    F: FnOnce(WalletRequest) -> Fut,
    Fut: std::future::Future<Output = Result<(D, Option<WalletResult>), String>>,
{
    let request = WalletRequest {
        mode: choice.mode,
        phrase: choice.phrase,
        stored: String::new(),
    };
    let (deployment, wallet) = deploy(request).await?;
    Ok(WalletDeployResult {
        deployment,
        wallet: wallet.map(|w| WalletOutcome {
            created: w.created,
            migrated: w.migrated,
            address: w.address,
            phrase: w.phrase,
        }),
    })
}

/// Go: wallet_app.go:64-67.
pub const WALLET_REVEAL_LIMIT: usize = 3;
pub const WALLET_REVEAL_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Go `fleetRateLimiter` (fleet_server.go:118-161): hits per key in a window. A call
/// the limiter itself refuses (the window is already full) adds no hit; every call it
/// allows is one. The reveal calls it before it checks the typed name, so every try,
/// a wrong name included, counts toward the limit (Go wallet_app.go:60-67, :108-117).
pub struct RateLimiter {
    hits: Mutex<HashMap<String, Vec<Instant>>>,
    limit: usize,
    window: Duration,
}

impl RateLimiter {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            hits: Mutex::new(HashMap::new()),
            limit,
            window,
        }
    }

    /// Go `allow`.
    pub fn allow(&self, key: &str, now: Instant) -> bool {
        let mut hits = self.hits.lock().unwrap_or_else(|p| p.into_inner());
        let cutoff = now.checked_sub(self.window);
        let live = |t: &Instant| cutoff.is_none_or(|c| *t > c);
        if hits.len() > 1024 {
            hits.retain(|_, ts| {
                ts.retain(live);
                !ts.is_empty()
            });
        }
        let kept: Vec<Instant> = hits
            .get(key)
            .map(|ts| ts.iter().copied().filter(live).collect())
            .unwrap_or_default();
        if kept.len() >= self.limit {
            hits.insert(key.to_owned(), kept);
            return false;
        }
        let mut kept = kept;
        kept.push(now);
        hits.insert(key.to_owned(), kept);
        true
    }
}

/// The App's side of a reveal (Go `App.RevealWalletSeed`, wallet_app.go:79-106).
pub struct WalletReveal<'a> {
    /// Go `a.ready()`: `Err` with the start error, or [`ERR_STILL_STARTING`].
    pub ready: Result<(), String>,
    pub svc: Option<&'a SeedService>,
    pub store: &'a dyn WalletStore,
    pub reader: Option<&'a dyn SeedClient>,
    pub limiter: &'a RateLimiter,
}

/// A still-starting app (Go `errStillStarting`).
pub fn still_starting() -> Result<(), String> {
    Err(ERR_STILL_STARTING.to_owned())
}

/// Go `App.RevealWalletSeed` (wallet_app.go:79-106).
pub async fn reveal_wallet_seed(
    app: &WalletReveal<'_>,
    slug: &str,
    typed_name: &str,
    now: Instant,
) -> Result<String, String> {
    app.ready.clone()?;
    let Some(svc) = app.svc else {
        return Err(ts("go.app.unknownService", &[("slug", slug)]));
    };
    if !has_seed_file(Some(svc)) {
        return Err(ts("go.app.wallet.noSeed", &[("name", &svc.name)]));
    }
    if !app.limiter.allow(slug, now) {
        app.store
            .record_event(slug, "wallet_reveal_refused", "too many tries");
        return Err(t(
            "go.app.wallet.tooMany",
            &[
                ("times", Arg::N(WALLET_REVEAL_LIMIT as i64)),
                (
                    "minutes",
                    Arg::N((WALLET_REVEAL_WINDOW.as_secs() / 60) as i64),
                ),
            ],
        ));
    }
    let typed = typed_name.trim();
    if !eq_fold(typed, &svc.name) && !eq_fold(typed, slug) {
        app.store.record_event(
            slug,
            "wallet_reveal_refused",
            "the typed name did not match",
        );
        return Err(t("go.app.wallet.revealName", &[]));
    }
    match manager_reveal_wallet_seed(Some(svc), slug, app.reader).await {
        Ok(phrase) => {
            app.store.record_event(
                slug,
                "wallet_revealed",
                "the wallet seed phrase was shown in the window",
            );
            Ok(phrase)
        }
        Err(e) => {
            app.store
                .record_event(slug, "wallet_reveal_error", &e.to_string());
            Err(e.to_string())
        }
    }
}

/// Go `strings.EqualFold` (Unicode simple folding; lower-casing both is the same for
/// the names the catalog carries).
fn eq_fold(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

#[cfg(any(test, feature = "fakes"))]
pub mod fake {
    use super::*;

    /// Records every store call; `events` are Go's `runtime_events` rows (slug, event, detail).
    #[derive(Default)]
    pub struct FakeWalletStore {
        pub credentials: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
        pub addresses: Mutex<BTreeMap<String, String>>,
        pub events: Mutex<Vec<(String, String, String)>>,
        pub scrub_result: Mutex<Option<Result<(bool, bool), String>>>,
    }

    impl WalletStore for FakeWalletStore {
        fn get_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
            Ok(self
                .credentials
                .lock()
                .unwrap()
                .get(slug)
                .cloned()
                .unwrap_or_default())
        }
        fn set_wallet_address(&self, slug: &str, address: &str) -> Result<(), String> {
            self.addresses
                .lock()
                .unwrap()
                .insert(slug.into(), address.into());
            Ok(())
        }
        fn record_event(&self, slug: &str, event: &str, detail: &str) {
            self.events
                .lock()
                .unwrap()
                .push((slug.into(), event.into(), detail.into()));
        }
        fn scrub_credential(&self, slug: &str, key: &str) -> Result<(bool, bool), String> {
            if let Some(r) = self.scrub_result.lock().unwrap().clone() {
                return r;
            }
            let mut creds = self.credentials.lock().unwrap();
            let changed = creds.get_mut(slug).is_some_and(|c| c.remove(key).is_some());
            Ok((changed, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeWalletStore;
    use super::*;
    use crate::seedfile::fake::FakeSeedDaemon;
    use crate::seedfile::{CreateOptions, HelperHostConfig, Mount, SeedFileSpec, SeedVar};

    // The BIP-39 test vectors, built from the word list at run time.
    static PHRASE_A: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| crate::siaseed::phrase_of(&crate::siaseed::MIXED));
    static PHRASE_B: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| crate::siaseed::phrase_of(&crate::siaseed::ALL_FIRST));

    fn svc() -> SeedService {
        SeedService {
            name: "Sia (hostd)".into(),
            slug: "sia-hostd".into(),
            payout_chain: "sia".into(),
            volumes: vec!["sia-hostd-data:/data".into()],
            seed_vars: vec![SeedVar {
                key: "HOSTD_WALLET_SEED".into(),
                secret: true,
                spec: SeedFileSpec {
                    path: "/data/hostd.yml".into(),
                    key: "recoveryPhrase".into(),
                    words: 12,
                    generate: vec!["seed".into()],
                    phrase_pattern: r"(?m)^Recovery Phrase: ([a-z]+(?: [a-z]+){11})$".into(),
                    address_pattern: r"(?m)^Address ([0-9a-f]{76})$".into(),
                },
            }],
        }
    }

    fn events(s: &FakeWalletStore) -> Vec<(String, String)> {
        s.events
            .lock()
            .unwrap()
            .iter()
            .map(|(_, e, d)| (e.clone(), d.clone()))
            .collect()
    }

    // Go wallet.go:96-112 with forgetStoredSeed: the DB rows a move leaves.
    #[test]
    fn after_wallet_records_and_forgets_the_same_stored_seed() {
        let store = FakeWalletStore::default();
        store.credentials.lock().unwrap().insert(
            "sia-hostd".into(),
            [
                ("HOSTD_WALLET_SEED".to_owned(), PHRASE_A.to_string()),
                ("X".to_owned(), "1".to_owned()),
            ]
            .into(),
        );
        let result = WalletResult {
            created: true,
            migrated: true,
            address: siaseed::address(PHRASE_A.as_str()).unwrap(),
            ..Default::default()
        };
        after_wallet(&store, "sia-hostd", &svc(), Some(&result));
        assert_eq!(store.addresses.lock().unwrap()["sia-hostd"], result.address);
        assert_eq!(
            store.credentials.lock().unwrap()["sia-hostd"]
                .keys()
                .collect::<Vec<_>>(),
            ["X"],
            "the stored seed is scrubbed"
        );
        assert_eq!(
            events(&store),
            [(
                "wallet_moved".to_owned(),
                "the wallet seed phrase moved out of the app and the container's settings into the node's data volume".to_owned()
            )]
        );
    }

    #[test]
    fn a_different_stored_wallet_is_kept() {
        let store = FakeWalletStore::default();
        store.credentials.lock().unwrap().insert(
            "sia-hostd".into(),
            [("HOSTD_WALLET_SEED".to_owned(), PHRASE_B.to_string())].into(),
        );
        let result = WalletResult {
            created: true,
            phrase: PHRASE_A.as_str().into(),
            address: siaseed::address(PHRASE_A.as_str()).unwrap(),
            ..Default::default()
        };
        after_wallet(&store, "sia-hostd", &svc(), Some(&result));
        assert!(store.credentials.lock().unwrap()["sia-hostd"].contains_key("HOSTD_WALLET_SEED"));
        assert_eq!(
            events(&store)
                .iter()
                .map(|e| e.0.as_str())
                .collect::<Vec<_>>(),
            ["wallet_stored_differs", "wallet_created"]
        );
        let store = FakeWalletStore::default();
        store.credentials.lock().unwrap().insert(
            "sia-hostd".into(),
            [("HOSTD_WALLET_SEED".to_owned(), "junk".to_owned())].into(),
        );
        *store.scrub_result.lock().unwrap() = Some(Ok((true, true)));
        after_wallet(
            &store,
            "sia-hostd",
            &svc(),
            Some(&WalletResult {
                created: true,
                ..Default::default()
            }),
        );
        assert_eq!(
            events(&store)
                .iter()
                .map(|e| e.0.as_str())
                .collect::<Vec<_>>(),
            ["wallet_error", "wallet_imported"]
        );
    }

    #[test]
    fn wallet_for_asks_the_store_and_strips_the_seed() {
        let store = FakeWalletStore::default();
        store.credentials.lock().unwrap().insert(
            "sia-hostd".into(),
            [("HOSTD_WALLET_SEED".to_owned(), PHRASE_A.to_string())].into(),
        );
        let creds: BTreeMap<String, String> =
            [("HOSTD_API_PASSWORD".to_owned(), "x".to_owned())].into();
        let (req, rest) = wallet_for(&store, &svc(), "sia-hostd", &creds, None).unwrap();
        assert_eq!(
            req.unwrap(),
            WalletRequest {
                mode: "keep".into(),
                phrase: String::new(),
                stored: PHRASE_A.as_str().into()
            }
        );
        assert_eq!(rest, creds);
        let asked = WalletRequest {
            mode: "bogus".into(),
            ..Default::default()
        };
        assert_eq!(
            wallet_for(&store, &svc(), "sia-hostd", &creds, Some(&asked))
                .unwrap_err()
                .code(),
            Some("wallet_mode")
        );
        let (none, same) = wallet_for(&store, &SeedService::default(), "x", &creds, None).unwrap();
        assert!(none.is_none());
        assert_eq!(same, creds);
        let (kept, key) = credentials_to_save(
            Some(&svc()),
            &[("HOSTD_WALLET_SEED".to_owned(), "x".to_owned())].into(),
        );
        assert!(kept.is_empty());
        assert_eq!(key, "HOSTD_WALLET_SEED");
    }

    // Go wallet_app.go:46-60: the JSON the window gets.
    #[tokio::test]
    async fn deploy_service_wallet_answers_go_json() {
        let got = deploy_service_wallet(
            WalletChoice {
                mode: "generate".into(),
                phrase: String::new(),
            },
            |req| async move {
                assert_eq!(req.mode, "generate");
                Ok((
                    serde_json::json!({"slug": "sia-hostd"}),
                    Some(WalletResult {
                        created: true,
                        address: "ab".into(),
                        phrase: PHRASE_B.as_str().into(),
                        ..Default::default()
                    }),
                ))
            },
        )
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::json!({"deployment": {"slug": "sia-hostd"}, "wallet": {"created": true, "migrated": false, "address": "ab", "phrase": PHRASE_B.as_str()}})
        );
        let none = deploy_service_wallet(WalletChoice::default(), |_| async {
            Ok((serde_json::json!({}), None))
        })
        .await
        .unwrap();
        assert_eq!(
            serde_json::to_value(&none).unwrap(),
            serde_json::json!({"deployment": {}, "wallet": null})
        );
        let moved = WalletOutcome {
            created: true,
            migrated: true,
            address: "a".into(),
            phrase: String::new(),
        };
        assert_eq!(
            serde_json::to_value(&moved).unwrap(),
            serde_json::json!({"created": true, "migrated": true, "address": "a"})
        );
    }

    // Go wallet_app.go:79-118: name gate, three tries in ten minutes, history rows.
    #[tokio::test]
    async fn reveal_is_gated_and_counted() {
        let store = FakeWalletStore::default();
        let daemon = FakeSeedDaemon::default();
        let labels: BTreeMap<String, String> = [
            (seedfile::LABEL_MANAGED, "true"),
            (seedfile::LABEL_RUNTIME, seedfile::DESKTOP_RUNTIME),
            (seedfile::LABEL_SERVICE, "sia-hostd"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
        daemon.with(|st| {
            st.files.insert(
                "vol/hostd.yml".into(),
                format!("recoveryPhrase: {}\n", PHRASE_A.as_str()).into_bytes(),
            );
            st.containers.insert(
                "cashpilot-sia-hostd".into(),
                CreateOptions {
                    name: "cashpilot-sia-hostd".into(),
                    labels,
                    host: HelperHostConfig {
                        mounts: vec![Mount {
                            source: "vol".into(),
                            target: "/data".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        });
        let limiter = RateLimiter::new(WALLET_REVEAL_LIMIT, WALLET_REVEAL_WINDOW);
        let s = svc();
        let app = WalletReveal {
            ready: Ok(()),
            svc: Some(&s),
            store: &store,
            reader: Some(&daemon),
            limiter: &limiter,
        };
        let now = Instant::now();
        assert_eq!(
            reveal_wallet_seed(&app, "sia-hostd", "wrong", now)
                .await
                .unwrap_err(),
            "type the service's name exactly as shown to reveal its seed phrase"
        );
        assert_eq!(
            reveal_wallet_seed(&app, "sia-hostd", " sia (HOSTD) ", now)
                .await
                .unwrap(),
            PHRASE_A.as_str()
        );
        assert_eq!(
            reveal_wallet_seed(&app, "sia-hostd", "SIA-HOSTD", now)
                .await
                .unwrap(),
            PHRASE_A.as_str()
        );
        assert_eq!(
            reveal_wallet_seed(&app, "sia-hostd", "Sia (hostd)", now)
                .await
                .unwrap_err(),
            "the seed phrase was asked for 3 times in 10 minutes. Wait a few minutes, then try again"
        );
        assert_eq!(
            reveal_wallet_seed(
                &app,
                "sia-hostd",
                "Sia (hostd)",
                now + WALLET_REVEAL_WINDOW + Duration::from_secs(1)
            )
            .await
            .unwrap(),
            PHRASE_A.as_str()
        );
        assert_eq!(
            events(&store)
                .iter()
                .map(|e| e.0.as_str())
                .collect::<Vec<_>>(),
            [
                "wallet_reveal_refused",
                "wallet_revealed",
                "wallet_revealed",
                "wallet_reveal_refused",
                "wallet_revealed"
            ]
        );
        assert!(
            store
                .events
                .lock()
                .unwrap()
                .iter()
                .all(|(_, _, d)| !d.contains("legal"))
        );
        let starting = WalletReveal {
            ready: still_starting(),
            ..app
        };
        assert_eq!(
            reveal_wallet_seed(&starting, "sia-hostd", "x", now)
                .await
                .unwrap_err(),
            "app is still starting"
        );
        let no_svc = WalletReveal {
            ready: Ok(()),
            svc: None,
            store: &store,
            reader: None,
            limiter: &limiter,
        };
        assert_eq!(
            reveal_wallet_seed(&no_svc, "nope", "x", now)
                .await
                .unwrap_err(),
            "unknown service: nope"
        );
        let plain = SeedService {
            name: "Plain".into(),
            ..Default::default()
        };
        let no_seed = WalletReveal {
            ready: Ok(()),
            svc: Some(&plain),
            store: &store,
            reader: None,
            limiter: &limiter,
        };
        assert_eq!(
            reveal_wallet_seed(&no_seed, "plain", "x", now)
                .await
                .unwrap_err(),
            "Plain keeps no wallet seed"
        );
    }

    #[tokio::test]
    async fn a_runtime_without_a_seed_reader_says_so() {
        let s = svc();
        assert_eq!(
            manager_reveal_wallet_seed(Some(&s), "sia-hostd", None)
                .await
                .unwrap_err()
                .to_string(),
            "this runtime cannot read Sia (hostd)'s wallet file"
        );
    }
}

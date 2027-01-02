//! E03 `CollectService`, E09 the collection scheduler and E10 the post-deploy
//! collect (Go `app.go:2134-2486`), with the saving half of Go's
//! `collectors.Registry.CollectSaved` (`internal/collectors/collectors.go:178-238`).
//!
//! The provider HTTP calls sit behind [`CollectorRegistry`]; everything Go does
//! with their answer (the error row, its kind, the redaction, the USD rate, the
//! account id and the "saved account changed" check) happens here.

use crate::{EarningsApp, fields, payouts, store};
use cashpilot_desktop_app::{BoxFuture, DesktopApp, ERR_SETTINGS_LOCKED};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Go `collectConcurrency`.
pub const COLLECT_CONCURRENCY: usize = 6;
/// Go `collectInterval` default: 60 minutes.
pub const DEFAULT_COLLECT_MINUTES: i32 = 60;
/// Go `retentionDays` default: 400 days.
pub const DEFAULT_RETENTION_DAYS: i32 = 400;
/// Go `config.ModeFollower`.
pub const MODE_FOLLOWER: &str = "follower";
/// Go `errJoinedNoCollect` (`mode.go:30`), English in Go too.
pub const ERR_JOINED_NO_COLLECT: &str = "this computer is joined to your CashPilot Club, which reads the earnings; this computer does not log in to the provider accounts while joined";
/// Go `collectors.ErrBalanceAccountChanged` (`collectors.go:100`).
pub const ERR_BALANCE_ACCOUNT_CHANGED: &str =
    "The saved account settings changed during the balance check. Check the balance again.";
/// Go `collectors.KindUnread`.
pub const KIND_UNREAD: &str = "unread";
/// An error that an earlier version saved because it had no key for the service. This version has it.
pub const KIND_EARLIER_VERSION: &str = "earlier_version";
/// The event the window refreshes earnings on.
pub const EVENT_EARNINGS_CHANGED: &str = "earnings:changed";

/// A provider's answer (Go `collectors.Result`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Collected {
    pub platform: String,
    pub balance: f64,
    pub currency: String,
    pub pool_address_hash: String,
    /// The provider reported only the part currently available for withdrawal.
    pub withdrawable_only: bool,
    /// What the window shows beside the balance (JSON). It is saved with the balance or not
    /// at all, so it is always of the same account.
    pub detail: Option<String>,
}

/// A provider failure: the message and Go's error kind (`""`, `unread`,
/// `auth`, `transient`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderError {
    pub message: String,
    pub kind: String,
}

/// The provider half of Go's `collectorRegistry` (`app.go:207-213`).
pub trait CollectorRegistry: Send + Sync {
    /// Go `Registry.Supports`.
    fn supports(&self, slug: &str) -> bool;
    /// One provider read with the saved settings. Nothing is written.
    fn collect<'a>(
        &'a self,
        slug: &'a str,
        creds: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Collected, ProviderError>>;
}

/// The window's events other than `app:error` and `app:notice`, which B19a's
/// closed `AppEvent` does not carry yet.
pub trait EarningsEvents: Send + Sync {
    fn emit(&self, name: &str, payload: Value);
}

/// Drops every event (headless helper).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopEarningsEvents;

impl EarningsEvents for NoopEarningsEvents {
    fn emit(&self, _name: &str, _payload: Value) {}
}

/// Work Go's `collectAll` runs after the batch and that other lanes own:
/// `sampleHealth` (B19i), `PurgeOldData` and `SweepStaleFleetDevices` (B19e).
pub trait PostCycle: Send + Sync {
    fn after_collect<'a>(&'a self, cancel: CancellationToken) -> BoxFuture<'a, ()>;
}

/// Why a saved collect returned no record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectError {
    /// Go `ErrBalanceAccountChanged`: never surfaced as `app:error`.
    AccountChanged,
    Cancelled,
    Other(String),
}

impl std::fmt::Display for CollectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccountChanged => f.write_str(ERR_BALANCE_ACCOUNT_CHANGED),
            Self::Cancelled => f.write_str("Collection cancelled"),
            Self::Other(e) => f.write_str(e),
        }
    }
}

/// Scheduler, single-flight and post-deploy state (Go `collecting`,
/// `schedMu/schedCancel/schedDone`, `postDeploy*`).
#[derive(Default)]
pub struct SchedulerState {
    collecting: AtomicBool,
    scheduler: Mutex<Scheduler>,
    post_deploy: Mutex<PostDeploy>,
    events: Mutex<Option<Arc<dyn EarningsEvents>>>,
    post_cycle: Mutex<Option<Arc<dyn PostCycle>>>,
}

/// The latest collection loop. An earlier one ends before it starts to collect.
#[derive(Default)]
struct Scheduler {
    stopped: bool,
    latest: Option<Loop>,
}

#[derive(Clone)]
struct Loop {
    cancel: CancellationToken,
    /// Cancelled when the loop is gone.
    gone: CancellationToken,
}

#[derive(Default)]
struct PostDeploy {
    stopped: bool,
    cancel: Option<CancellationToken>,
    tasks: Vec<JoinHandle<()>>,
}

fn url_secret_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)([?&](?:access_token|api_key|password|token|key)=)[^&\s"'<>]+"#)
            .expect("valid regex")
    })
}

/// Go `redactURLSecrets` (`collectors.go:1243-1252`).
pub fn redact_url_secrets(msg: &str) -> String {
    url_secret_re()
        .replace_all(msg, "${1}REDACTED")
        .into_owned()
}

/// Redact saved values and common encodings. Shorter matches damage ordinary text
/// such as status codes when a setting is a single digit.
pub fn scrub_credentials(msg: &str, creds: &BTreeMap<String, String>) -> String {
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    };
    let mut out = redact_url_secrets(msg);
    if out.is_empty() {
        return out;
    }
    let mut needles = Vec::new();
    for value in creds
        .values()
        .map(|v| v.trim())
        .filter(|v| v.chars().count() >= 3)
    {
        needles.extend([
            value.to_owned(),
            pct_encode(value),
            STANDARD.encode(value),
            URL_SAFE_NO_PAD.encode(value),
            // As a quoted text shows it.
            serde_json::Value::from(value)
                .to_string()
                .trim_matches('"')
                .to_owned(),
        ]);
    }
    needles.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    needles.dedup();
    for needle in needles {
        let Ok(re) = regex::RegexBuilder::new(&regex::escape(&needle))
            .case_insensitive(true)
            .build()
        else {
            return "REDACTED".into();
        };
        out = re.replace_all(&out, "REDACTED").into_owned();
    }
    out
}

fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Go `accountFields` (`internal/collectors/account.go:40-56`).
fn account_fields(slug: &str) -> &'static [&'static str] {
    match slug {
        "bitping" => &["BITPING_EMAIL", "email"],
        "bytelixir" => &["BYTELIXIR_SESSION", "bytelixir_session", "session_cookie"],
        "earnapp" => &["EARNAPP_OAUTH_TOKEN", "oauth_token"],
        "honeygain" => &["HONEYGAIN_EMAIL"],
        "idlepay" => &["IDLEPAY_EMAIL", "email"],
        "earnfm" => &["EARNFM_EMAIL"],
        "grass" => &["GRASS_ACCESS_TOKEN", "access_token"],
        "iproyal" => &["IPROYALPAWNS_EMAIL", "IPROYAL_EMAIL", "email"],
        "mysterium" => &["MYSTNODES_EMAIL", "email"],
        "packetstream" => &["PACKETSTREAM_AUTH_TOKEN", "auth_token"],
        "proxyrack" => &["API_KEY", "PROXYRACK_API_KEY", "api_key"],
        "repocket" => &["REPOCKET_EMAIL", "email"],
        "salad" => &["SALAD_AUTH_COOKIE", "auth_cookie"],
        "traffmonetizer" => &["TRAFFMONETIZER_TOKEN", "token"],
        "vast-ai" => &["VAST_API_KEY", "vast_api_key", "api_key"],
        _ => &[],
    }
}

/// Go `accountSelector` (`internal/collectors/account.go:12-38`).
pub fn account_selector(slug: &str, creds: &BTreeMap<String, String>) -> String {
    let (hash, pool) = fields::pool_address_hash(slug, Some(creds));
    if pool {
        return hash;
    }
    match slug {
        "anyone-protocol" => {
            let mut items = split_csv(&fields::first_credential(
                creds,
                &["ANYONE_FINGERPRINTS", "fingerprints"],
            ));
            items.sort();
            items.join(",")
        }
        "storj" => {
            let mut items: Vec<String> = split_csv(&fields::first_credential(
                creds,
                &["STORJ_API_URL", "api_url"],
            ))
            .into_iter()
            .map(|i| i.trim_end_matches('/').to_owned())
            .filter(|i| !i.is_empty())
            .collect();
            if items.is_empty() {
                items.push("http://localhost:14002".to_owned());
            }
            items.sort();
            items.dedup();
            items.join(",")
        }
        _ => fields::first_credential(creds, account_fields(slug)),
    }
}

/// The value that names the account in a login: the payout address of a pool, else the
/// email. Empty when the login holds only a key, a token or a list of nodes: another key
/// can belong to the same account.
fn account_name(slug: &str, creds: &BTreeMap<String, String>) -> String {
    let is_email = |key: &str| key.to_ascii_lowercase().ends_with("email");
    let (hash, pool) = fields::pool_address_hash(slug, Some(creds));
    if pool {
        return hash;
    }
    let known = account_fields(slug);
    if known.iter().any(|key| is_email(key)) {
        return fields::first_credential(creds, known);
    }
    // An email that the reader does not use, such as the contact email of a Storj node, does
    // not name the account.
    if crate::legacy_messages::has_reader(slug) {
        return String::new();
    }
    // A service that has no reader now. Its account was its email.
    let emails: Vec<&str> = creds
        .keys()
        .map(String::as_str)
        .filter(|key| is_email(key))
        .collect();
    fields::first_credential(creds, &emails)
}

/// Whose balance a saved reading is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    Current,
    /// Certainly another account than the one that is signed in.
    Other,
    Unknown,
}

/// The account of the saved login of one service.
#[derive(Debug, Default)]
pub(crate) struct SignedIn {
    /// Whether the login names its account. If not, a new id proves nothing.
    pub named: bool,
    /// Its id, empty when it was never read or when the login says nothing.
    pub id: String,
}

impl SignedIn {
    pub fn owner(&self, account_id: &str) -> Owner {
        if account_id.is_empty() {
            Owner::Unknown
        } else if self.id == account_id {
            Owner::Current
        } else if self.named {
            Owner::Other
        } else {
            Owner::Unknown
        }
    }
}

/// The account that is signed in to `slug` now. A login that cannot be read says nothing.
pub(crate) fn signed_in_to(app: &DesktopApp, slug: &str) -> SignedIn {
    let Ok(creds) = app.get_credentials(slug) else {
        return SignedIn::default();
    };
    let name = account_name(slug, &creds);
    let named = !name.is_empty();
    let selector = if named {
        name
    } else {
        account_selector(slug, &creds)
    };
    let id = app
        .with_store_and_key(|s, key| store::known_account_id(s.connection(), key, slug, &selector))
        .and_then(|id| id.map_err(|e| e.to_string()));
    match id {
        Ok(id) => SignedIn {
            named,
            id: id.unwrap_or_default(),
        },
        Err(_) => SignedIn::default(),
    }
}

impl EarningsApp {
    /// Where `earnings:changed` goes.
    pub fn set_events(&self, events: Arc<dyn EarningsEvents>) {
        if let Ok(mut e) = self.sched.events.lock() {
            *e = Some(events);
        }
    }

    /// The other lanes' post-batch steps.
    pub fn set_post_cycle(&self, hook: Arc<dyn PostCycle>) {
        if let Ok(mut h) = self.sched.post_cycle.lock() {
            *h = Some(hook);
        }
    }

    /// Tell the screens. `AppEvent` has only what every process tells.
    pub fn emit_event(&self, name: &str, payload: Value) {
        let sink = self.sched.events.lock().ok().and_then(|e| e.clone());
        if let Some(sink) = sink {
            sink.emit(name, payload);
        }
    }

    /// Go `refreshConfig` then `joined`: every caller is a point where Go reads the
    /// saved config again (`app.go:2138, 2201, 2265`), so a join saved by the other
    /// process holds here too. A failed read keeps the config in memory, as Go does.
    ///
    /// An error means that nobody knows it, and then this computer reads no balance. That is
    /// also so while another program keeps the settings locked: it may be saving a join.
    async fn joined(&self) -> Result<bool, String> {
        match self.app.reload_config_off_worker().await {
            Err(error) if error == ERR_SETTINGS_LOCKED => Err(error),
            _ => self.joined_in_memory(),
        }
    }

    fn joined_in_memory(&self) -> Result<bool, String> {
        Ok(self.app.live_config()?.mode == MODE_FOLLOWER)
    }

    /// Go `collectRecord` (`collectors.go:201-238`).
    async fn collect_record(
        &self,
        slug: &str,
        creds: &BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> (store::StoredEarnings, bool, Option<String>) {
        let answer = if self.collectors.supports(slug) {
            self.collectors.collect(slug, creds, cancel).await
        } else {
            Err(ProviderError {
                message: self.t("go.collectors.noReader", &[("slug", slug)]),
                kind: String::new(),
            })
        };
        let (result, error, kind) = match answer {
            Ok(r) => (r, String::new(), String::new()),
            Err(e) => (
                Collected {
                    platform: slug.to_owned(),
                    balance: 0.0,
                    currency: "USD".to_owned(),
                    pool_address_hash: String::new(),
                    withdrawable_only: false,
                    detail: None,
                },
                e.message,
                e.kind,
            ),
        };
        let mut fx = None;
        if error.is_empty() {
            let cur = result.currency.trim().to_uppercase();
            if cur == "USD" {
                fx = Some(1.0);
            } else if let Some(rate) = self.exchange.fresh_usd_rate(&cur)
                && rate.is_finite()
                && rate > 0.0
            {
                fx = Some(rate);
            }
        }
        let record = store::StoredEarnings {
            account_id: String::new(),
            platform: result.platform,
            balance: result.balance,
            currency: result.currency,
            error: scrub_credentials(&error, creds),
            error_kind: kind,
            pool_address_hash: result.pool_address_hash,
            fx_rate_usd: fx,
            created_at: String::new(),
        };
        (record, result.withdrawable_only, result.detail)
    }

    /// Go `Registry.CollectSaved` + `Store.SaveEarningsIfCredentialsMatch`
    /// (`collectors.go:186-199`, `store.go:675-707`).
    pub async fn collect_saved(
        &self,
        slug: &str,
        creds: &BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> Result<store::StoredEarnings, CollectError> {
        if self.discontinued(slug) {
            return Err(CollectError::Other(self.discontinued_message(slug)));
        }
        let (hash, pool) = fields::pool_address_hash(slug, Some(creds));
        let (mut record, withdrawable_only, detail) =
            self.collect_record(slug, creds, cancel.clone()).await;
        if cancel.is_cancelled() {
            return Err(CollectError::Cancelled);
        }
        record.created_at = payouts::rfc3339_nano(self.clock.now_ms());
        let selector = account_selector(slug, creds);
        let creds = creds.clone();
        let outcome = self
            .app
            .with_store_and_key_mut(|s, key| {
                s.write(|tx| {
                    let blob: Option<String> =
                        rusqlite::OptionalExtension::optional(tx.query_row(
                            "SELECT value FROM credentials WHERE slug = ?1",
                            [slug],
                            |r| r.get(0),
                        ))?;
                    let current = match blob {
                        None => BTreeMap::new(),
                        Some(b) => cashpilot_desktop_app::decode_credentials_blob(key, &b)
                            .map_err(|e| {
                                cashpilot_store_desktop::Error::Unsupported(e.to_string())
                            })?,
                    };
                    let matches = if pool {
                        fields::pool_address_hash(slug, Some(&current)).0 == hash
                    } else {
                        current == creds
                    };
                    if !matches {
                        return Ok(None);
                    }
                    let mut rec = record.clone();
                    if rec.error.is_empty() {
                        if selector.is_empty() {
                            return Err(cashpilot_store_desktop::Error::Unsupported(
                                "missing account selector for successful balance".to_owned(),
                            ));
                        }
                        rec.account_id = store::account_id(tx, key, &rec.platform, &selector)?;
                        // Recheck in the write transaction, including concurrent first reads.
                        if slug == "bytelixir"
                            && withdrawable_only
                            && rec.balance == 0.0
                            && store::latest_successful_earning(tx, slug, Some(&rec.account_id))?
                                .is_some()
                        {
                            rec.error = "Bytelixir returned only a withdrawable balance".into();
                            rec.error_kind = KIND_UNREAD.into();
                            rec.account_id.clear();
                            rec.fx_rate_usd = None;
                        }
                    }
                    if let Some(detail) = &detail {
                        store::save_service_detail(tx, slug, detail)?;
                    }
                    store::insert_earnings(tx, &mut rec)?;
                    Ok(Some(rec))
                })
            })
            .map_err(CollectError::Other)?;
        match outcome {
            Ok(Some(rec)) => Ok(rec),
            Ok(None) => Err(CollectError::AccountChanged),
            Err(e) => Err(CollectError::Other(scrub_credentials(
                &e.to_string(),
                &creds,
            ))),
        }
    }

    /// Whether the provider ended the service. Nobody asks it for a balance then.
    pub fn discontinued(&self, slug: &str) -> bool {
        self.catalog.get(slug).is_some_and(|s| s.discontinued())
    }

    fn discontinued_message(&self, slug: &str) -> String {
        let name = self.service_name(slug);
        self.t("app.attn.discontinued_why", &[("name", &name)])
    }

    /// Whether a balance of `slug` can be read: a reader exists and the service does too.
    pub fn collects(&self, slug: &str) -> bool {
        self.collectors.supports(slug) && !self.discontinued(slug)
    }

    /// Explain the missing reader based on whether the service needs an account.
    pub fn no_reader_message(&self, slug: &str) -> String {
        let (name, account) = match self.catalog.get(slug) {
            Some(svc) => (svc.name, svc.referral_account),
            None => (slug.to_owned(), true),
        };
        if !account {
            self.t("go.collectors.noReaderNoAccount", &[("name", &name)])
        } else {
            self.t("go.collectors.noReaderAccount", &[("name", &name)])
        }
    }

    /// Read and save one balance on demand and notify the window of the result.
    pub async fn collect_service(
        &self,
        slug: &str,
    ) -> Result<cashpilot_desktop_app::EarningsRecord, String> {
        self.app.ready()?;
        // The store closes after it.
        let _work = self.app.running().begin()?;
        if self.joined().await? {
            return Err(ERR_JOINED_NO_COLLECT.to_owned());
        }
        if self.discontinued(slug) {
            return Err(self.discontinued_message(slug));
        }
        if !self.collectors.supports(slug) {
            return Err(self.no_reader_message(slug));
        }
        let creds = self.app.get_credentials(slug).map_err(|e| e.to_string())?;
        match self
            .collect_saved(slug, &creds, self.app.cancellation_token())
            .await
        {
            Ok(rec) => {
                let record = rec.to_record();
                self.emit_event(
                    EVENT_EARNINGS_CHANGED,
                    serde_json::to_value(&record).unwrap_or(Value::Null),
                );
                Ok(record)
            }
            Err(err) => {
                if let CollectError::Other(_) = err {
                    self.app.emit_error("collector", &err.to_string());
                }
                Err(err.to_string())
            }
        }
    }

    /// Go `collectOne` (`app.go:2200-2218`).
    async fn collect_one(&self, slug: &str, cancel: CancellationToken) {
        let Ok(_work) = self.app.running().begin() else {
            return;
        };
        if self.joined().await != Ok(false) || self.discontinued(slug) {
            return;
        }
        let creds = match self.app.get_credentials(slug) {
            Ok(c) => c,
            Err(e) => {
                self.app.emit_error("collector", &e.to_string());
                return;
            }
        };
        match self.collect_saved(slug, &creds, cancel).await {
            Ok(rec) => self.emit_event(
                EVENT_EARNINGS_CHANGED,
                serde_json::to_value(rec.to_record()).unwrap_or(Value::Null),
            ),
            Err(CollectError::AccountChanged | CollectError::Cancelled) => {}
            Err(err) => self.app.emit_error("collector", &err.to_string()),
        }
    }

    /// E10: Go `startPostDeployCollect` (`app.go:2160-2180`).
    pub fn start_post_deploy_collect(self: &Arc<Self>, slug: &str) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut pd = self
            .sched
            .post_deploy
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if pd.stopped {
            return;
        }
        let cancel = pd
            .cancel
            .get_or_insert_with(|| self.app.cancellation_token().child_token())
            .clone();
        let this = Arc::clone(self);
        let slug = slug.to_owned();
        pd.tasks.retain(|t| !t.is_finished());
        pd.tasks
            .push(handle.spawn(async move { this.collect_one(&slug, cancel).await }));
    }

    /// Go `stopPostDeploy` (`app.go:2185-2196`): cancel and drain. Idempotent.
    pub async fn stop_post_deploy(&self) {
        let (cancel, tasks) = {
            let mut pd = self
                .sched
                .post_deploy
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            pd.stopped = true;
            (pd.cancel.clone(), std::mem::take(&mut pd.tasks))
        };
        if let Some(c) = cancel {
            c.cancel();
        }
        for t in tasks {
            let _ = t.await;
        }
    }

    fn deployment_slugs(&self) -> Vec<String> {
        self.app
            .with_store(|s| -> rusqlite::Result<Vec<String>> {
                let mut stmt = s
                    .connection()
                    .prepare("SELECT slug FROM deployments ORDER BY slug")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect()
            })
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    }

    fn credential_slugs(&self) -> Vec<String> {
        self.app
            .with_store(cashpilot_desktop_app::list_credential_slugs)
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    }

    /// E09: Go `collectAll` (`app.go:2238-2353`): one single-flight cycle over
    /// every supported service that is deployed or has saved settings.
    pub async fn collect_all(self: &Arc<Self>, cancel: CancellationToken) {
        self.collect_round(Round::of_all(), cancel).await;
    }

    /// The services whose balance is read here, each once.
    fn collected_slugs(&self) -> Vec<String> {
        let mut slugs = self.deployment_slugs();
        slugs.extend(self.credential_slugs());
        let mut seen = BTreeSet::new();
        slugs.retain(|slug| self.collects(slug) && seen.insert(slug.clone()));
        slugs
    }

    /// Whether the next check reads the balance of this service on this computer.
    pub(crate) fn will_read(&self, slug: &str) -> bool {
        self.joined_in_memory() == Ok(false) && self.collected_slugs().iter().any(|s| s == slug)
    }

    /// [`Self::collect_all`] for the services of one round. The balance of the others is new enough.
    /// Returns the time right before the first request, if there was one to make.
    async fn collect_round(
        self: &Arc<Self>,
        whom: Round,
        cancel: CancellationToken,
    ) -> Option<Instant> {
        if self
            .sched
            .collecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        struct Reset<'a>(&'a AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _reset = Reset(&self.sched.collecting);
        // The store closes after it. After a stop nothing begins.
        let Ok(_work) = self.app.running().begin() else {
            return None;
        };

        let mut slugs = Vec::new();
        if self.joined().await == Ok(false) {
            slugs = self.collected_slugs();
            slugs.retain(|slug| whom.asks(slug));
        }
        // Only now: another program can keep the settings locked for seconds.
        let asked = (!slugs.is_empty()).then(Instant::now);

        let sem = Arc::new(tokio::sync::Semaphore::new(COLLECT_CONCURRENCY));
        let mut set = tokio::task::JoinSet::new();
        let collected = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let mut aborted = false;
        for slug in slugs {
            if cancel.is_cancelled() {
                aborted = true;
                break;
            }
            let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
                break;
            };
            let this = Arc::clone(self);
            let cancel = cancel.clone();
            let collected = Arc::clone(&collected);
            set.spawn(async move {
                let _permit = permit;
                let creds = match this.app.get_credentials(&slug) {
                    Ok(c) => c,
                    Err(e) => {
                        this.app.emit_error("collector", &e.to_string());
                        return;
                    }
                };
                match this.collect_saved(&slug, &creds, cancel).await {
                    Ok(_) => {
                        collected.fetch_add(1, Ordering::AcqRel);
                    }
                    Err(CollectError::AccountChanged | CollectError::Cancelled) => {}
                    Err(err) => this.app.emit_error("collector", &err.to_string()),
                }
            });
        }
        while let Some(done) = set.join_next().await {
            self.tell_a_fault(done);
        }
        // Also after a stop: these balances are saved, and a new loop may read them much later.
        let n = collected.load(Ordering::Acquire);
        if n > 0 {
            self.emit_event(EVENT_EARNINGS_CHANGED, json!(n));
        }
        // Go looks at the first one only. A stop that comes later must not start a step either.
        if aborted || cancel.is_cancelled() {
            return asked;
        }
        let hook = self.sched.post_cycle.lock().ok().and_then(|h| h.clone());
        if let Some(hook) = hook {
            hook.after_collect(cancel).await;
        }
        asked
    }

    /// Go `collectInterval` (`app.go:2412-2421`). It takes no config lock either.
    pub fn collect_interval(&self) -> Duration {
        let minutes = self
            .app
            .live_config()
            .map(|c| c.collect_interval_minutes)
            .unwrap_or(0);
        let minutes = if minutes > 0 {
            minutes
        } else {
            DEFAULT_COLLECT_MINUTES
        };
        Duration::from_secs(minutes as u64 * 60)
    }

    /// Go `retentionDays` (`app.go:2400-2408`), for the purge step's owner. Go
    /// reads the config in memory, so this takes no config lock.
    pub fn retention_days(&self) -> i32 {
        let days = self
            .app
            .live_config()
            .map(|c| c.retention_days)
            .unwrap_or(0);
        if days > 0 {
            days
        } else {
            DEFAULT_RETENTION_DAYS
        }
    }

    /// E09: Go `startScheduler`.
    pub fn start_scheduler(self: &Arc<Self>) {
        let interval = self.collect_interval();
        self.run_scheduler(interval);
    }

    /// [`Self::start_scheduler`] for the start of the app. A service that was asked less than an
    /// interval ago, by whichever process, is not asked again before its time.
    ///
    /// Go reads all balances at each start. Here the window and the background helper take turns,
    /// so each window that opens and closes would be two starts, and a provider can block an
    /// account that is asked so often.
    pub fn resume_scheduler(self: &Arc<Self>) {
        self.schedule(self.collect_interval(), true);
    }

    /// E09: Go `runScheduler` (`app.go:2434-2468`): replace any running loop,
    /// collect once now, then every `interval`.
    ///
    /// The new loop waits until the old one has ended. A collection of the old loop that still
    /// winds down would otherwise make the new one skip its first collection. After
    /// [`EarningsApp::stop_scheduler`] nothing starts any more: settings that are saved during
    /// the shutdown must not bring a loop back.
    pub fn run_scheduler(self: &Arc<Self>, interval: Duration) {
        self.schedule(interval, false);
    }

    fn schedule(self: &Arc<Self>, interval: Duration, resumed: bool) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let interval = if interval.is_zero() {
            Duration::from_secs(DEFAULT_COLLECT_MINUTES as u64 * 60)
        } else {
            interval
        };
        let mut scheduler = self.scheduler();
        if scheduler.stopped {
            return;
        }
        let new = Loop {
            cancel: self.app.cancellation_token().child_token(),
            gone: CancellationToken::new(),
        };
        let previous = scheduler.latest.replace(new.clone());
        if let Some(previous) = &previous {
            previous.cancel.cancel();
        }
        let this = Arc::clone(self);
        let gone = new.gone.drop_guard();
        handle.spawn(async move {
            let _gone = gone;
            let cancel = new.cancel;
            // Also when this loop is cancelled already: a stop waits for the last loop only.
            if let Some(previous) = previous {
                previous.gone.cancelled().await;
            }
            if cancel.is_cancelled() {
                return;
            }
            let mut turns = if resumed {
                this.turns_after(interval)
            } else {
                Turns::all_now()
            };
            loop {
                let round = turns.begin(interval);
                let began = round.began;
                if let Some(asked) = this.one_round(round, cancel.clone()).await {
                    turns.asked(began, asked, interval);
                }
                // After a sleep of the computer one collection is due, not one per missed interval.
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep_until(turns.next()) => {}
                }
            }
        });
    }

    /// A fault in it (a panic) does not end the loop, or no balance would be read any more and
    /// nobody would know.
    async fn one_round(
        self: &Arc<Self>,
        whom: Round,
        cancel: CancellationToken,
    ) -> Option<Instant> {
        let this = Arc::clone(self);
        let round = tokio::spawn(async move { this.collect_round(whom, cancel).await });
        let mut asked = None;
        self.tell_a_fault(round.await.map(|at| asked = at));
        asked
    }

    /// When each service is due that was asked less than `interval` ago, also one that answered
    /// with an error. All others are due now. A time that cannot be read, or that is still to
    /// come, is not new. A service that is not read any more does not count.
    fn turns_after(&self, interval: Duration) -> Turns {
        let last = self
            .app
            .with_store(|s| store::last_asked(s.connection()))
            .ok();
        let mut last = last.and_then(Result::ok).unwrap_or_default();
        let collected = self.collected_slugs();
        last.retain(|(slug, _)| collected.contains(slug));
        let now = self.clock.now_ms();
        let mut left = Vec::new();
        for (slug, at) in last {
            let at = chrono::DateTime::parse_from_rfc3339(&at).ok();
            let ago = at.and_then(|at| u64::try_from(now - at.timestamp_millis()).ok());
            let Some(ago) = ago.map(Duration::from_millis).filter(|a| *a < interval) else {
                continue;
            };
            left.push((interval - ago, slug));
        }
        let all = left.len() == collected.len();
        Turns::later(left, all, interval)
    }

    fn tell_a_fault(&self, done: Result<(), tokio::task::JoinError>) {
        if done.is_err_and(|e| e.is_panic()) {
            self.app.tell(&self.t("go.runtime.guard.loopFailed", &[]));
        }
    }

    fn scheduler(&self) -> std::sync::MutexGuard<'_, Scheduler> {
        let scheduler = self.sched.scheduler.lock();
        scheduler.unwrap_or_else(|p| p.into_inner())
    }

    /// E09: Go `stopScheduler` (`app.go:2474-2486`): cancel every loop and wait for its end,
    /// for good. Idempotent. The shell calls it before it closes the store.
    pub async fn stop_scheduler(&self) {
        let latest = {
            let mut scheduler = self.scheduler();
            scheduler.stopped = true;
            scheduler.latest.clone()
        };
        if let Some(latest) = latest {
            latest.cancel.cancel();
            latest.gone.cancelled().await;
        }
    }

    /// True while a scheduler loop is installed.
    pub fn scheduler_running(&self) -> bool {
        let scheduler = self.scheduler();
        let latest = scheduler.latest.as_ref();
        latest.is_some_and(|l| !l.gone.is_cancelled())
    }

    /// Go `balanceReaders` (`app.go:2311-2319`): the services whose balance this computer can
    /// read. Empty while joined, because the server reads them then. The config in memory decides,
    /// so a caller reads the saved one again before.
    pub fn balance_readers(&self) -> Vec<String> {
        if self.joined_in_memory() != Ok(false) {
            return Vec::new();
        }
        crate::legacy_messages::reader_slugs()
    }
}

/// When the loop asks which service. Another process can have asked some of them before, each at
/// its own time, and none is asked again before its interval is over.
struct Turns {
    /// The services that were asked before this loop began.
    own: BTreeMap<String, Instant>,
    /// All others.
    rest: Instant,
}

/// Whom one round asks.
struct Round {
    began: Instant,
    own: BTreeMap<String, bool>,
    rest: bool,
}

impl Round {
    fn of_all() -> Self {
        Self {
            began: Instant::now(),
            own: BTreeMap::new(),
            rest: true,
        }
    }

    fn asks(&self, slug: &str) -> bool {
        *self.own.get(slug).unwrap_or(&self.rest)
    }
}

impl Turns {
    fn all_now() -> Self {
        Self {
            own: BTreeMap::new(),
            rest: Instant::now(),
        }
    }

    /// `left`: how long each service still has to wait. `all`: no other one is collected now.
    /// Services that are due within a tenth of the interval wait for the last of them, or the
    /// services of one round would get a round each.
    fn later(mut left: Vec<(Duration, String)>, all: bool, interval: Duration) -> Self {
        let mut turns = Self::all_now();
        let now = turns.rest;
        left.sort();
        let mut last = None;
        for (wait, slug) in left.into_iter().rev() {
            let with = last.filter(|last| *last - wait <= interval / 10);
            let wait = *last.insert(with.unwrap_or(wait));
            turns.own.insert(slug, now + wait);
        }
        // One that comes new needs no round of its own.
        if all && let Some(first) = turns.own.values().min() {
            turns.rest = *first;
        }
        turns
    }

    /// A round begins now. Whom it asks is due again an interval later.
    fn begin(&mut self, interval: Duration) -> Round {
        let now = Instant::now();
        let is_due = |at: &mut Instant| {
            let due = *at <= now;
            if due {
                *at = now + interval;
            }
            due
        };
        let own = self.own.iter_mut();
        Round {
            began: now,
            own: own.map(|(slug, at)| (slug.clone(), is_due(at))).collect(),
            rest: is_due(&mut self.rest),
        }
    }

    /// The round that `began` made its requests at `at`. They are due an interval after that.
    fn asked(&mut self, began: Instant, at: Instant, interval: Duration) {
        for due in self.own.values_mut().chain([&mut self.rest]) {
            if *due == began + interval {
                *due = at + interval;
            }
        }
    }

    fn next(&self) -> Instant {
        self.own.values().fold(self.rest, |a, b| a.min(*b))
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;

    /// Answers each slug from a table and records the calls.
    #[derive(Default)]
    pub struct FakeCollectorRegistry {
        pub answers: Mutex<BTreeMap<String, Result<Collected, ProviderError>>>,
        pub calls: Mutex<Vec<(String, BTreeMap<String, String>)>>,
        /// Run before answering, e.g. to change saved settings mid-read.
        #[allow(clippy::type_complexity)]
        pub during: Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>,
    }

    impl FakeCollectorRegistry {
        pub fn answer(&self, slug: &str, result: Result<Collected, ProviderError>) {
            if let Ok(mut a) = self.answers.lock() {
                a.insert(slug.to_owned(), result);
            }
        }

        pub fn calls(&self) -> Vec<(String, BTreeMap<String, String>)> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    impl CollectorRegistry for FakeCollectorRegistry {
        fn supports(&self, slug: &str) -> bool {
            self.answers
                .lock()
                .map(|a| a.contains_key(slug))
                .unwrap_or(false)
        }

        fn collect<'a>(
            &'a self,
            slug: &'a str,
            creds: &'a BTreeMap<String, String>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Collected, ProviderError>> {
            Box::pin(async move {
                if let Ok(mut c) = self.calls.lock() {
                    c.push((slug.to_owned(), creds.clone()));
                }
                if let Ok(during) = self.during.lock()
                    && let Some(f) = during.as_ref()
                {
                    f(slug);
                }
                self.answers
                    .lock()
                    .ok()
                    .and_then(|a| a.get(slug).cloned())
                    .unwrap_or_else(|| {
                        Err(ProviderError {
                            message: "no answer".to_owned(),
                            kind: String::new(),
                        })
                    })
            })
        }
    }

    /// Records every event.
    #[derive(Default)]
    pub struct RecordingEarningsEvents {
        pub events: Mutex<Vec<(String, Value)>>,
    }

    impl RecordingEarningsEvents {
        pub fn events(&self) -> Vec<(String, Value)> {
            self.events.lock().map(|e| e.clone()).unwrap_or_default()
        }
    }

    impl EarningsEvents for RecordingEarningsEvents {
        fn emit(&self, name: &str, payload: Value) {
            if let Ok(mut e) = self.events.lock() {
                e.push((name.to_owned(), payload));
            }
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::{FakeCollectorRegistry, RecordingEarningsEvents};

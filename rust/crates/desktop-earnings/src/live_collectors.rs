//! Live Desktop collector registry (`LiveCollectorRegistry`), shared
//! `DeviceState`, and `CredentialChecker` for all 24 Desktop readers.
//!
//! Maps saved desktop credentials to live readers and tracks device links.

use crate::collect::{Collected, CollectorRegistry, KIND_UNREAD, ProviderError, scrub_credentials};
use crate::credentials::{
    CHECK_UNEXPECTED, CHECK_UNREACHABLE, CHECK_UNSUPPORTED, CheckResult, CredentialChecker,
    classify_check, is_checkable,
};
use crate::fields;
use crate::legacy_messages::has_reader;
use crate::mysterium::{NodeReaderFn, collect_mysterium};
use cashpilot_collectors::{
    Context, ErrorKind, Output, State, hero_address, number, proxyrack_amount,
};
use cashpilot_collectors_live::{CookieJar, EndpointOverrides, HttpClient};
use cashpilot_desktop_app::BoxFuture;
use regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Overall deadline for a login check, including all requests.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// Callback returning the latest successful balance for an account selector (used by
/// Bytelixir's exact zero limit).
pub type PreviousBalanceFn = Arc<dyn Fn(&str) -> Result<Option<f64>, ProviderError> + Send + Sync>;

/// What the provider last said about the device of one service.
#[derive(Default)]
struct Device {
    id: String,
    linked: bool,
    /// The [`login_mark`] of the check; `None` before the first one.
    login: Option<[u8; 32]>,
}

/// Which account a check was made with, without keeping its login. Only what names the account
/// counts: a container gets more fields than the saved login has.
fn login_mark(slug: &str, creds: &BTreeMap<String, String>) -> [u8; 32] {
    Sha256::digest(crate::collect::account_selector(slug, creds)).into()
}

/// Shared unlinked-device tracking for EarnApp and ProxyRack.
#[derive(Default)]
pub struct DeviceState {
    inner: Mutex<BTreeMap<String, Device>>,
    /// Per service and [`login_mark`], the device that the app itself added to that account.
    added: Mutex<BTreeMap<(String, [u8; 32]), String>>,
}

impl DeviceState {
    /// Record that `device_id` is configured for `slug` without marking it unlinked yet.
    pub fn note_device(&self, slug: &str, device_id: &str) {
        let id = device_id.trim();
        if id.is_empty() {
            return;
        }
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(slug.into()).or_default();
        if entry.id != id {
            *entry = Device {
                id: id.into(),
                linked: true,
                login: None,
            };
        }
    }

    /// A check of `device_id` with the login `creds` begins. What another login or another
    /// device was told ends here.
    pub fn begin_check(&self, slug: &str, device_id: &str, creds: &BTreeMap<String, String>) {
        let (id, login) = (device_id.trim(), Some(login_mark(slug, creds)));
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let entry = map.entry(slug.into()).or_default();
        if entry.id != id || entry.login != login {
            *entry = Device {
                id: id.into(),
                linked: true,
                login,
            };
        }
    }

    /// The answer to that check, or to a registration of the device. It is dropped when the last
    /// check was of another login. Without a check the device counts as linked anyway.
    pub fn end_check(
        &self,
        slug: &str,
        device_id: &str,
        creds: &BTreeMap<String, String>,
        linked: bool,
    ) {
        let login = Some(login_mark(slug, creds));
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(device) = map.get_mut(slug)
            && device.id == device_id.trim()
            && device.login == login
        {
            device.linked = linked;
        }
    }

    /// Whether the provider missed `device_id` when it was asked with the login `creds`.
    pub fn missing(&self, slug: &str, device_id: &str, creds: &BTreeMap<String, String>) -> bool {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.get(slug).is_some_and(|device| {
            !device.linked
                && device.id == device_id
                && device.login == Some(login_mark(slug, creds))
        })
    }

    /// Remember that the app added `device_id` to the account of `creds`, or that the last
    /// registration for `slug` there did not (`None`). Go `setAddedDevice` and `registerDevice`,
    /// app.go:1036-1072, do not look at the account.
    pub fn set_added(&self, slug: &str, creds: &BTreeMap<String, String>, device_id: Option<&str>) {
        let account = (slug.to_owned(), login_mark(slug, creds));
        let mut added = self.added.lock().unwrap_or_else(|p| p.into_inner());
        match device_id {
            Some(id) => added.insert(account, id.trim().to_owned()),
            None => added.remove(&account),
        };
    }

    /// The device that the app added to the account of `creds`.
    pub fn added_to(&self, slug: &str, creds: &BTreeMap<String, String>) -> Option<String> {
        let account = (slug.to_owned(), login_mark(slug, creds));
        let added = self.added.lock().unwrap_or_else(|p| p.into_inner());
        added.get(&account).cloned()
    }

    /// The device of each service that needs no manual step: the state of the window. `saved`
    /// reads the login of a service.
    pub fn added(
        &self,
        saved: impl Fn(&str) -> Option<BTreeMap<String, String>>,
    ) -> BTreeMap<String, String> {
        let added = self.added.lock().unwrap_or_else(|p| p.into_inner());
        let slugs: BTreeSet<String> = added.keys().map(|(slug, _)| slug.clone()).collect();
        drop(added);
        let one = |slug: String| {
            let id = self.added_to(&slug, &saved(&slug)?)?;
            Some((slug, id))
        };
        slugs.into_iter().filter_map(one).collect()
    }

    pub fn unlinked(&self, slug: &str) -> Vec<String> {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match map.get(slug) {
            Some(device) if !device.linked => vec![device.id.clone()],
            _ => vec![],
        }
    }
}

/// Live Desktop collector registry covering all 24 Desktop readers.
pub struct LiveCollectorRegistry {
    client: HttpClient,
    overrides: EndpointOverrides,
    devices: Arc<DeviceState>,
    node_reader: Option<NodeReaderFn>,
    prev_balance: Option<PreviousBalanceFn>,
}

impl Default for LiveCollectorRegistry {
    fn default() -> Self {
        Self::new(HttpClient::default(), EndpointOverrides::new())
    }
}

impl LiveCollectorRegistry {
    pub fn new(client: HttpClient, overrides: EndpointOverrides) -> Self {
        Self {
            client: client.desktop_reads(),
            overrides,
            devices: Arc::new(DeviceState::default()),
            node_reader: None,
            prev_balance: None,
        }
    }

    pub fn with_devices(mut self, devices: Arc<DeviceState>) -> Self {
        self.devices = devices;
        self
    }

    pub fn with_node_reader(mut self, reader: NodeReaderFn) -> Self {
        self.node_reader = Some(reader);
        self
    }

    pub fn with_previous_balance(mut self, lookup: PreviousBalanceFn) -> Self {
        self.prev_balance = Some(lookup);
        self
    }

    pub fn devices(&self) -> &Arc<DeviceState> {
        &self.devices
    }
}

fn evm_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^0x[0-9a-fA-F]{40}$").expect("valid regex"))
}

fn btc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:[13][a-km-zA-HJ-NP-Z1-9]{25,34}|[bB][cC]1[qpzry9x8gf2tvdw0s3jn54khce6mua7lQPZRY9X8GF2TVDW0S3JN54KHCE6MUA7L]{8,87})$")
            .expect("valid regex")
    })
}

fn xmr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:[48][1-9A-HJ-NP-Za-km-z]{94}|4[1-9A-HJ-NP-Za-km-z]{105})$")
            .expect("valid regex")
    })
}

fn unmineable_coin_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9]{2,10}$").expect("valid regex"))
}

fn unmineable_addr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9]{20,128}$").expect("valid regex"))
}

fn error_kind_str(kind: Option<ErrorKind>) -> String {
    match kind {
        Some(ErrorKind::Auth) => "auth".to_owned(),
        Some(ErrorKind::Transient) => "transient".to_owned(),
        Some(ErrorKind::Unread) => KIND_UNREAD.to_owned(),
        Some(ErrorKind::Shape) => "shape".to_owned(),
        None => String::new(),
    }
}

fn default_currency(slug: &str, creds: &BTreeMap<String, String>) -> String {
    match slug {
        "2miners-etc" => "ETC".to_owned(),
        "anyone-protocol" => "ANYONE".to_owned(),
        "grass" => "GRASS".to_owned(),
        "herominers-kas" => "KAS".to_owned(),
        "herominers-prl" => "PRL".to_owned(),
        "herominers-quantus" => "QTC".to_owned(),
        "mysterium" => "MYST".to_owned(),
        "ocean" => "BTC".to_owned(),
        "supportxmr" => "XMR".to_owned(),
        "unmineable" => {
            let coin = fields::first_credential(creds, &["PAYOUT_COIN", "coin"]).to_uppercase();
            if coin.is_empty() {
                "USD".to_owned()
            } else {
                coin
            }
        }
        _ => "USD".to_owned(),
    }
}

/// Translate Desktop `UPPER_SNAKE` (+ fallback) credential keys to
/// `collectors-live` lowercase kwargs.
fn desktop_to_live_kwargs(
    slug: &str,
    creds: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut put = |k: &str, keys: &[&str]| {
        let v = fields::first_credential(creds, keys);
        if !v.is_empty() {
            out.insert(k.to_owned(), v);
        }
    };
    match slug {
        "2miners-etc" => {
            let addr = fields::first_credential(creds, &["TWOMINERS_ETC_ADDRESS", "address"])
                .to_lowercase();
            if !addr.is_empty() {
                out.insert("address".to_owned(), addr);
            }
        }
        "anyone-protocol" => put("fingerprints", &["ANYONE_FINGERPRINTS", "fingerprints"]),
        "bitping" => {
            put("email", &["BITPING_EMAIL", "email"]);
            put("password", &["BITPING_PASSWORD", "password"]);
        }
        "bytelixir" => {
            put(
                "session_cookie",
                &["BYTELIXIR_SESSION", "bytelixir_session", "session_cookie"],
            );
            put("remember_web", &["BYTELIXIR_REMEMBER_WEB", "remember_web"]);
            put("xsrf_token", &["BYTELIXIR_XSRF_TOKEN", "xsrf_token"]);
        }
        "earnapp" => {
            put("oauth_token", &["EARNAPP_OAUTH_TOKEN", "oauth_token"]);
            put("brd_sess_id", &["EARNAPP_BRD_SESS_ID", "brd_sess_id"]);
        }
        "earnfm" => {
            put("email", &["EARNFM_EMAIL", "email"]);
            put("password", &["EARNFM_PASSWORD", "password"]);
        }
        "grass" => put("access_token", &["GRASS_ACCESS_TOKEN", "access_token"]),
        "herominers-kas" => put("address", &["HEROMINERS_KAS_ADDRESS", "address"]),
        "herominers-prl" => put("address", &["HEROMINERS_PRL_ADDRESS", "address"]),
        "herominers-quantus" => put("address", &["HEROMINERS_QUANTUS_ADDRESS", "address"]),
        "honeygain" => {
            put("email", &["HONEYGAIN_EMAIL", "email"]);
            put("password", &["HONEYGAIN_PASSWORD", "password"]);
        }
        "idlepay" => {
            put("email", &["IDLEPAY_EMAIL", "email"]);
            put("password", &["IDLEPAY_PASSWORD", "password"]);
        }
        "iproyal" => {
            put("email", &["IPROYALPAWNS_EMAIL", "IPROYAL_EMAIL", "email"]);
            put(
                "password",
                &["IPROYALPAWNS_PASSWORD", "IPROYAL_PASSWORD", "password"],
            );
        }
        "ocean" => {
            let mut addr = fields::first_credential(creds, &["OCEAN_ADDRESS", "address"]);
            if addr.len() >= 3 && addr[..3].eq_ignore_ascii_case("bc1") {
                addr = addr.to_lowercase();
            }
            if !addr.is_empty() {
                out.insert("address".to_owned(), addr);
            }
        }
        "packetstream" => put("auth_token", &["PACKETSTREAM_AUTH_TOKEN", "auth_token"]),
        "proxyrack" => put("api_key", &["API_KEY", "PROXYRACK_API_KEY", "api_key"]),
        "repocket" => {
            put("email", &["REPOCKET_EMAIL", "email"]);
            put("password", &["REPOCKET_PASSWORD", "password"]);
        }
        "salad" => put("auth_cookie", &["SALAD_AUTH_COOKIE", "auth_cookie"]),
        "storj" => put("api_url", &["STORJ_API_URL", "api_url"]),
        "supportxmr" => put("address", &["SUPPORTXMR_ADDRESS", "address"]),
        "traffmonetizer" => put("token", &["TRAFFMONETIZER_TOKEN", "token"]),
        "unmineable" => {
            put("address", &["WALLET", "wallet"]);
            put("coin", &["PAYOUT_COIN", "coin"]);
        }
        "vast-ai" => put("api_key", &["VAST_API_KEY", "vast_api_key", "api_key"]),
        _ => {}
    }
    out
}

fn validate_pool_creds(slug: &str, creds: &BTreeMap<String, String>) -> Result<(), ProviderError> {
    match slug {
        "2miners-etc" => {
            let addr = fields::first_credential(creds, &["TWOMINERS_ETC_ADDRESS", "address"]);
            if !evm_re().is_match(&addr) {
                return Err(ProviderError {
                    message: "Enter a valid 2Miners ETC address starting with 0x".to_owned(),
                    kind: "auth".to_owned(),
                });
            }
        }
        "herominers-kas" | "herominers-prl" | "herominers-quantus" => {
            let (key, wanted) = match slug {
                "herominers-prl" => ("HEROMINERS_PRL_ADDRESS", "Pearl address starting with prl1"),
                "herominers-quantus" => (
                    "HEROMINERS_QUANTUS_ADDRESS",
                    "Quantus address starting with qz",
                ),
                _ => (
                    "HEROMINERS_KAS_ADDRESS",
                    "Kaspa address starting with kaspa:",
                ),
            };
            let addr = fields::first_credential(creds, &[key, "address"]);
            if !hero_address(slug, &addr) {
                return Err(ProviderError {
                    message: format!("Enter a valid HeroMiners {wanted}"),
                    kind: "auth".to_owned(),
                });
            }
        }
        "ocean" => {
            let addr = fields::first_credential(creds, &["OCEAN_ADDRESS", "address"]);
            if !btc_re().is_match(&addr) {
                return Err(ProviderError {
                    message: "Enter a valid Ocean Bitcoin payout address".to_owned(),
                    kind: "auth".to_owned(),
                });
            }
        }
        "supportxmr" => {
            let addr = fields::first_credential(creds, &["SUPPORTXMR_ADDRESS", "address"]);
            if !xmr_re().is_match(&addr) {
                return Err(ProviderError {
                    message: "Enter a valid SupportXMR Monero payout address".to_owned(),
                    kind: "auth".to_owned(),
                });
            }
        }
        "unmineable" => {
            let coin = fields::first_credential(creds, &["PAYOUT_COIN", "coin"]);
            let addr = fields::first_credential(creds, &["WALLET", "wallet"]);
            if !unmineable_coin_re().is_match(&coin) || !unmineable_addr_re().is_match(&addr) {
                return Err(ProviderError {
                    message: "Enter a valid unMineable payout coin and wallet address".to_owned(),
                    kind: "auth".to_owned(),
                });
            }
        }
        _ => {}
    }
    Ok(())
}

fn pool_provider_label(slug: &str) -> Option<&'static str> {
    match slug {
        "2miners-etc" => Some("2Miners"),
        "herominers-kas" | "herominers-prl" | "herominers-quantus" => Some("HeroMiners"),
        "ocean" => Some("Ocean"),
        "supportxmr" => Some("SupportXMR"),
        "unmineable" => Some("unMineable"),
        _ => None,
    }
}

/// IdlePay uses a separate login and overview request.
/// - Sends `Referer: base + "/"` on overview
/// - Only login 401 is `auth`
/// - Login 400 verification, login 403, and overview 401/403 are `shape`
///   (mapped to `CHECK_UNEXPECTED` in credential checks).
async fn collect_idlepay_desktop(
    creds: &BTreeMap<String, String>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> (Result<Collected, ProviderError>, u32, u16, bool) {
    let email = fields::first_credential(creds, &["IDLEPAY_EMAIL", "email"]);
    let password = fields::first_credential(creds, &["IDLEPAY_PASSWORD", "password"]);
    if email.is_empty() || password.is_empty() {
        return (
            Err(ProviderError {
                message: "IdlePay email and password are required".to_owned(),
                kind: "auth".to_owned(),
            }),
            0,
            0,
            false,
        );
    }

    let base = overrides
        .resolve("idlepay", "https://app.idlepay.io")
        .trim_end_matches('/');
    let jar = CookieJar::new();
    let mut requests = 0u32;

    requests += 1;
    let page = match client
        .get(&format!("{base}/auth/login"), &[], Some(&jar), true)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                Err(ProviderError {
                    message: scrub_credentials(&format!("IdlePay login page failed: {e}"), creds),
                    kind: "transient".to_owned(),
                }),
                requests,
                0,
                true,
            );
        }
    };
    if !(200..=299).contains(&page.status) {
        return (
            Err(ProviderError {
                message: format!("IdlePay login page returned HTTP {}", page.status),
                kind: String::new(),
            }),
            requests,
            page.status,
            false,
        );
    }
    let csrf = jar.get_for_url(base, "ipaycsrf").unwrap_or_default();
    if csrf.is_empty() {
        return (
            Err(ProviderError {
                message: "IdlePay login page returned no CSRF token".to_owned(),
                kind: "shape".to_owned(),
            }),
            requests,
            page.status,
            false,
        );
    }

    let login_referer = format!("{base}/auth/login");
    let login_headers = [
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", base),
        ("Referer", login_referer.as_str()),
    ];
    requests += 1;
    let login_resp = match client
        .post_json(
            &format!("{base}/api/auth/login"),
            &login_headers,
            &json!({"email": email, "password": password}),
            Some(&jar),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                Err(ProviderError {
                    message: scrub_credentials(&format!("IdlePay login failed: {e}"), creds),
                    kind: "transient".to_owned(),
                }),
                requests,
                0,
                true,
            );
        }
    };
    if login_resp.status == 401 {
        return (
            Err(ProviderError {
                message: "IdlePay authentication failed".to_owned(),
                kind: "auth".to_owned(),
            }),
            requests,
            401,
            false,
        );
    }
    if login_resp.status == 400
        && login_resp
            .json()
            .get("message")
            .and_then(|v| v.as_str())
            .is_some_and(|m| m.to_ascii_lowercase().contains("verification"))
    {
        return (
            Err(ProviderError {
                message: "IdlePay sign-in blocked by verification challenge".to_owned(),
                kind: "shape".to_owned(),
            }),
            requests,
            400,
            false,
        );
    }
    if login_resp.status == 403 {
        return (
            Err(ProviderError {
                message: "IdlePay sign-in refused (HTTP 403)".to_owned(),
                kind: "shape".to_owned(),
            }),
            requests,
            403,
            false,
        );
    }
    if !(200..=299).contains(&login_resp.status) {
        return (
            Err(ProviderError {
                message: format!("IdlePay login returned HTTP {}", login_resp.status),
                kind: String::new(),
            }),
            requests,
            login_resp.status,
            false,
        );
    }

    let overview_referer = format!("{base}/");
    let overview_headers = [
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", base),
        ("Referer", overview_referer.as_str()),
    ];
    requests += 1;
    let overview_resp = match client
        .get(
            &format!("{base}/api/overview"),
            &overview_headers,
            Some(&jar),
            false,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                Err(ProviderError {
                    message: scrub_credentials(&format!("IdlePay overview failed: {e}"), creds),
                    kind: "transient".to_owned(),
                }),
                requests,
                0,
                true,
            );
        }
    };
    if overview_resp.status == 401 || overview_resp.status == 403 {
        return (
            Err(ProviderError {
                message: format!("IdlePay overview refused (HTTP {})", overview_resp.status),
                kind: "shape".to_owned(),
            }),
            requests,
            overview_resp.status,
            false,
        );
    }
    if !(200..=299).contains(&overview_resp.status) {
        return (
            Err(ProviderError {
                message: format!("IdlePay overview returned HTTP {}", overview_resp.status),
                kind: String::new(),
            }),
            requests,
            overview_resp.status,
            false,
        );
    }
    let body = overview_resp.json();
    let available = body.pointer("/balance/available").and_then(|v| v.as_f64());
    let estimated = body.pointer("/balance/estimated").and_then(|v| v.as_f64());
    let (Some(avail), Some(est)) = (available, estimated) else {
        return (
            Err(ProviderError {
                message: "IdlePay overview missing balance fields".to_owned(),
                kind: "shape".to_owned(),
            }),
            requests,
            overview_resp.status,
            false,
        );
    };
    let usd = (((avail + est) / 1_000_000.0) * 10_000.0).round() / 10_000.0;
    (
        Ok(Collected {
            platform: "idlepay".to_owned(),
            balance: usd,
            currency: "USD".to_owned(),
            pool_address_hash: String::new(),
            withdrawable_only: false,
            detail: None,
        }),
        requests,
        overview_resp.status,
        false,
    )
}

/// Try `/api/sno` when the payout request fails or returns no JSON object.
/// Once a node returns an object, require a valid payout before adding it.
async fn collect_storj_desktop(
    creds: &BTreeMap<String, String>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Result<Collected, ProviderError> {
    let raw = fields::first_credential(creds, &["STORJ_API_URL", "api_url"]);
    let mut seen = BTreeSet::new();
    let mut urls: Vec<_> = raw
        .split(',')
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .collect();
    if urls.is_empty() {
        urls.push(overrides.resolve("storj", "http://localhost:14002"));
    }

    let mut total_usd = 0.0;
    for (index, base) in urls.iter().enumerate() {
        let read = |path| async move {
            let resp = client
                .get(&format!("{base}/api/sno{path}"), &[], None, false)
                .await
                .map_err(|_| ("request failed".to_owned(), "transient"))?;
            if !(200..300).contains(&resp.status) {
                return Err((format!("HTTP {}", resp.status), ""));
            }
            let data = resp.json();
            if !data.is_object() {
                return Err(("invalid response".to_owned(), "shape"));
            }
            Ok(data)
        };
        let data = match read("/estimated-payout").await {
            Ok(data) => Ok(data),
            Err(_) => read("").await,
        };
        let cents = data
            .and_then(|data| {
                cashpilot_collectors::storj_payout_cents(&data)
                    .ok()
                    .flatten()
                    .ok_or_else(|| ("invalid payout fields".to_owned(), "shape"))
            })
            .map_err(|(reason, kind)| {
                let mut label = "Storj".to_owned();
                if urls.len() > 1 {
                    label.push_str(&format!(" node {}", index + 1));
                    if let Ok(url) = url::Url::parse(base) {
                        label.push_str(&format!(" at {}", url.origin().ascii_serialization()));
                    }
                }
                ProviderError {
                    message: format!("{label}: {reason}"),
                    kind: kind.into(),
                }
            })?;
        total_usd += cents / 100.0;
    }

    Ok(Collected {
        platform: "storj".to_owned(),
        balance: (total_usd * 10_000.0).round() / 10_000.0,
        currency: "USD".to_owned(),
        pool_address_hash: String::new(),
        withdrawable_only: false,
        detail: None,
    })
}

/// The dashboard gives the total, including a valid zero after a withdrawal.
/// Carry the API fallback marker through to the per-account history check at save time.
async fn collect_bytelixir_desktop(
    creds: &BTreeMap<String, String>,
    previous_balance: Option<f64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Result<Collected, ProviderError> {
    let kwargs = desktop_to_live_kwargs("bytelixir", creds);
    let session = kwargs.get("session_cookie").cloned().unwrap_or_default();
    if session.is_empty() {
        return Err(ProviderError {
            message: "Bytelixir session cookie is required".to_owned(),
            kind: "auth".to_owned(),
        });
    }

    let ctx = Context {
        previous_balance,
        ..Context::default()
    };
    let out = cashpilot_collectors_live::providers::bytelixir::collect(
        &kwargs, ctx, None, client, overrides,
    )
    .await;

    if out.state == State::Reading {
        return Ok(Collected {
            platform: "bytelixir".to_owned(),
            balance: out.balance.unwrap_or(0.0),
            currency: "USD".to_owned(),
            pool_address_hash: String::new(),
            withdrawable_only: out.warning,
            detail: None,
        });
    }

    Err(output_to_provider_error("bytelixir", out, creds))
}

fn output_to_provider_error(
    slug: &str,
    out: Output,
    creds: &BTreeMap<String, String>,
) -> ProviderError {
    let mut kind = error_kind_str(out.error_kind);
    let mut msg = if out.error.is_empty() {
        format!("{slug} collection failed ({kind})")
    } else {
        out.error
    };

    // Pool transport errors must never expose the payout address and are `transient`.
    if let Some(provider) = pool_provider_label(slug) {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("failed:")
            || lower.contains("connection")
            || lower.contains("timed out")
            || lower.contains("invalid url")
            || lower.contains("dns")
            || out.error_kind == Some(ErrorKind::Transient)
        {
            return ProviderError {
                message: format!("Could not read {provider} balance"),
                kind: "transient".to_owned(),
            };
        }
        // Ocean and SupportXMR public endpoints: 401/403 is unclassified, never `auth`.
        if matches!(slug, "ocean" | "supportxmr") && kind == "auth" {
            kind.clear();
        }
    }

    msg = scrub_credentials(&msg, creds);
    ProviderError { message: msg, kind }
}

impl CollectorRegistry for LiveCollectorRegistry {
    fn supports(&self, slug: &str) -> bool {
        has_reader(slug)
    }

    fn collect<'a>(
        &'a self,
        slug: &'a str,
        creds: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Collected, ProviderError>> {
        let read = async move {
            if !has_reader(slug) {
                return Err(ProviderError {
                    message: format!("No balance reader for {slug}"),
                    kind: String::new(),
                });
            }

            // Special Desktop-native ports first.
            if slug == "mysterium" {
                return collect_mysterium(
                    creds,
                    self.node_reader.as_ref(),
                    &self.client,
                    &self.overrides,
                )
                .await;
            }
            if slug == "idlepay" {
                return collect_idlepay_desktop(creds, &self.client, &self.overrides)
                    .await
                    .0;
            }
            if slug == "storj" {
                return collect_storj_desktop(creds, &self.client, &self.overrides).await;
            }
            if slug == "bytelixir" {
                let prev = self
                    .prev_balance
                    .as_ref()
                    .map(|lookup| lookup(&crate::collect::account_selector(slug, creds)))
                    .transpose()?
                    .flatten();
                return collect_bytelixir_desktop(creds, prev, &self.client, &self.overrides).await;
            }

            // Pre-validate pool regexes before sending any network request.
            validate_pool_creds(slug, creds)?;

            let kwargs = desktop_to_live_kwargs(slug, creds);
            let mut context = Context::default();

            // EarnApp & ProxyRack device-link state tracking.
            let tracked_device = match slug {
                "earnapp" => {
                    let id = fields::first_credential(creds, &["EARNAPP_UUID"]);
                    if !id.is_empty() {
                        self.devices.begin_check(slug, &id, creds);
                        context.device_ids.insert(id.clone());
                        Some(id)
                    } else {
                        None
                    }
                }
                "proxyrack" => {
                    let id = fields::first_credential(creds, &["UUID"]);
                    if !id.is_empty() {
                        self.devices.begin_check(slug, &id, creds);
                        context.device_ids.insert(id.clone());
                        Some(id)
                    } else {
                        None
                    }
                }
                _ => None,
            };

            let out = if slug == "vast-ai" {
                cashpilot_collectors_live::providers::vast::collect(
                    &kwargs,
                    context,
                    None,
                    &self.client,
                    &self.overrides,
                )
                .await
            } else {
                cashpilot_collectors_live::providers::collect(
                    slug,
                    &kwargs,
                    context,
                    None,
                    &self.client,
                    &self.overrides,
                )
                .await
            };

            if out.state == State::Reading {
                if let (Some(id), Some(missing)) = (tracked_device, out.unlinked_devices.as_ref()) {
                    self.devices
                        .end_check(slug, &id, creds, !missing.contains(&id));
                }
                let (pool_hash, _) = fields::pool_address_hash(slug, Some(creds));
                let currency = out
                    .currency
                    .filter(|c| !c.is_empty())
                    .unwrap_or_else(|| default_currency(slug, creds));
                return Ok(Collected {
                    platform: slug.to_owned(),
                    balance: out.balance.unwrap_or(0.0),
                    currency,
                    pool_address_hash: pool_hash,
                    withdrawable_only: false,
                    detail: None,
                });
            }

            Err(output_to_provider_error(slug, out, creds))
        };
        Box::pin(async move {
            let value = cancel.run_until_cancelled(read).await.unwrap_or_else(|| {
                Err(ProviderError {
                    message: "Collection cancelled".into(),
                    kind: "transient".into(),
                })
            })?;
            if !value.balance.is_finite() {
                return Err(ProviderError {
                    message: "Invalid balance".into(),
                    kind: "shape".into(),
                });
            }
            Ok(value)
        })
    }
}

/// The login check accepts an amount by the rule of the reader, so it never refuses a login
/// that the reader can use. A missing amount is no proof of a login.
fn check_shape(slug: &str, v: &serde_json::Value) -> bool {
    let has = |obj: &serde_json::Value, keys: &[&str]| keys.iter().any(|k| obj[*k].is_number());
    match slug {
        "bitping" => number(&v["usdEarnings"]).is_some(),
        "grass" => number(&v["result"]["data"]["totalPoints"]).is_some(),
        "honeygain" => number(&v["data"]["payout"]["usd_cents"]).is_some(),
        "traffmonetizer" => number(&v["data"]["balance"]).is_some(),
        "proxyrack" => proxyrack_amount(&v["data"]["balance"]).is_some(),
        "vast-ai" => {
            let mut found = false;
            for key in ["per_machine", "machine_earnings"] {
                if let Some(rows) = v[key].as_array() {
                    if !rows.iter().all(|r| {
                        has(
                            r,
                            &[
                                "total",
                                "total_earn",
                                "gpu_earn",
                                "sto_earn",
                                "bwu_earn",
                                "bwd_earn",
                            ],
                        )
                    }) {
                        return false;
                    }
                    found = true;
                }
            }
            found
                || has(
                    &v["summary"],
                    &["total_gpu", "total_stor", "total_bwu", "total_bwd"],
                )
                || has(&v["current"], &["total", "balance"])
                || v["total"].is_number()
        }
        _ => false,
    }
}

impl CredentialChecker for LiveCollectorRegistry {
    fn check_credentials<'a>(
        &'a self,
        slug: &'a str,
        creds: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, CheckResult> {
        Box::pin(async move {
            if !is_checkable(slug) {
                return CheckResult::outcome(CHECK_UNSUPPORTED);
            }

            // checkDrops: ProxyRack drops UUID so checking a login never records device state.
            let mut filtered = creds.clone();
            if slug == "proxyrack" {
                filtered.remove("UUID");
            }

            let probe = Arc::new(Mutex::new((0u32, 0u16, false)));
            let seen = probe.clone();
            let service = slug.to_owned();
            let client = self
                .client
                .clone()
                .with_timeout(CHECK_TIMEOUT)
                .single_attempt(move |resp| {
                    let mut p = seen.lock().unwrap_or_else(|e| e.into_inner());
                    p.0 += 1;
                    p.1 = resp.map_or(0, |r| r.status);
                    if let Some(r) = resp
                        && r.path_suffix != "/activeDevices"
                    {
                        p.2 = check_shape(&service, &r.json());
                    }
                });
            let run = async {
                if slug == "idlepay" {
                    let (res, n, status, transport) =
                        collect_idlepay_desktop(&filtered, &client, &self.overrides).await;
                    return classify_check(
                        res.is_ok(),
                        res.as_ref().err().map_or("", |e| &e.kind),
                        n,
                        status,
                        transport,
                    );
                }
                let check = Self::new(client, self.overrides.clone());
                let res = check
                    .collect(slug, &filtered, CancellationToken::new())
                    .await;
                let (n, status, shape) = *probe.lock().unwrap_or_else(|e| e.into_inner());
                if res.is_ok() && !shape {
                    return CHECK_UNEXPECTED;
                }
                classify_check(res.is_ok(), "", n, status, status == 0)
            };
            CheckResult::outcome(
                tokio::time::timeout(CHECK_TIMEOUT, run)
                    .await
                    .unwrap_or(CHECK_UNREACHABLE),
            )
        })
    }
}

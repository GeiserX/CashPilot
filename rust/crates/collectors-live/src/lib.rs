//! Live HTTP collector transport, registry, and all 23 server provider collectors
//! ported at parity from `app/collectors/*.py`.
#![forbid(unsafe_code)]

pub mod providers;
pub mod proxy;
pub mod registry;
pub mod transport;

use std::collections::BTreeMap;

pub use cashpilot_collectors::{Context, ErrorKind, Output, State, status_error};
pub use providers::mysterium::{
    ClaimOutcome, ClaimResult, MysteriumClaimAdapter, NOT_AWARDED, STATUS_CLAIMED, UNKNOWN_STATUS,
};
pub use providers::proxyrack::DeviceRegisterOutcome;
pub use proxy::{ProxyEnv, matches_no_proxy};
pub use registry::{
    COLLECTOR_SLUGS, CredentialLifetime, account_setting, collector_args, collector_kwargs,
    credential_lifetime, durable_alternative, fully_configured_slugs, has_credentials,
    login_changed, login_fingerprint, login_gone_reason,
};
pub use transport::{
    CookieJar, EndpointOverrides, HttpClient, HttpError, HttpResponse, classify_http_error,
    retry_transient,
};

/// Collect one provider using live HTTP requests against its configured endpoints
/// (or local overrides in tests).
pub async fn collect_one(
    slug: &str,
    config: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let (kwargs, missing) = collector_kwargs(slug, config);
    if !missing.is_empty() {
        return Output::unclassified(format!(
            "missing collector config keys: {}",
            missing.join(", ")
        ));
    }
    providers::collect(slug, &kwargs, context, now_unix, client, overrides).await
}

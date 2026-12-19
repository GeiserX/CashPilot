//! Live collector for Mysterium (`app/collectors/mystnodes.py`) and
//! `MysteriumClaimAdapter` (`app/collectors/mysterium_claim.py`, `app/claim_adapters.py`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use http::Method;
use serde_json::{Value, json};

use crate::transport::{EndpointOverrides, HttpClient, HttpResponse};

pub const DEFAULT_BASE: &str = "https://my.mystnodes.com/api/v2";

/// `Outcome.detail` of a status read where the provider says this window was claimed.
pub const STATUS_CLAIMED: &str = "status claimed";
/// `Outcome.detail` when nothing waits: no status, or `awarded` with no amount.
pub const NOT_AWARDED: &str = "not awarded";
/// `Outcome.detail` for a status word this adapter does not know.
pub const UNKNOWN_STATUS: &str = "unknown status";
/// Maximum provider `Retry-After` honoured (`app/claims.py:RETRY_AFTER_MAX = 31 days`).
pub const RETRY_AFTER_MAX_SECS: f64 = 31.0 * 86_400.0;

const CHALLENGE_MARKERS: &[&str] = &[
    "captcha",
    "hcaptcha",
    "recaptcha",
    "turnstile",
    "cf-chl",
    "challenge-platform",
    "verify you are human",
    "are you a robot",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimResult {
    Claimed,
    NotDue,
    Due,
    Captcha,
    RateLimited,
    Auth,
    Error,
}

impl ClaimResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claimed => "claimed",
            Self::NotDue => "not_due",
            Self::Due => "due",
            Self::Captcha => "captcha",
            Self::RateLimited => "rate_limited",
            Self::Auth => "auth",
            Self::Error => "error",
        }
    }
}

/// Port of `app/claim_adapters.py:Outcome`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimOutcome {
    pub result: ClaimResult,
    pub amount: Option<f64>,
    pub currency: Option<&'static str>,
    pub detail: String,
    pub retry_after: Option<f64>,
    pub posts: Option<u32>,
}

impl ClaimOutcome {
    pub fn new(result: ClaimResult) -> Self {
        Self {
            result,
            amount: None,
            currency: None,
            detail: String::new(),
            retry_after: None,
            posts: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn with_retry_after(mut self, retry_after: Option<f64>) -> Self {
        self.retry_after = retry_after;
        self
    }

    pub fn with_posts(mut self, posts: u32) -> Self {
        self.posts = Some(posts);
        self
    }
}

fn is_html(resp: &HttpResponse) -> bool {
    resp.header("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"))
}

/// Port of `app/claim_adapters.py:is_challenge`.
pub fn is_challenge(resp: &HttpResponse) -> bool {
    if resp
        .header("cf-mitigated")
        .is_some_and(|v| v.eq_ignore_ascii_case("challenge"))
    {
        return true;
    }
    if resp.status < 400 && !is_html(resp) {
        return false;
    }
    let text = resp.text();
    let sample: String = text.chars().take(20_000).collect();
    let lower = sample.to_lowercase();
    CHALLENGE_MARKERS.iter().any(|m| lower.contains(m))
}

/// Port of `app/claim_adapters.py:_retry_after` (delta-seconds, capped at 31 days).
pub fn parse_retry_after(resp: &HttpResponse) -> Option<f64> {
    let raw = resp.header("retry-after")?.trim();
    if raw.is_empty() {
        return None;
    }
    let value = raw.parse::<f64>().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(value.min(RETRY_AFTER_MAX_SECS))
}

/// Port of `app/claim_adapters.py:classify`.
pub fn classify_claim_response(resp: &HttpResponse) -> Option<ClaimOutcome> {
    if is_challenge(resp) {
        return Some(
            ClaimOutcome::new(ClaimResult::Captcha)
                .with_detail(format!("HTTP {} challenge", resp.status)),
        );
    }
    if resp.status == 429 {
        return Some(
            ClaimOutcome::new(ClaimResult::RateLimited)
                .with_detail("HTTP 429")
                .with_retry_after(parse_retry_after(resp)),
        );
    }
    if resp.status == 401 {
        return Some(ClaimOutcome::new(ClaimResult::Auth).with_detail("HTTP 401"));
    }
    if resp.status >= 400 {
        return Some(
            ClaimOutcome::new(ClaimResult::Error)
                .with_detail(format!("HTTP {}", resp.status))
                .with_retry_after(parse_retry_after(resp)),
        );
    }
    None
}

fn parse_amount(val: Option<&Value>) -> f64 {
    match val {
        None | Some(Value::Null) => 0.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            if s.is_empty() {
                0.0
            } else {
                s.trim().parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => f64::NAN,
    }
}

/// Port of `app/collectors/mysterium_claim.py:MysteriumClaimAdapter`.
pub struct MysteriumClaimAdapter {
    pub email: String,
    pub password: String,
    posts: AtomicU32,
}

impl MysteriumClaimAdapter {
    pub fn new(email: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            email: email.into(),
            password: password.into(),
            posts: AtomicU32::new(0),
        }
    }

    pub fn posts_sent(&self) -> u32 {
        self.posts.load(Ordering::Relaxed)
    }

    async fn login_for_claim(
        &self,
        base: &str,
        client: &HttpClient,
    ) -> Result<(String, String), ClaimOutcome> {
        let resp = client
            .post_json(
                &format!("{base}/auth/login"),
                &[],
                &json!({"email": self.email, "password": self.password}),
                None,
            )
            .await
            .map_err(|_| ClaimOutcome::new(ClaimResult::Error).with_detail("NetworkError"))?;
        if let Some(mut failed) = classify_claim_response(&resp) {
            if failed.result == ClaimResult::Error && resp.status == 403 {
                failed = ClaimOutcome::new(ClaimResult::Auth).with_detail("HTTP 403 at sign-in");
            }
            return Err(failed);
        }
        if !(200..300).contains(&resp.status) {
            return Err(
                ClaimOutcome::new(ClaimResult::Error).with_detail(format!("HTTP {}", resp.status))
            );
        }
        let data = resp.json();
        let access = data
            .get("accessToken")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let refresh = data
            .get("refreshToken")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        if access.is_empty() {
            return Err(ClaimOutcome::new(ClaimResult::Error).with_detail("unexpected answer"));
        }
        Ok((access, refresh))
    }

    async fn request_with_refresh(
        &self,
        method: Method,
        path: &str,
        client: &HttpClient,
        overrides: &EndpointOverrides,
    ) -> Result<HttpResponse, ClaimOutcome> {
        let base = overrides.resolve("mysterium", DEFAULT_BASE);
        let (access, refresh) = self.login_for_claim(base, client).await?;
        let url = format!("{base}{path}");
        let auth = format!("Bearer {access}");
        let is_post = method == Method::POST;
        if is_post {
            // Counted before it goes: a POST that timed out may still have landed.
            self.posts.fetch_add(1, Ordering::Relaxed);
        }
        let mut resp = client
            .send(
                method.clone(),
                &url,
                &[("Authorization", auth.as_str())],
                None,
                None,
                false,
            )
            .await
            .map_err(|_| ClaimOutcome::new(ClaimResult::Error).with_detail("NetworkError"))?;
        if resp.status == 401
            && !is_challenge(&resp)
            && let Some(fresh) = refresh_token(base, &refresh, client).await
        {
            let auth2 = format!("Bearer {fresh}");
            if is_post {
                self.posts.fetch_add(1, Ordering::Relaxed);
            }
            resp = client
                .send(
                    method,
                    &url,
                    &[("Authorization", auth2.as_str())],
                    None,
                    None,
                    false,
                )
                .await
                .map_err(|_| ClaimOutcome::new(ClaimResult::Error).with_detail("NetworkError"))?;
        }
        Ok(resp)
    }

    /// Port of `MysteriumClaimAdapter.status` (`GET /reward-program/reward`).
    pub async fn status(&self, client: &HttpClient, overrides: &EndpointOverrides) -> ClaimOutcome {
        let resp = match self
            .request_with_refresh(Method::GET, "/reward-program/reward", client, overrides)
            .await
        {
            Ok(r) => r,
            Err(outcome) => return outcome,
        };
        if let Some(failed) = classify_claim_response(&resp) {
            return failed;
        }
        if !(200..300).contains(&resp.status) {
            return ClaimOutcome::new(ClaimResult::Error)
                .with_detail(format!("HTTP {}", resp.status));
        }
        let Ok(data) = serde_json::from_slice::<Value>(&resp.body) else {
            return ClaimOutcome::new(ClaimResult::Error).with_detail("unexpected answer");
        };
        let Some(obj) = data.as_object() else {
            return ClaimOutcome::new(ClaimResult::NotDue);
        };
        let status = obj
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_lowercase();
        if status == "claimed" {
            return ClaimOutcome::new(ClaimResult::NotDue).with_detail(STATUS_CLAIMED);
        }
        if status == "awarded" {
            let amount = parse_amount(obj.get("amount"));
            if !amount.is_finite() || amount < 0.0 {
                return ClaimOutcome::new(ClaimResult::Error).with_detail("unexpected answer");
            }
            if amount > 0.0 {
                return ClaimOutcome {
                    result: ClaimResult::Due,
                    amount: Some(amount),
                    currency: Some("MYST"),
                    detail: String::new(),
                    retry_after: None,
                    posts: None,
                };
            }
        }
        let detail = if matches!(
            status.as_str(),
            "" | "awarded" | "none" | "pending" | "not_awarded"
        ) {
            NOT_AWARDED
        } else {
            UNKNOWN_STATUS
        };
        ClaimOutcome::new(ClaimResult::NotDue).with_detail(detail)
    }

    /// Port of `MysteriumClaimAdapter.claim` (`POST /reward-program/reward/claim`).
    pub async fn claim(&self, client: &HttpClient, overrides: &EndpointOverrides) -> ClaimOutcome {
        self.posts.store(0, Ordering::Relaxed);
        let outcome = self.claim_inner(client, overrides).await;
        outcome.with_posts(self.posts.load(Ordering::Relaxed))
    }

    async fn claim_inner(
        &self,
        client: &HttpClient,
        overrides: &EndpointOverrides,
    ) -> ClaimOutcome {
        let before = self.status(client, overrides).await;
        if before.result != ClaimResult::Due {
            return before;
        }
        let resp = match self
            .request_with_refresh(
                Method::POST,
                "/reward-program/reward/claim",
                client,
                overrides,
            )
            .await
        {
            Ok(r) => r,
            Err(outcome) => return outcome,
        };
        if let Some(failed) = classify_claim_response(&resp) {
            return failed;
        }
        let claimed = ClaimOutcome {
            result: ClaimResult::Claimed,
            amount: before.amount,
            currency: before.currency,
            detail: String::new(),
            retry_after: None,
            posts: None,
        };
        if !(200..300).contains(&resp.status) {
            return ClaimOutcome::new(ClaimResult::Error)
                .with_detail(format!("HTTP {}", resp.status));
        }
        if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&resp.body)
            && map
                .get("txHash")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
        {
            return claimed;
        }
        // Any other 2xx proves nothing. Ask the provider: only its own
        // "claimed" closes the window, so a reward is never written off unpaid.
        let after = self.status(client, overrides).await;
        if after.result == ClaimResult::NotDue && after.detail == STATUS_CLAIMED {
            return claimed;
        }
        if matches!(
            after.result,
            ClaimResult::Captcha
                | ClaimResult::RateLimited
                | ClaimResult::Auth
                | ClaimResult::Error
        ) {
            return after;
        }
        ClaimOutcome::new(ClaimResult::Error).with_detail("unexpected answer")
    }
}

async fn authenticate(
    base: &str,
    email: &str,
    password: &str,
    client: &HttpClient,
) -> Result<(String, String), Box<Output>> {
    let resp = client
        .post_json(
            &format!("{base}/auth/login"),
            &[],
            &json!({"email": email, "password": password}),
            None,
        )
        .await
        .map_err(|e| Box::new(e.into_output("Mysterium login failed")))?;
    if matches!(resp.status, 400 | 401 | 403) {
        return Err(Box::new(Output::error(ErrorKind::Auth)));
    }
    if matches!(resp.status, 429 | 500..=599) {
        return Err(Box::new(Output::error(ErrorKind::Transient)));
    }
    let data = resp.json();
    let access = data
        .get("accessToken")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let refresh = data
        .get("refreshToken")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    if access.is_empty() {
        return Err(Box::new(Output::unclassified(
            "No accessToken in Mysterium login response",
        )));
    }
    Ok((access, refresh))
}

async fn refresh_token(base: &str, refresh: &str, client: &HttpClient) -> Option<String> {
    if refresh.is_empty() {
        return None;
    }
    let resp = client
        .post_json(
            &format!("{base}/auth/refresh"),
            &[],
            &json!({"refreshToken": refresh}),
            None,
        )
        .await
        .ok()?;
    if !(200..=299).contains(&resp.status) {
        return None;
    }
    resp.json()
        .get("accessToken")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let email = kwargs.get("email").map(|s| s.trim()).unwrap_or_default();
    let password = kwargs
        .get("password")
        .map(String::as_str)
        .unwrap_or_default();
    if email.is_empty() || password.is_empty() {
        return Output::error(ErrorKind::Auth);
    }

    let base = overrides.resolve("mysterium", DEFAULT_BASE);
    let (access, refresh) = match authenticate(base, email, password, client).await {
        Ok(tokens) => tokens,
        Err(out) => return *out,
    };

    let url = format!("{base}/node?page=1&itemsPerPage=100");
    let auth = format!("Bearer {access}");
    let first = match client
        .get(&url, &[("Authorization", &auth)], None, false)
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("Mysterium node list failed"),
    };
    let mut responses = vec![first.into_collector_response()];
    if responses[0].status == 401
        && let Some(fresh) = refresh_token(base, &refresh, client).await
    {
        let auth2 = format!("Bearer {fresh}");
        if let Ok(second) = client
            .get(&url, &[("Authorization", &auth2)], None, false)
            .await
        {
            responses.push(second.into_collector_response());
        }
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("mysterium", input).unwrap_or_else(Output::unclassified)
}

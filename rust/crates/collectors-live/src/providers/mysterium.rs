//! Live collector for Mysterium (`app/collectors/mystnodes.py`) and
//! `MysteriumClaimAdapter` (`app/collectors/mysterium_claim.py`, `app/claim_adapters.py`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

use cashpilot_collectors::{Context, ErrorKind, Input, Output, number, parse};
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

/// Parse an HTTP-date (`IMF-fixdate`, e.g. `Wed, 21 Oct 2015 07:28:00 GMT`) into Unix seconds.
fn parse_http_date_unix(raw: &str) -> Option<i64> {
    // Strip optional weekday prefix ("Wed, ").
    let rest = raw
        .split_once(',')
        .map(|(_, r)| r.trim())
        .unwrap_or_else(|| raw.trim());
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() < 4 {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month: i64 = match parts[1].to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    let hms: Vec<&str> = parts[3].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let hour: i64 = hms[0].parse().ok()?;
    let min: i64 = hms[1].parse().ok()?;
    let sec: i64 = hms[2].parse().ok()?;
    if !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse (UTC days since 1970-01-01).
    let y = year.checked_sub(i64::from(month <= 2))?;
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era
        .checked_mul(146_097)?
        .checked_add(doe)?
        .checked_sub(719_468)?;
    days.checked_mul(86_400)?
        .checked_add(hour * 3_600 + min * 60 + sec)
}

/// Port of `app/claim_adapters.py:_retry_after` (delta-seconds or HTTP-date, capped at 31 days).
pub fn parse_retry_after(resp: &HttpResponse) -> Option<f64> {
    parse_retry_after_at(
        resp,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
    )
}

/// Deterministic `Retry-After` parser taking current Unix timestamp in seconds.
pub fn parse_retry_after_at(resp: &HttpResponse, now_unix: f64) -> Option<f64> {
    let raw = resp.header("retry-after")?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(value) = raw.parse::<f64>() {
        if !value.is_finite() || value <= 0.0 {
            return None;
        }
        return Some(value.min(RETRY_AFTER_MAX_SECS));
    }
    let target_unix = parse_http_date_unix(raw)? as f64;
    let delta = target_unix - now_unix;
    if !delta.is_finite() || delta <= 0.0 {
        return None;
    }
    Some(delta.min(RETRY_AFTER_MAX_SECS))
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
                &json!({"email": self.email, "password": self.password, "remember": true}),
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
    if matches!(resp.status, 401 | 403) {
        return Err(Box::new(Output::error(ErrorKind::Auth)));
    }
    if (500..=599).contains(&resp.status) {
        return Err(Box::new(Output::error(ErrorKind::Transient)));
    }
    if !(200..=299).contains(&resp.status) {
        return Err(Box::new(Output::unclassified(format!(
            "HTTP {}",
            resp.status
        ))));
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
        return Output::unclassified("MystNodes email/password not configured");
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

/// Owner-only MystNodes breakdown. An amount that is not known is null.
pub async fn per_node(
    email: &str,
    password: &str,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Vec<Value> {
    let base = overrides.resolve("mysterium", DEFAULT_BASE);
    if email.is_empty() || password.is_empty() {
        return vec![];
    }
    let mut tokens = NodeTokens::default();
    for attempt in 0..=2 {
        match tokens.fetch(base, client, email, password).await {
            Ok(Some(body)) => {
                return body["nodes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(node_view)
                    .collect();
            }
            Err(error) if error.is_transient() && attempt < 2 => {
                tokio::time::sleep(client.retry_backoff() * (1 << attempt)).await;
            }
            _ => break,
        }
    }
    vec![]
}

// _retry wraps the complete login, GET, refresh and GET sequence. An HTTP
// error ends the attempt. Only transport failures spend the two retries.
#[derive(Default)]
struct NodeTokens {
    access: String,
    refresh: String,
}
impl NodeTokens {
    async fn fetch(
        &mut self,
        base: &str,
        client: &HttpClient,
        email: &str,
        password: &str,
    ) -> Result<Option<Value>, crate::HttpError> {
        let url = format!("{base}/node?page=1&itemsPerPage=100");
        for attempt in 0..2 {
            if self.access.is_empty() {
                let resp = client
                    .post_json(
                        &format!("{base}/auth/login"),
                        &[],
                        &json!({"email":email,"password":password,"remember":true}),
                        None,
                    )
                    .await?;
                if !(200..300).contains(&resp.status) {
                    return Ok(None);
                }
                let body = resp.json();
                self.access = body["accessToken"].as_str().unwrap_or_default().to_owned();
                self.refresh = body["refreshToken"].as_str().unwrap_or_default().to_owned();
                if self.access.is_empty() {
                    return Ok(None);
                }
            }
            let resp = client
                .get(
                    &url,
                    &[("Authorization", &format!("Bearer {}", self.access))],
                    None,
                    false,
                )
                .await?;
            if resp.status != 401 || attempt != 0 {
                return Ok((200..300).contains(&resp.status).then(|| resp.json()));
            }
            self.access.clear();
            if !self.refresh.is_empty() {
                let refresh = client
                    .post_json(
                        &format!("{base}/auth/refresh"),
                        &[],
                        &json!({"refreshToken":self.refresh}),
                        None,
                    )
                    .await?;
                if matches!(refresh.status, 401 | 403) {
                    continue;
                }
                if !(200..300).contains(&refresh.status) {
                    return Ok(None);
                }
                let body = refresh.json();
                self.access = body["accessToken"].as_str().unwrap_or_default().to_owned();
                if let Some(token) = body["refreshToken"].as_str() {
                    self.refresh = token.to_owned()
                }
            }
        }
        Ok(None)
    }
}
/// An amount that the provider does not send, or that cannot be read, is null and never 0.
/// The 30-day list has one entry per service, so an empty one is 0.
fn node_view(node: &Value) -> Option<Value> {
    node.as_object()?;
    let round = |n: f64| format!("{n:.6}").parse::<f64>().ok();
    let earned = node["earnings"].as_array().and_then(|entries| {
        let mut entries = entries.iter().map(|e| number(&e["etherAmount"]));
        entries.try_fold(0., |sum, amount| Some(sum + amount?))
    });
    let life = |key: &str| number(&node["lifetimeEarnings"][key]).and_then(round);
    Some(
        json!({"identity":node.get("identity").cloned().unwrap_or(json!("")),"name":node["name"].as_str().unwrap_or(""),
 "local_ip":node.get("localIp").cloned().unwrap_or(json!("")),"online":node["nodeStatus"].get("online").cloned().unwrap_or(json!(false)),
 "country":node["country"].get("code").cloned().unwrap_or(json!("")),"version":node.get("version").cloned().unwrap_or(json!("")),
 "earnings_myst":earned.and_then(round),"lifetime_myst":life("totalEther"),
 "lifetime_settled_myst":life("settledEther"),"lifetime_unsettled_myst":life("unsettledEther")}),
    )
}

/// What a node said about itself wins over the provider's list. `readings` are the stored ones.
pub fn with_node_readings(nodes: &mut [Value], readings: &[Value]) {
    let same = |a: &Value, b: &Value| matches!((a.as_str(), b.as_str()), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
    let round = |n: f64| format!("{n:.6}").parse::<f64>().ok();
    for node in nodes {
        if let Some(own) = readings
            .iter()
            .find(|r| same(&r["node"], &node["identity"]))
            && let (Some(lifetime), Some(balance)) =
                (number(&own["lifetime"]), number(&own["balance"]))
        {
            node["lifetime_myst"] = json!(round(lifetime));
            node["lifetime_unsettled_myst"] = json!(round(balance));
            node["lifetime_settled_myst"] = json!(round(lifetime - balance));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_retry_after_reads_http_date_and_caps_at_31_days() {
        let resp = HttpResponse {
            method: "GET".to_owned(),
            path_suffix: "/api/v1/nodes".to_owned(),
            final_path: "/api/v1/nodes".to_owned(),
            status: 429,
            headers: BTreeMap::from([(
                "retry-after".to_owned(),
                vec!["Wed, 21 Oct 2015 07:30:00 GMT".to_owned()],
            )]),
            body: bytes::Bytes::new(),
        };
        assert_eq!(parse_retry_after_at(&resp, 1_445_412_480.0), Some(120.0));
        assert_eq!(parse_retry_after_at(&resp, 1_445_412_600.0), None);
        assert_eq!(
            parse_retry_after_at(&resp, 1_400_000_000.0),
            Some(RETRY_AFTER_MAX_SECS)
        );
    }

    #[test]
    fn parse_http_date_unix_rejects_overflowing_years_without_panicking() {
        // Valid date control stays unchanged.
        assert_eq!(
            parse_http_date_unix("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        // Huge positive/negative years must return None instead of overflowing.
        assert_eq!(
            parse_http_date_unix("Wed, 21 Oct 99999999999999999 07:28:00 GMT"),
            None
        );
        assert_eq!(
            parse_http_date_unix(&format!("Wed, 21 Oct {} 07:28:00 GMT", i64::MAX)),
            None
        );
        assert_eq!(
            parse_http_date_unix(&format!("Wed, 21 Jan {} 07:28:00 GMT", i64::MIN)),
            None
        );
        let resp = HttpResponse {
            method: "GET".to_owned(),
            path_suffix: "/api/v1/nodes".to_owned(),
            final_path: "/api/v1/nodes".to_owned(),
            status: 429,
            headers: BTreeMap::from([(
                "retry-after".to_owned(),
                vec!["Wed, 21 Oct 99999999999999999 07:28:00 GMT".to_owned()],
            )]),
            body: bytes::Bytes::new(),
        };
        assert_eq!(parse_retry_after_at(&resp, 1_445_412_480.0), None);
    }
}

//! Live collector for Mysterium (`app/collectors/mystnodes.py`) and
//! `MysteriumClaimAdapter` (`app/collectors/mysterium_claim.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://my.mystnodes.com/api/v2";

#[derive(Debug, Clone, PartialEq)]
pub struct ClaimStatus {
    pub due: bool,
    pub amount: Option<f64>,
    pub currency: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaimOutcome {
    pub claimed: bool,
    pub amount: Option<f64>,
    pub currency: &'static str,
    pub detail: String,
}

/// Port of `app/collectors/mysterium_claim.py:MysteriumClaimAdapter`.
pub struct MysteriumClaimAdapter {
    pub email: String,
    pub password: String,
}

impl MysteriumClaimAdapter {
    pub fn new(email: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            email: email.into(),
            password: password.into(),
        }
    }

    pub async fn status(
        &self,
        client: &HttpClient,
        overrides: &EndpointOverrides,
    ) -> Result<ClaimStatus, Box<Output>> {
        let base = overrides.resolve("mysterium", DEFAULT_BASE);
        let (access, _) = authenticate(base, &self.email, &self.password, client).await?;
        let auth = format!("Bearer {access}");
        let resp = client
            .get(
                &format!("{base}/daily-reward"),
                &[("Authorization", &auth)],
                None,
                false,
            )
            .await
            .map_err(|e| {
                Box::new(Output::unclassified(format!(
                    "Mysterium claim status failed: {e}"
                )))
            })?;
        if matches!(resp.status, 401 | 403) {
            return Err(Box::new(Output::error(ErrorKind::Auth)));
        }
        if matches!(resp.status, 429 | 500..=599) {
            return Err(Box::new(Output::error(ErrorKind::Transient)));
        }
        let data = resp.json();
        let status = data
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let amount = data.get("amount").and_then(|v| v.as_f64());
        let due = status == "available" || status == "claimable" || status == "ready";
        Ok(ClaimStatus {
            due,
            amount,
            currency: "MYST",
            detail: status,
        })
    }

    pub async fn claim(
        &self,
        client: &HttpClient,
        overrides: &EndpointOverrides,
    ) -> Result<ClaimOutcome, Box<Output>> {
        let base = overrides.resolve("mysterium", DEFAULT_BASE);
        let (access, _) = authenticate(base, &self.email, &self.password, client).await?;
        let auth = format!("Bearer {access}");
        let resp = client
            .post_json(
                &format!("{base}/daily-reward/claim"),
                &[("Authorization", &auth)],
                &json!({}),
                None,
            )
            .await
            .map_err(|e| {
                Box::new(Output::unclassified(format!(
                    "Mysterium claim POST failed: {e}"
                )))
            })?;
        if matches!(resp.status, 401 | 403) {
            return Err(Box::new(Output::error(ErrorKind::Auth)));
        }
        if matches!(resp.status, 429 | 500..=599) {
            return Err(Box::new(Output::error(ErrorKind::Transient)));
        }
        let data = resp.json();
        let has_tx = data
            .get("txHash")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        let claimed = (200..=299).contains(&resp.status)
            && (has_tx
                || data
                    .get("claimed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false));
        let amount = data.get("amount").and_then(|v| v.as_f64());
        Ok(ClaimOutcome {
            claimed,
            amount,
            currency: "MYST",
            detail: if claimed {
                "claimed".to_owned()
            } else {
                format!("http_{}", resp.status)
            },
        })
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
        .map_err(|e| Box::new(Output::unclassified(format!("Mysterium login failed: {e}"))))?;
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
        Err(e) => return Output::unclassified(format!("Mysterium node list failed: {e}")),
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

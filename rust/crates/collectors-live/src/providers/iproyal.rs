//! Live collector for IPRoyal / Pawns.app (`app/collectors/iproyal.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://api.pawns.app";

async fn login(
    base: &str,
    email: &str,
    password: &str,
    client: &HttpClient,
) -> Result<String, Box<Output>> {
    let url = format!("{base}/api/v1/users/tokens");
    let resp = client
        .post_json(
            &url,
            &[],
            &json!({"email": email, "password": password}),
            None,
        )
        .await
        .map_err(|e| Box::new(e.into_output("IPRoyal login failed")))?;

    if resp.status == 422 {
        let code = resp
            .json()
            .pointer("/error/code")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);
        if code.as_deref() == Some("user_disabled") {
            return Err(Box::new(Output::unclassified(
                "Account disabled by Pawns — contact Pawns support (the password is fine)",
            )));
        }
        return Err(Box::new(Output::with_error(
            ErrorKind::Auth,
            "Login failed — check email/password",
        )));
    }
    if resp.status == 429 {
        return Err(Box::new(Output::with_error(
            ErrorKind::Transient,
            "Pawns rate-limited the login — it will retry on the next run",
        )));
    }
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
    let token = resp
        .json()
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .unwrap_or_default();
    if token.is_empty() {
        return Err(Box::new(Output::unclassified(
            "Login failed — check email/password",
        )));
    }
    Ok(token)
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
        return Output::with_error(ErrorKind::Auth, "Login failed — check email/password");
    }

    let base = overrides.resolve("iproyal", DEFAULT_BASE);
    let token = match login(base, email, password, client).await {
        Ok(t) => t,
        Err(out) => return *out,
    };

    let url = format!("{base}/api/v1/users/me/balance-dashboard");
    let auth = format!("Bearer {token}");
    let first = match client
        .get(&url, &[("Authorization", &auth)], None, false)
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("IPRoyal balance request failed"),
    };
    let mut responses = vec![first.into_collector_response()];
    if responses[0].status == 401 {
        let fresh = match login(base, email, password, client).await {
            Ok(token) => token,
            Err(out) => return *out,
        };
        let auth2 = format!("Bearer {fresh}");
        let second = match client
            .get(&url, &[("Authorization", &auth2)], None, false)
            .await
        {
            Ok(r) => r,
            Err(e) => return e.into_output("IPRoyal balance request failed after a new login"),
        };
        responses.push(second.into_collector_response());
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("iproyal", input).unwrap_or_else(Output::unclassified)
}

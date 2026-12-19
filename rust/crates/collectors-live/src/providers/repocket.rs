//! Live collector for Repocket (`app/collectors/repocket.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_FIREBASE_BASE: &str = "https://identitytoolkit.googleapis.com";
pub const DEFAULT_REFRESH_BASE: &str = "https://securetoken.googleapis.com";
pub const DEFAULT_API_BASE: &str = "https://api.repocket.com";
pub const FIREBASE_KEY: &str = "AIzaSyBJf6hyw47O-5TrAwQszkwvDEh-Ri6q6SU";

async fn authenticate(
    firebase_base: &str,
    email: &str,
    password: &str,
    client: &HttpClient,
) -> Result<(String, String), Box<Output>> {
    let url = format!("{firebase_base}/v1/accounts:signInWithPassword?key={FIREBASE_KEY}");
    let resp = client
        .post_json(
            &url,
            &[],
            &json!({"email": email, "password": password, "returnSecureToken": true}),
            None,
        )
        .await
        .map_err(|e| Box::new(e.into_output("Repocket login failed")))?;
    if matches!(resp.status, 401 | 403) {
        return Err(Box::new(Output::error(ErrorKind::Auth)));
    }
    if matches!(resp.status, 500..=599) {
        return Err(Box::new(Output::error(ErrorKind::Transient)));
    }
    if !(200..=299).contains(&resp.status) {
        return Err(Box::new(Output::unclassified(format!(
            "Repocket login returned HTTP {}",
            resp.status
        ))));
    }
    let body = resp.json();
    let id_token = body
        .get("idToken")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let refresh_token = body
        .get("refreshToken")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    if id_token.is_empty() {
        return Err(Box::new(Output::unclassified(
            "No idToken in Repocket login response",
        )));
    }
    Ok((id_token, refresh_token))
}

async fn refresh(
    refresh_base: &str,
    refresh_token: &str,
    client: &HttpClient,
) -> Result<String, Box<Output>> {
    if refresh_token.is_empty() {
        return Err(Box::new(Output::error(ErrorKind::Auth)));
    }
    let url = format!("{refresh_base}/v1/token?key={FIREBASE_KEY}");
    let resp = client
        .post_form(
            &url,
            &[],
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ],
            None,
        )
        .await
        .map_err(|e| Box::new(e.into_output("Repocket token refresh failed")))?;
    if matches!(resp.status, 401 | 403) {
        return Err(Box::new(Output::error(ErrorKind::Auth)));
    }
    if matches!(resp.status, 500..=599) {
        return Err(Box::new(Output::error(ErrorKind::Transient)));
    }
    if !(200..=299).contains(&resp.status) {
        return Err(Box::new(Output::unclassified(format!(
            "Repocket token refresh returned HTTP {}",
            resp.status
        ))));
    }
    resp.json()
        .get("id_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            Box::new(Output::unclassified(
                "Repocket token refresh sent no id_token",
            ))
        })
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

    let fb_base = overrides.resolve(
        "repocket_firebase",
        overrides.resolve("repocket", DEFAULT_FIREBASE_BASE),
    );
    let ref_base = overrides.resolve(
        "repocket_refresh",
        overrides.resolve("repocket", DEFAULT_REFRESH_BASE),
    );
    let api_base = overrides.resolve("repocket", DEFAULT_API_BASE);

    let (id_token, refresh_token) = match authenticate(fb_base, email, password, client).await {
        Ok(tokens) => tokens,
        Err(out) => return *out,
    };

    let url = format!("{api_base}/api/reports/current");
    let first = match client
        .get_with_retry(&url, &[("Auth-Token", &id_token)], None, false)
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("Repocket balance request failed"),
    };
    let mut responses = vec![first.into_collector_response()];
    if responses[0].status == 401 {
        let fresh = match refresh(ref_base, &refresh_token, client).await {
            Ok(token) => token,
            Err(out) if out.error_kind == Some(ErrorKind::Auth) => {
                match authenticate(fb_base, email, password, client).await {
                    Ok((token, _)) => token,
                    Err(out) => return *out,
                }
            }
            Err(out) => return *out,
        };
        let second = match client
            .get_with_retry(&url, &[("Auth-Token", &fresh)], None, false)
            .await
        {
            Ok(response) => response,
            Err(e) => return e.into_output("Repocket balance request failed after refresh"),
        };
        responses.push(second.into_collector_response());
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("repocket", input).unwrap_or_else(Output::unclassified)
}

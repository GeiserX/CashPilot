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
        .map_err(|e| Box::new(Output::unclassified(format!("Repocket login failed: {e}"))))?;
    if matches!(resp.status, 400 | 401 | 403) {
        return Err(Box::new(Output::error(ErrorKind::Auth)));
    }
    if matches!(resp.status, 429 | 500..=599) {
        return Err(Box::new(Output::error(ErrorKind::Transient)));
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

async fn refresh(refresh_base: &str, refresh_token: &str, client: &HttpClient) -> Option<String> {
    if refresh_token.is_empty() {
        return None;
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
        .ok()?;
    if !(200..=299).contains(&resp.status) {
        return None;
    }
    resp.json()
        .get("id_token")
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
    let auth = format!("Bearer {id_token}");
    let first = match client
        .get(&url, &[("Authorization", &auth)], None, false)
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("Repocket balance request failed: {e}")),
    };
    let mut responses = vec![first.into_collector_response()];
    if responses[0].status == 401
        && let Some(fresh) = refresh(ref_base, &refresh_token, client).await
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
    parse("repocket", input).unwrap_or_else(Output::unclassified)
}

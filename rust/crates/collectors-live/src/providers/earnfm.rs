//! Live collector for Earn.fm (`app/collectors/earnfm.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_SUPABASE_BASE: &str = "https://sb.earn.fm";
pub const DEFAULT_API_BASE: &str = "https://api.earn.fm";
pub const SUPABASE_ANON_KEY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6ImVhcm5mbSIsInJvbGUiOiJhbm9uIn0.earnfm";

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

    let sb_base = overrides.resolve(
        "earnfm_auth",
        overrides.resolve("earnfm", DEFAULT_SUPABASE_BASE),
    );
    let auth_url = format!("{sb_base}/auth/v1/token?grant_type=password");
    let auth_resp = match client
        .post_json(
            &auth_url,
            &[("apikey", SUPABASE_ANON_KEY)],
            &json!({"email": email, "password": password}),
            None,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("Earn.fm login failed: {e}")),
    };
    if matches!(auth_resp.status, 400 | 401 | 403) {
        return Output::error(ErrorKind::Auth);
    }
    if matches!(auth_resp.status, 429 | 500..=599) {
        return Output::error(ErrorKind::Transient);
    }
    let token = auth_resp
        .json()
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .unwrap_or_default();
    if token.is_empty() {
        return Output::unclassified("Earn.fm accepted the login but sent no access token");
    }

    let api_base = overrides.resolve("earnfm", DEFAULT_API_BASE);
    let url = format!("{api_base}/v2/harvester/view_balance");
    let resp = match client
        .get(&url, &[("X-API-Key", &token)], None, false)
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("Earn.fm balance request failed: {e}")),
    };
    let input = Input::new(
        json!({}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("earnfm", input).unwrap_or_else(Output::unclassified)
}

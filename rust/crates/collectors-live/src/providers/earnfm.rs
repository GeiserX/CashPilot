//! Live collector for Earn.fm (`app/collectors/earnfm.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_SUPABASE_BASE: &str = "https://sb.earn.fm";
pub const DEFAULT_API_BASE: &str = "https://api.earn.fm";
pub const SUPABASE_ANON_KEY: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.ewogICJyb2xlIjogImFub24iLAogICJpc3MiOiAic3VwYWJhc2UiLAogICJpYXQiOiAxNjkyNjU1MjAwLAogICJleHAiOiAxODUwNTA4MDAwCn0.jp-Uj5ro0jj7MHnlE8HHZRsZAFOI1d_T9n_9tnE09vM";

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
        return Output::unclassified(
            "No credentials configured — enter Earn.fm email and password",
        );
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
        Err(e) => return e.into_output("Earn.fm login failed"),
    };
    if auth_resp.status == 400 {
        return Output::with_error(
            ErrorKind::Auth,
            "Invalid credentials — check Earn.fm email/password in Settings",
        );
    }
    if matches!(auth_resp.status, 401 | 403) {
        return Output::error(ErrorKind::Auth);
    }
    if (500..=599).contains(&auth_resp.status) {
        return Output::error(ErrorKind::Transient);
    }
    if !(200..=299).contains(&auth_resp.status) {
        return Output::unclassified(format!("HTTP {}", auth_resp.status));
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
        .get_with_retry(&url, &[("X-API-Key", &token)], None, false)
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("Earn.fm balance request failed"),
    };
    let input = Input::new(
        json!({}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("earnfm", input).unwrap_or_else(Output::unclassified)
}

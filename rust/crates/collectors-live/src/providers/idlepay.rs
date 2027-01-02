//! Live collector for IdlePay (`app/collectors/idlepay.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{CookieJar, EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://app.idlepay.io";
const CSRF_COOKIE: &str = "ipaycsrf";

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
            "No credentials configured — enter the IdlePay email and password",
        );
    }

    let jar = CookieJar::new();
    let base = overrides.resolve("idlepay", DEFAULT_BASE);
    let login_page = match client
        .get(&format!("{base}/auth/login"), &[], Some(&jar), true)
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("IdlePay login page failed"),
    };
    match login_page.status {
        200..=299 => {}
        401 | 403 => return Output::error(ErrorKind::Auth),
        500..=599 => return Output::error(ErrorKind::Transient),
        status => return Output::unclassified(format!("HTTP {status}")),
    }
    let Some(csrf) = jar.get_for_url(base, CSRF_COOKIE) else {
        return Output::error(ErrorKind::Shape);
    };

    let referer = format!("{base}/auth/login");
    let sign_in = match client
        .post_json(
            &format!("{base}/api/auth/login"),
            &[
                ("X-CSRF-Token", csrf.as_str()),
                ("Origin", base),
                ("Referer", referer.as_str()),
            ],
            &json!({"email": email, "password": password}),
            Some(&jar),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("IdlePay sign-in failed: {e}")),
    };
    if sign_in.status == 401 {
        return Output::with_error(
            ErrorKind::Auth,
            "Invalid credentials — check the IdlePay email and password in Settings",
        );
    }
    if sign_in.status == 400 {
        let body = sign_in.json();
        let msg = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if msg.contains("verification") {
            return Output::with_error(
                ErrorKind::Shape,
                "IdlePay blocked the automatic sign-in with a verification check, so CashPilot Club can't read the balance. Your email and password are not the problem.",
            );
        }
        return Output::unclassified("HTTP 400");
    }
    if sign_in.status == 403 {
        return Output::with_error(ErrorKind::Shape, "IdlePay refused the sign-in (HTTP 403)");
    }
    if (500..=599).contains(&sign_in.status) {
        return Output::error(ErrorKind::Transient);
    }
    if !(200..=299).contains(&sign_in.status) {
        return Output::unclassified(format!("HTTP {}", sign_in.status));
    }

    let overview = match client
        .get(
            &format!("{base}/api/overview"),
            &[
                ("X-CSRF-Token", csrf.as_str()),
                ("Origin", base),
                ("Referer", base),
            ],
            Some(&jar),
            false,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("IdlePay overview failed: {e}")),
    };

    let input = Input::new(
        json!({}),
        now_unix,
        context,
        vec![overview.into_collector_response()],
    );
    parse("idlepay", input).unwrap_or_else(Output::unclassified)
}

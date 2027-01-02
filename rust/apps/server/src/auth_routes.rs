//! Real SQLite-backed `/login`, `/logout`, `/register`, and `/onboarding` routes.
use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, Extension, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_pages_api::layout::RegisterHeading;
use cashpilot_server_auth::{
    AuthState, DUMMY_HASH, Principal, RequestBasePath, Role, client_ip, ct_eq_secret,
    hash_password, is_private_or_loopback, is_same_origin, parse_client_ip, verify_password,
};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    captcha,
    metadata_routes::{t_detail, tr},
};

/// Buffered safety cap for login requests. 3.x has no total-body cap, so this
/// is documented as a deviation while keeping anonymous request memory bounded.
pub(crate) const LOGIN_BODY_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct LoginQuery {
    next: Option<String>,
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
    #[serde(default)]
    next: String,
    // The CAPTCHA widgets' token fields (app/captcha.py `response_field`).
    #[serde(default, rename = "cf-turnstile-response")]
    turnstile_response: Option<String>,
    #[serde(default, rename = "h-captcha-response")]
    hcaptcha_response: Option<String>,
    #[serde(default, rename = "g-recaptcha-response")]
    recaptcha_response: Option<String>,
}

impl LoginForm {
    /// The token in the configured provider's own field, as 3.x
    /// `form.get(cfg.provider.response_field)`.
    fn captcha_token(&self, provider: &captcha::Provider) -> Option<&str> {
        match provider.response_field {
            "cf-turnstile-response" => self.turnstile_response.as_deref(),
            "h-captcha-response" => self.hcaptcha_response.as_deref(),
            "g-recaptcha-response" => self.recaptcha_response.as_deref(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum RawField {
    Text(String),
    File,
}

#[derive(Default)]
struct RawLoginFields {
    username: Option<RawField>,
    password: Option<RawField>,
    password_confirm: Option<RawField>,
    setup_token: Option<RawField>,
    next: Option<RawField>,
    turnstile_response: Option<RawField>,
    hcaptcha_response: Option<RawField>,
    recaptcha_response: Option<RawField>,
}

impl RawLoginFields {
    fn set_text(&mut self, name: &str, value: String) {
        let slot = match name {
            "username" => &mut self.username,
            "password" => &mut self.password,
            "password_confirm" => &mut self.password_confirm,
            "setup_token" => &mut self.setup_token,
            "next" => &mut self.next,
            "cf-turnstile-response" => &mut self.turnstile_response,
            "h-captcha-response" => &mut self.hcaptcha_response,
            "g-recaptcha-response" => &mut self.recaptcha_response,
            _ => return,
        };
        *slot = Some(RawField::Text(value));
    }

    fn set_file(&mut self, name: &str) {
        let slot = match name {
            "username" => &mut self.username,
            "password" => &mut self.password,
            "password_confirm" => &mut self.password_confirm,
            "setup_token" => &mut self.setup_token,
            "next" => &mut self.next,
            "cf-turnstile-response" => &mut self.turnstile_response,
            "h-captcha-response" => &mut self.hcaptcha_response,
            "g-recaptcha-response" => &mut self.recaptcha_response,
            _ => return,
        };
        *slot = Some(RawField::File);
    }

    #[allow(clippy::result_large_err)]
    fn into_login_form(self) -> Result<LoginForm, Response> {
        let mut errors = Vec::new();
        let text = |field: Option<RawField>, name: &str, errors: &mut Vec<Value>| match field {
            Some(RawField::Text(value)) if !value.is_empty() => Some(value),
            Some(RawField::File) => {
                errors.push(json!({
                    "type": "string_type",
                    "loc": ["body", name],
                    "msg": "Input should be a valid string",
                    "input": null,
                }));
                None
            }
            _ => {
                errors.push(json!({
                    "type": "missing",
                    "loc": ["body", name],
                    "msg": "Field required",
                    "input": null,
                }));
                None
            }
        };
        let username = text(self.username, "username", &mut errors).unwrap_or_default();
        let password = text(self.password, "password", &mut errors).unwrap_or_default();
        if matches!(self.next, Some(RawField::File)) {
            errors.push(json!({
                "type": "string_type",
                "loc": ["body", "next"],
                "msg": "Input should be a valid string",
                "input": null,
            }));
        }
        if !errors.is_empty() {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": errors })),
            )
                .into_response());
        }
        let optional_text = |field: Option<RawField>| match field {
            Some(RawField::Text(value)) => Some(value),
            _ => None,
        };
        Ok(LoginForm {
            username,
            password,
            next: optional_text(self.next).unwrap_or_default(),
            turnstile_response: optional_text(self.turnstile_response),
            hcaptcha_response: optional_text(self.hcaptcha_response),
            recaptcha_response: optional_text(self.recaptcha_response),
        })
    }

    #[allow(clippy::result_large_err)]
    fn into_register_form(self) -> Result<RegisterForm, Response> {
        let mut errors = Vec::new();
        let required = |field: Option<RawField>, name: &str, errors: &mut Vec<Value>| match field {
            Some(RawField::Text(value)) if !value.is_empty() => Some(value),
            Some(RawField::File) => {
                errors.push(json!({
                    "type": "string_type",
                    "loc": ["body", name],
                    "msg": "Input should be a valid string",
                    "input": null,
                }));
                None
            }
            _ => {
                errors.push(json!({
                    "type": "missing",
                    "loc": ["body", name],
                    "msg": "Field required",
                    "input": null,
                }));
                None
            }
        };
        let username = required(self.username, "username", &mut errors).unwrap_or_default();
        let password = required(self.password, "password", &mut errors).unwrap_or_default();
        let password_confirm =
            required(self.password_confirm, "password_confirm", &mut errors).unwrap_or_default();
        if matches!(self.setup_token, Some(RawField::File)) {
            errors.push(json!({
                "type": "string_type",
                "loc": ["body", "setup_token"],
                "msg": "Input should be a valid string",
                "input": null,
            }));
        }
        if !errors.is_empty() {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": errors })),
            )
                .into_response());
        }
        let setup_token = match self.setup_token {
            Some(RawField::Text(value)) => value,
            _ => String::new(),
        };
        Ok(RegisterForm {
            username,
            password,
            password_confirm,
            setup_token,
        })
    }
}

fn bad_multipart_body() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "detail": "There was an error parsing the body" })),
    )
        .into_response()
}

fn bad_multipart_detail(detail: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response()
}

fn login_media_type(headers: &HeaderMap) -> String {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(header_parts)
        .and_then(|parts| parts.first().map(|part| part.trim().to_ascii_lowercase()))
        .unwrap_or_default()
}

/// Split a MIME header's semicolon-delimited parameters, retaining semicolons in quotes.
fn header_parts(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (i, &byte) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
        } else if quoted && byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            quoted = !quoted;
        } else if byte == b';' && !quoted {
            parts.push(&value[start..i]);
            start = i + 1;
        }
    }
    parts.push(&value[start..]);
    parts
}

fn extract_header_param(header_val: &str, target: &str) -> Option<String> {
    for part in header_parts(header_val).into_iter().skip(1) {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case(target) {
            continue;
        }
        let value = value.trim();
        let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            let inner = &value[1..value.len() - 1];
            let mut out = String::with_capacity(inner.len());
            let mut escaped = false;
            for ch in inner.chars() {
                if escaped {
                    out.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else {
                    out.push(ch);
                }
            }
            if escaped {
                out.push('\\');
            }
            out
        } else {
            value.to_owned()
        };
        return Some(value);
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    find_subslice(buf, b"\r\n\r\n")
}

fn latin1(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(value) => value.to_owned(),
        Err(_) => bytes.iter().map(|&byte| char::from(byte)).collect(),
    }
}

#[allow(clippy::result_large_err)]
fn parse_multipart_login(body: &[u8], boundary: &str) -> Result<RawLoginFields, Response> {
    // Starlette accepts an empty/truncated stream as a parsed form and lets FastAPI
    // report the required-field 422. A non-empty preamble or malformed first boundary is 400.
    if body.is_empty() {
        return Ok(RawLoginFields::default());
    }
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    if !body.starts_with(delimiter) {
        return Err(bad_multipart_body());
    }
    let mut rest = &body[delimiter.len()..];
    let mut fields = RawLoginFields::default();
    let mut field_count = 0usize;
    let mut file_count = 0usize;

    loop {
        if rest.starts_with(b"--") {
            // Closing delimiter, with optional CRLF and arbitrary epilogue.
            return Ok(fields);
        }
        let Some(stripped) = rest.strip_prefix(b"\r\n") else {
            return Err(bad_multipart_body());
        };
        rest = stripped;

        let Some(hdr_end) = find_header_end(rest) else {
            // python-multipart emits fields already completed before EOF.
            return Ok(fields);
        };
        let hdr_bytes = &rest[..hdr_end];
        rest = &rest[hdr_end + 4..];
        let hdr_text = std::str::from_utf8(hdr_bytes).map_err(|_| bad_multipart_body())?;
        let mut disposition: Option<&str> = None;
        for line in hdr_text.split("\r\n") {
            let Some((key, value)) = line.split_once(':') else {
                return Err(bad_multipart_body());
            };
            if key.trim().eq_ignore_ascii_case("content-disposition") {
                disposition = Some(value);
            }
        }
        if hdr_bytes
            .split(|&byte| byte == b'\r' || byte == b'\n')
            .any(|line| line.len() > 4224)
            || hdr_text.split("\r\n").count() > 8
        {
            return Err(bad_multipart_body());
        }
        let Some(disposition) = disposition else {
            return Err(bad_multipart_detail(
                "The Content-Disposition header field \"name\" must be provided.",
            ));
        };
        let Some(name) = extract_header_param(disposition, "name") else {
            return Err(bad_multipart_detail(
                "The Content-Disposition header field \"name\" must be provided.",
            ));
        };
        let is_file = extract_header_param(disposition, "filename").is_some();
        if is_file {
            file_count += 1;
            if file_count > 1000 {
                return Err(bad_multipart_detail(
                    "Too many files. Maximum number of files is 1000.",
                ));
            }
        } else {
            field_count += 1;
            if field_count > 1000 {
                return Err(bad_multipart_detail(
                    "Too many fields. Maximum number of fields is 1000.",
                ));
            }
        }

        let marker = [&b"\r\n"[..], delimiter].concat();
        let mut search_from = 0;
        let pos = loop {
            let Some(relative) = find_subslice(&rest[search_from..], &marker) else {
                // python-multipart discards an unclosed trailing part at EOF.
                if !is_file && rest.len() > 1024 * 1024 {
                    return Err(bad_multipart_detail(
                        "Part exceeded maximum size of 1024KB.",
                    ));
                }
                return Ok(fields);
            };
            let candidate = search_from + relative;
            let after = candidate + marker.len();
            if rest[after..].starts_with(b"--") || rest[after..].starts_with(b"\r\n") {
                break candidate;
            }
            search_from = candidate + marker.len();
        };
        let value = &rest[..pos];
        if !is_file && value.len() > 1024 * 1024 {
            return Err(bad_multipart_detail(
                "Part exceeded maximum size of 1024KB.",
            ));
        }
        if is_file {
            fields.set_file(&name);
        } else {
            fields.set_text(&name, latin1(value));
        }
        rest = &rest[pos + marker.len()..];
        if rest.starts_with(b"--") {
            return Ok(fields);
        }
        if !rest.starts_with(b"\r\n") {
            return Err(bad_multipart_body());
        }
    }
}

/// Parse `POST /login` matching FastAPI `Form(...)` (`app/routers/auth.py:126-132`).
#[allow(clippy::result_large_err)]
fn parse_raw_auth_fields(headers: &HeaderMap, body: &[u8]) -> Result<RawLoginFields, Response> {
    let ct_raw = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let media_type = login_media_type(headers);

    let mut fields = RawLoginFields::default();
    if media_type == "application/x-www-form-urlencoded" {
        let mut field_count = 0usize;
        for segment in body.split(|&b| b == b'&') {
            if segment.is_empty() {
                continue;
            }
            let size = match segment.iter().position(|&b| b == b'=') {
                Some(_) => segment.len() - 1,
                None => segment.len(),
            };
            if size > 1024 * 1024 {
                return Err(bad_multipart_detail(
                    "Field exceeded maximum size of 1024KB.",
                ));
            }
            field_count += 1;
            if field_count > 1000 {
                return Err(bad_multipart_detail(
                    "Too many fields. Maximum number of fields is 1000.",
                ));
            }
        }
        for (k, v) in url::form_urlencoded::parse(body) {
            fields.set_text(&k, v.into_owned());
        }
    } else if media_type == "multipart/form-data" {
        let boundary = match extract_header_param(ct_raw, "boundary") {
            Some(boundary) if !boundary.is_empty() => boundary,
            Some(_) if body.is_empty() => return Ok(fields),
            Some(_) => return Err(bad_multipart_body()),
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "detail": "Missing boundary in multipart." })),
                )
                    .into_response());
            }
        };
        fields = parse_multipart_login(body, &boundary)?;
    }
    Ok(fields)
}

#[allow(clippy::result_large_err)]
fn parse_login_form(headers: &HeaderMap, body: &[u8]) -> Result<LoginForm, Response> {
    parse_raw_auth_fields(headers, body)?.into_login_form()
}

#[allow(clippy::result_large_err)]
fn parse_register_form(headers: &HeaderMap, body: &[u8]) -> Result<RegisterForm, Response> {
    parse_raw_auth_fields(headers, body)?.into_register_form()
}

struct RegisterForm {
    username: String,
    password: String,
    password_confirm: String,
    setup_token: String,
}

const NO_RETURN_TO: [&str; 4] = ["/login", "/logout", "/register", "/onboarding"];

fn names_another_site(value: &str) -> bool {
    !value.starts_with('/')
        || value.starts_with("//")
        || value.contains('\\')
        || value.bytes().any(|b| b < 0x20 || b == 0x7F)
}

fn safe_next(value: Option<&str>) -> Option<String> {
    let raw = value?.trim();
    if raw.is_empty() || raw.len() > 512 {
        return None;
    }
    if names_another_site(raw) {
        return None;
    }
    let decoded = percent_decode(raw);
    if names_another_site(&decoded) {
        return None;
    }
    let path_part = raw.split('?').next().unwrap_or(raw);
    if NO_RETURN_TO
        .iter()
        .any(|p| path_part == *p || path_part.starts_with(&format!("{p}/")))
    {
        return None;
    }
    Some(raw.to_owned())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn render_login_page(
    headers: &HeaderMap,
    prefix: &str,
    status: StatusCode,
    error: &str,
    username: &str,
    next_path: Option<&str>,
) -> Response {
    let fixture = json!({"base_path": prefix, "version": crate::store_bridge::release().display});
    let layout = cashpilot_pages_api::layout::Layout::new(headers, &fixture, "");
    let config = captcha::installed();
    // Only pass the public widget settings to the template.
    let widget = config.as_ref().map(|cfg| {
        json!({
            "site_key": cfg.site_key,
            "provider": {
                "widget_class": cfg.provider.widget_class,
                "script_url": cfg.provider.script_url,
            },
        })
    });
    let mut response = layout.login(error, username, next_path, widget.unwrap_or(Value::Null));
    if response.status().is_success() {
        *response.status_mut() = status;
        if let Some(cfg) = config {
            response.extensions_mut().insert(cfg.provider);
        }
    }
    response
}

fn render_register_page(
    headers: &HeaderMap,
    prefix: &str,
    status: StatusCode,
    is_first: bool,
    heading: RegisterHeading,
    error: &str,
    setup_token_val: &str,
) -> Response {
    let fixture = json!({"base_path": prefix, "version": crate::store_bridge::release().display});
    let layout = cashpilot_pages_api::layout::Layout::new(headers, &fixture, "");
    let mut response = layout.register(is_first, heading, error, setup_token_val);
    if response.status().is_success() {
        *response.status_mut() = status;
    }
    response
}

/// First-run setup opens only when the database answered that there are no users.
/// A failed read is a 500.
fn has_any_users(auth: &AuthState) -> Result<bool, Response> {
    auth.store
        .with_connection(|conn| {
            conn.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// First-run setup is for a visitor on a private network.
fn require_private_network(headers: &HeaderMap, ip_str: Option<&str>) -> Result<(), Response> {
    let Some(raw) = ip_str else {
        return Ok(());
    };
    if !parse_client_ip(raw).is_some_and(is_private_or_loopback) {
        return Err(t_detail(
            headers,
            StatusCode::FORBIDDEN,
            "api.first_run_setup_only_allowed",
            &json!({}),
        ));
    }
    Ok(())
}

fn redirect(location: &str) -> Response {
    let mut resp = StatusCode::SEE_OTHER.into_response();
    // A header value holds ASCII only, and a return path can have other letters.
    let mut ascii = String::with_capacity(location.len());
    for byte in location.bytes() {
        if byte.is_ascii() {
            ascii.push(char::from(byte));
        } else {
            ascii.push_str(&format!("%{byte:02X}"));
        }
    }
    if let Ok(val) = HeaderValue::from_str(&ascii) {
        resp.headers_mut().insert(header::LOCATION, val);
    }
    resp
}

pub(crate) fn routes(auth: Arc<AuthState>) -> Router {
    Router::new()
        .route("/login", get(get_login).post(post_login))
        .route("/logout", post(post_logout))
        .route("/register", get(get_register).post(post_register))
        .route("/onboarding", get(get_onboarding))
        .with_state(auth)
}

async fn get_login(
    State(auth): State<Arc<AuthState>>,
    Query(query): Query<LoginQuery>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    base: Option<Extension<RequestBasePath>>,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    let has_users = match has_any_users(&auth) {
        Ok(has) => has,
        Err(resp) => return resp,
    };
    if !has_users {
        return redirect(&format!("{prefix}/onboarding"));
    }
    let back = safe_next(query.next.as_deref());
    if principal.is_some() {
        let dest = back.as_deref().unwrap_or("/");
        return redirect(&format!("{prefix}{dest}"));
    }
    render_login_page(&headers, &prefix, StatusCode::OK, "", "", back.as_deref())
}

async fn post_login(
    State(auth): State<Arc<AuthState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    base: Option<Extension<RequestBasePath>>,
    body: Body,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    let peer = connect_info.map(|ci| ci.0.0);
    if !is_same_origin(&headers) {
        return t_detail(
            &headers,
            StatusCode::FORBIDDEN,
            "api.cross_site_request_refused",
            &json!({}),
        );
    }
    if !matches!(
        login_media_type(&headers).as_str(),
        "application/x-www-form-urlencoded" | "multipart/form-data"
    ) {
        return match parse_login_form(&headers, &[]) {
            Ok(_) => unreachable!("empty unsupported form must reject"),
            Err(response) => response,
        };
    }
    let body = match to_bytes(body, LOGIN_BODY_LIMIT).await {
        Ok(body) => body,
        Err(_) => return bad_multipart_body(),
    };
    let form = match parse_login_form(&headers, &body) {
        Ok(form) => form,
        Err(resp) => return resp,
    };
    let resolved_ip =
        client_ip(&headers, peer, auth.trusted_proxy).unwrap_or_else(|| "unknown".to_owned());
    let next_safe = safe_next(Some(&form.next));

    if let Err(wait_secs) = auth
        .rate_limiter
        .reserve_attempt(&resolved_ip, &form.username)
    {
        crate::metrics_bridge::record_rate_limit();
        let minutes = wait_secs.div_ceil(60).max(1);
        let msg = tr(
            &headers,
            "auth.error.locked",
            &json!({ "minutes": minutes }),
        );
        let mut resp = render_login_page(
            &headers,
            &prefix,
            StatusCode::TOO_MANY_REQUESTS,
            &msg,
            &form.username,
            next_safe.as_deref(),
        );
        if let Ok(val) = HeaderValue::from_str(&wait_secs.to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        return resp;
    }

    // The CAPTCHA after the rate limit, so a flood cannot make this server call
    // the provider without limit, and before the password, so a bot that did
    // not solve it never costs a bcrypt run. A failure stays counted as an
    // attempt: the bucket is cleared only by a successful sign-in
    // (app/routers/auth.py:161-175).
    if let Some(cfg) = captcha::installed() {
        let token = form.captcha_token(&cfg.provider);
        let remote_ip = client_ip(&headers, peer, auth.trusted_proxy);
        let outcome = captcha::verify(&cfg, token, remote_ip.as_deref()).await;
        if let Some(key) = outcome.error_key() {
            crate::metrics_bridge::record_login(false);
            crate::metrics_bridge::record_captcha_failure(outcome.reason());
            return render_login_page(
                &headers,
                &prefix,
                StatusCode::BAD_REQUEST,
                &tr(&headers, key, &json!({})),
                &form.username,
                next_safe.as_deref(),
            );
        }
    }

    let user_row = auth.store.with_connection(|conn| {
        conn.query_row(
            "SELECT id, password FROM users WHERE username = ?1",
            [&form.username],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
    });
    let Ok(user_row) = user_row else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let verified = match user_row {
        Some((uid, hash)) => {
            let pw = form.password.clone();
            let verified_hash =
                tokio::task::spawn_blocking(move || verify_password(&pw, &hash).then_some(hash))
                    .await
                    .ok()
                    .flatten();
            let issued = verified_hash.map_or(Ok(None), |hash| {
                auth.store
                    .with_connection_mut(|conn| -> rusqlite::Result<_> {
                        let tx = conn
                            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                        let token = crate::users_routes::issue_session(&tx, &auth, uid, &hash)?;
                        tx.commit()?;
                        Ok(token)
                    })
            });
            // The password was right: a store that fails here is not a wrong password.
            match issued {
                Ok(token) => token,
                Err(_) => {
                    auth.rate_limiter.clear(&resolved_ip, &form.username);
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            }
        }
        None => {
            let pw = form.password.clone();
            let _ = tokio::task::spawn_blocking(move || verify_password(&pw, DUMMY_HASH)).await;
            None
        }
    };

    let Some(token) = verified else {
        crate::metrics_bridge::record_login(false);
        return render_login_page(
            &headers,
            &prefix,
            StatusCode::UNAUTHORIZED,
            &tr(&headers, "auth.error.login", &json!({})),
            &form.username,
            next_safe.as_deref(),
        );
    };

    auth.rate_limiter.clear(&resolved_ip, &form.username);
    crate::metrics_bridge::record_login(true);
    let dest = next_safe.unwrap_or_else(|| "/".to_owned());
    let mut resp = redirect(&format!("{prefix}{dest}"));
    let cookie_val = auth
        .sessions
        .build_set_cookie_header(&token, &prefix, &headers);
    resp.headers_mut().append(header::SET_COOKIE, cookie_val);
    if let Some(legacy) = auth.sessions.build_legacy_clear_cookie_header(&prefix) {
        resp.headers_mut().append(header::SET_COOKIE, legacy);
    }
    resp
}

async fn post_logout(
    State(auth): State<Arc<AuthState>>,
    principal: Option<Extension<Principal>>,
    base: Option<Extension<RequestBasePath>>,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    if let Some(Extension(Principal { uid, .. })) = principal
        && uid > 0
    {
        let revoked_at = cashpilot_server_auth::session::now_unix_f64();
        let revoked = auth
            .store
            .with_connection_mut(|conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO session_revocations (user_id, revoked_before) VALUES (?1, ?2) \
                 ON CONFLICT(user_id) DO UPDATE SET revoked_before = excluded.revoked_before \
                 WHERE excluded.revoked_before > session_revocations.revoked_before",
                    rusqlite::params![uid, revoked_at],
                )?;
                tx.execute(
                    "DELETE FROM session_revocations WHERE revoked_before < ?1",
                    [revoked_at - cashpilot_server_auth::SESSION_MAX_AGE_SECS as f64],
                )?;
                tx.commit()
            })
            .is_ok();
        if !revoked {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        auth.sessions.set_user_pwd_epoch(uid, revoked_at);
    }
    let mut resp = redirect(&format!("{prefix}/login"));
    let clear = auth.sessions.build_clear_cookie_header(&prefix);
    resp.headers_mut().append(header::SET_COOKIE, clear);
    if let Some(legacy) = auth.sessions.build_legacy_clear_cookie_header(&prefix) {
        resp.headers_mut().append(header::SET_COOKIE, legacy);
    }
    resp
}

async fn get_register(
    State(auth): State<Arc<AuthState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    base: Option<Extension<RequestBasePath>>,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    let is_first = match has_any_users(&auth) {
        Ok(has) => !has,
        Err(resp) => return resp,
    };
    if !is_first && principal.as_ref().map(|p| p.role) != Some(Role::Owner) {
        return redirect(&format!("{prefix}/login"));
    }
    if is_first {
        let ip = client_ip(&headers, connect_info.map(|ci| ci.0.0), auth.trusted_proxy);
        if let Err(resp) = require_private_network(&headers, ip.as_deref()) {
            return resp;
        }
    }
    let heading = if is_first {
        RegisterHeading::First
    } else {
        RegisterHeading::Add
    };
    render_register_page(&headers, &prefix, StatusCode::OK, is_first, heading, "", "")
}

async fn post_register(
    State(auth): State<Arc<AuthState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    base: Option<Extension<RequestBasePath>>,
    body: Body,
) -> Response {
    let Ok(bytes) = to_bytes(body, LOGIN_BODY_LIMIT).await else {
        return bad_multipart_body();
    };
    let form = match parse_register_form(&headers, &bytes) {
        Ok(form) => form,
        Err(resp) => return resp,
    };
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    let is_first = match has_any_users(&auth) {
        Ok(has) => !has,
        Err(resp) => return resp,
    };

    if !is_first && principal.as_ref().map(|p| p.role) != Some(Role::Owner) {
        return t_detail(
            &headers,
            StatusCode::FORBIDDEN,
            "auth.error.owner_only",
            &json!({}),
        );
    }

    if is_first {
        let ip = client_ip(&headers, connect_info.map(|ci| ci.0.0), auth.trusted_proxy);
        if let Err(resp) = require_private_network(&headers, ip.as_deref()) {
            return resp;
        }

        // Fail closed when `_setup_token` is absent: rearm a fresh token, log it, and refuse
        // this request (`app/routers/auth.py:_rearm_setup_token` + `app/setup_token.py:verify`).
        let expected_token = auth
            .store
            .get_config("_setup_token")
            .ok()
            .flatten()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let Some(expected) = expected_token else {
            if auth.arm_setup_token_if_needed().is_some() {
                return t_detail(
                    &headers,
                    StatusCode::FORBIDDEN,
                    "auth.setup_token.written",
                    &json!({}),
                );
            }
            let has_users = match has_any_users(&auth) {
                Ok(has) => has,
                Err(resp) => return resp,
            };
            if has_users {
                let _ = auth.store.delete_config("_setup_token");
                return t_detail(
                    &headers,
                    StatusCode::CONFLICT,
                    "auth.error.exists",
                    &json!({}),
                );
            }
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };

        let provided = if !form.setup_token.is_empty() {
            Some(form.setup_token.as_str())
        } else {
            headers
                .get("x-setup-token")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
        };

        if !provided.is_some_and(|p| ct_eq_secret(p, &expected)) {
            return t_detail(
                &headers,
                StatusCode::FORBIDDEN,
                "api.first_run_setup_requires_setup",
                &json!({}),
            );
        }
    }

    let token_echo = if is_first {
        form.setup_token.as_str()
    } else {
        ""
    };
    let error_heading = if is_first {
        RegisterHeading::First
    } else {
        RegisterHeading::AddShort
    };

    if !valid_username(&form.username) {
        return render_register_page(
            &headers,
            &prefix,
            StatusCode::BAD_REQUEST,
            is_first,
            error_heading,
            &tr(&headers, "auth.error.username", &json!({})),
            token_echo,
        );
    }
    if form.password != form.password_confirm {
        return render_register_page(
            &headers,
            &prefix,
            StatusCode::BAD_REQUEST,
            is_first,
            error_heading,
            &tr(&headers, "auth.error.mismatch", &json!({})),
            token_echo,
        );
    }
    if form.password.chars().count() < 10 {
        return render_register_page(
            &headers,
            &prefix,
            StatusCode::BAD_REQUEST,
            is_first,
            error_heading,
            &tr(&headers, "auth.error.short", &json!({})),
            token_echo,
        );
    }

    let pw = form.password.clone();
    let Ok(Ok(hash)) = tokio::task::spawn_blocking(move || hash_password(&pw)).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    if is_first {
        // Atomic first-owner creation: check "no users yet" and insert in one BEGIN IMMEDIATE
        // transaction so concurrent requests cannot race into creating two owners.
        enum FirstOwnerOutcome {
            Created(String),
            AlreadyExists,
            DbError,
        }
        let outcome = auth.store.with_connection_mut(|conn| {
            if conn.execute_batch("BEGIN IMMEDIATE").is_err() {
                return FirstOwnerOutcome::DbError;
            }
            let Ok(exists) = conn.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| {
                r.get::<_, bool>(0)
            }) else {
                let _ = conn.execute_batch("ROLLBACK");
                return FirstOwnerOutcome::DbError;
            };
            if exists {
                let _ = conn.execute_batch("ROLLBACK");
                return FirstOwnerOutcome::AlreadyExists;
            }
            let insert_res = conn.execute(
                "INSERT INTO users (username, password, role) VALUES (?1, ?2, 'owner')",
                rusqlite::params![&form.username, &hash],
            );
            if insert_res.is_err() {
                let _ = conn.execute_batch("ROLLBACK");
                return FirstOwnerOutcome::DbError;
            }
            let uid = conn.last_insert_rowid();
            let _ = conn.execute("DELETE FROM config WHERE key = '_setup_token'", []);
            let token = auth.sessions.create_token(uid, &form.username, Role::Owner);
            if conn.execute_batch("COMMIT").is_err() {
                let _ = conn.execute_batch("ROLLBACK");
                return FirstOwnerOutcome::DbError;
            }
            FirstOwnerOutcome::Created(token)
        });

        return match outcome {
            FirstOwnerOutcome::Created(token) => {
                let mut resp = redirect(&format!("{prefix}/setup"));
                let cookie_val = auth
                    .sessions
                    .build_set_cookie_header(&token, &prefix, &headers);
                resp.headers_mut().append(header::SET_COOKIE, cookie_val);
                if let Some(legacy) = auth.sessions.build_legacy_clear_cookie_header(&prefix) {
                    resp.headers_mut().append(header::SET_COOKIE, legacy);
                }
                resp
            }
            FirstOwnerOutcome::AlreadyExists => render_register_page(
                &headers,
                &prefix,
                StatusCode::CONFLICT,
                false,
                RegisterHeading::First,
                &tr(&headers, "auth.error.exists", &json!({})),
                "",
            ),
            FirstOwnerOutcome::DbError => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    }

    let insert = auth.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES (?1, ?2, ?3)",
            rusqlite::params![&form.username, &hash, Role::Viewer.as_str()],
        )?;
        Ok::<i64, rusqlite::Error>(conn.last_insert_rowid())
    });

    if insert.is_err() {
        return render_register_page(
            &headers,
            &prefix,
            StatusCode::BAD_REQUEST,
            false,
            RegisterHeading::AddShort,
            &tr(&headers, "auth.error.taken", &json!({})),
            "",
        );
    }

    redirect(&format!("{prefix}/settings"))
}

async fn get_onboarding(
    State(auth): State<Arc<AuthState>>,
    headers: HeaderMap,
    base: Option<Extension<RequestBasePath>>,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    let has_users = match has_any_users(&auth) {
        Ok(has) => has,
        Err(resp) => return resp,
    };
    if has_users {
        return redirect(&format!("{prefix}/login"));
    }
    let fixture = json!({"base_path": prefix, "version": crate::store_bridge::release().display});
    cashpilot_pages_api::layout::Layout::new(&headers, &fixture, "").onboarding()
}

fn valid_username(name: &str) -> bool {
    (3..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod ftjm_tests {
    use super::*;

    /// Each CAPTCHA widget fills its own field. The token of another widget is no answer.
    #[test]
    fn the_captcha_token_comes_from_the_providers_own_field() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        let body = "username=a&password=b&cf-turnstile-response=one&h-captcha-response=two\
                    &g-recaptcha-response=three";
        let form = parse_login_form(&headers, body.as_bytes()).ok().unwrap();
        for (provider, want) in [
            (captcha::TURNSTILE, "one"),
            (captcha::HCAPTCHA, "two"),
            (captcha::RECAPTCHA, "three"),
        ] {
            assert_eq!(
                form.captcha_token(&provider),
                Some(want),
                "{}",
                provider.name
            );
            let body = body.replace(&format!("{}={want}", provider.response_field), "other=x");
            let form = parse_login_form(&headers, body.as_bytes()).ok().unwrap();
            assert_eq!(form.captcha_token(&provider), None, "{}", provider.name);
        }
    }

    #[test]
    fn ftjm_urlencoded_login_enforces_starlette_field_count_and_size_limits() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        let many: String = (0..1001)
            .map(|i| format!("k{i}=v"))
            .collect::<Vec<_>>()
            .join("&");
        let err = parse_login_form(&headers, many.as_bytes())
            .err()
            .expect("1001 urlencoded fields must fail");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);

        let big = format!("username={}", "a".repeat(1024 * 1024));
        let err = parse_login_form(&headers, big.as_bytes())
            .err()
            .expect("field exceeding 1024KB must fail");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }
}

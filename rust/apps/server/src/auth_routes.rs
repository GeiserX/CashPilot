//! Real SQLite-backed `/login`, `/logout`, `/register`, and `/onboarding` routes.
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    Form, Router,
    extract::{ConnectInfo, Extension, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_server_auth::{
    AuthState, DUMMY_HASH, Principal, RequestBasePath, Role, client_ip, ct_eq_secret,
    hash_password, is_private_or_loopback, is_same_origin, verify_password,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    captcha,
    metadata_routes::{t_detail, tr},
};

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

#[derive(Deserialize)]
struct RegisterForm {
    username: String,
    password: String,
    password_confirm: String,
    #[serde(default)]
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

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_login_page(
    prefix: &str,
    status: StatusCode,
    error: &str,
    username: &str,
    next_path: Option<&str>,
) -> Response {
    let action = format!("{prefix}/login");
    let safe_action = escape_html(&action);
    let safe_user = escape_html(username);
    let safe_next_val = escape_html(next_path.unwrap_or(""));
    let error_block = if error.is_empty() {
        String::new()
    } else {
        format!(
            r#"<div class="auth-error" role="alert">{}</div>"#,
            escape_html(error)
        )
    };
    // The sign-in CAPTCHA widget and its script (3.x templates/auth.html:94-123).
    // Off, this renders nothing at all.
    let (widget, widget_script) = match captcha::installed() {
        Some(cfg) => (
            format!(
                r#"<div id="cp-captcha" class="{}" data-sitekey="{}" data-theme="dark"></div>"#,
                escape_html(cfg.provider.widget_class),
                escape_html(&cfg.site_key)
            ),
            format!(
                r#"<script src="{}" async defer></script>"#,
                escape_html(cfg.provider.script_url)
            ),
        ),
        None => (String::new(), String::new()),
    };
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Sign in — CashPilot</title></head><body><main><h1>Sign in</h1>{error_block}<form method="post" action="{safe_action}"><input type="hidden" name="next" value="{safe_next_val}"><label>Username <input name="username" value="{safe_user}" autocomplete="username" required></label><label>Password <input name="password" type="password" autocomplete="current-password" required></label>{widget}<button type="submit">Sign in</button></form></main>{widget_script}</body></html>"#
    );
    (status, Html(html)).into_response()
}

fn render_register_page(
    prefix: &str,
    status: StatusCode,
    is_first: bool,
    error: &str,
    setup_token_val: &str,
) -> Response {
    let title = if is_first {
        "Create owner account"
    } else {
        "Add user"
    };
    let action = format!("{prefix}/register");
    let safe_action = escape_html(&action);
    let error_block = if error.is_empty() {
        String::new()
    } else {
        format!(
            r#"<div class="auth-error" role="alert">{}</div>"#,
            escape_html(error)
        )
    };
    let token_input = if is_first {
        format!(
            r#"<label>Setup token <input name="setup_token" value="{}" required></label>"#,
            escape_html(setup_token_val)
        )
    } else {
        String::new()
    };
    let html = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>{title} — CashPilot</title></head><body><main><h1>{title}</h1>{error_block}<form method="post" action="{safe_action}">{token_input}<label>Username <input name="username" autocomplete="username" required></label><label>Password <input name="password" type="password" autocomplete="new-password" minlength="10" required></label><label>Confirm password <input name="password_confirm" type="password" autocomplete="new-password" minlength="10" required></label><button type="submit">Create account</button></form></main></body></html>"#
    );
    (status, Html(html)).into_response()
}

fn has_any_users(auth: &AuthState) -> bool {
    auth.store.with_connection(|conn| {
        conn.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0)
            != 0
    })
}

fn require_private_network(headers: &HeaderMap, ip_str: Option<&str>) -> Result<(), Response> {
    let Some(raw) = ip_str else {
        return Ok(());
    };
    let Ok(ip) = raw.parse::<IpAddr>() else {
        return Ok(());
    };
    if !is_private_or_loopback(ip) {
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
    if let Ok(val) = HeaderValue::from_str(location) {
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
    principal: Option<Extension<Principal>>,
    base: Option<Extension<RequestBasePath>>,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    if !has_any_users(&auth) {
        return redirect(&format!("{prefix}/onboarding"));
    }
    let back = safe_next(query.next.as_deref());
    if principal.is_some() {
        let dest = back.as_deref().unwrap_or("/");
        return redirect(&format!("{prefix}{dest}"));
    }
    render_login_page(&prefix, StatusCode::OK, "", "", back.as_deref())
}

async fn post_login(
    State(auth): State<Arc<AuthState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    base: Option<Extension<RequestBasePath>>,
    Form(form): Form<LoginForm>,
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
        .ok()
    });

    let verified = match user_row {
        Some((uid, hash)) => {
            let pw = form.password.clone();
            let verified_hash =
                tokio::task::spawn_blocking(move || verify_password(&pw, &hash).then_some(hash))
                    .await
                    .ok()
                    .flatten();
            verified_hash.and_then(|hash| {
                auth.store.with_connection_mut(|conn| {
                    let tx = conn
                        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                        .ok()?;
                    let token = crate::users_routes::issue_session(&tx, &auth, uid, &hash).ok()?;
                    tx.commit().ok()?;
                    token
                })
            })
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
    let is_first = !has_any_users(&auth);
    if !is_first && principal.as_ref().map(|p| p.role) != Some(Role::Owner) {
        return redirect(&format!("{prefix}/login"));
    }
    if is_first {
        let ip = client_ip(&headers, connect_info.map(|ci| ci.0.0), auth.trusted_proxy);
        if let Err(resp) = require_private_network(&headers, ip.as_deref()) {
            return resp;
        }
    }
    render_register_page(&prefix, StatusCode::OK, is_first, "", "")
}

async fn post_register(
    State(auth): State<Arc<AuthState>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    base: Option<Extension<RequestBasePath>>,
    Form(form): Form<RegisterForm>,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    let is_first = !has_any_users(&auth);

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
            if has_any_users(&auth) {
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

        let provided = if !form.setup_token.trim().is_empty() {
            Some(form.setup_token.trim())
        } else {
            headers
                .get("x-setup-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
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

    if !valid_username(&form.username) {
        return render_register_page(
            &prefix,
            StatusCode::BAD_REQUEST,
            is_first,
            &tr(&headers, "auth.error.username", &json!({})),
            token_echo,
        );
    }
    if form.password != form.password_confirm {
        return render_register_page(
            &prefix,
            StatusCode::BAD_REQUEST,
            is_first,
            &tr(&headers, "auth.error.mismatch", &json!({})),
            token_echo,
        );
    }
    if form.password.chars().count() < 10 {
        return render_register_page(
            &prefix,
            StatusCode::BAD_REQUEST,
            is_first,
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
            let exists = conn
                .query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap_or(1)
                != 0;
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
                let mut resp = redirect(&format!("{prefix}/"));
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
                &prefix,
                StatusCode::CONFLICT,
                false,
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
            &prefix,
            StatusCode::BAD_REQUEST,
            false,
            &tr(&headers, "auth.error.taken", &json!({})),
            "",
        );
    }

    redirect(&format!("{prefix}/settings"))
}

async fn get_onboarding(
    State(auth): State<Arc<AuthState>>,
    base: Option<Extension<RequestBasePath>>,
) -> Response {
    let prefix = base.map(|b| b.0.0).unwrap_or_default();
    if has_any_users(&auth) {
        return redirect(&format!("{prefix}/login"));
    }
    (
        StatusCode::OK,
        Html(format!(
            "<!doctype html><html><body><h1>Welcome to CashPilot</h1><p><a href=\"{prefix}/register\">Create the owner account</a></p></body></html>"
        )),
    )
        .into_response()
}

fn valid_username(name: &str) -> bool {
    (3..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

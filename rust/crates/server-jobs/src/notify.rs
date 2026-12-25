//! Out-of-band alert delivery, localization in `_background_locale`, and
//! catalog device-ID masking for server background jobs.
//!
//! Port of `app/notify.py` and `app/main.py:_push_alert` /
//! `_push_account_disabled_alert`.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

use cashpilot_catalog::Catalog;
use cashpilot_collectors_live::HttpClient;
use cashpilot_config::Env;
use cashpilot_i18n::Catalog as Messages;
use cashpilot_notification_store::Store as NotificationStore;
use cashpilot_notifications::{Alert, Channels, DeviceMasks, LocalTime, Payload};
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde_json::Value;

use crate::ServerJobs;

/// Timeout for each outbound notification POST (`app/notify.py:_TIMEOUT = 10.0`).
pub const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap response body from notification endpoints so a rogue server cannot exhaust memory.
pub const NOTIFY_MAX_BODY: usize = 64 * 1024;
const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

/// Configured out-of-band notification targets (held in memory; never logged or printed).
#[derive(Clone, Default)]
pub struct NotifyConfig {
    ntfy_url: Option<String>,
    webhook_url: Option<String>,
    telegram_bot_token: Option<String>,
    telegram_chat_id: Option<String>,
    /// Override for Telegram API base URL (used only in local tests, never in production).
    telegram_base: Option<String>,
    /// Optional per-request timeout override (defaults to `NOTIFY_TIMEOUT` = 10 s).
    timeout: Option<Duration>,
}

impl std::fmt::Debug for NotifyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyConfig")
            .field("ntfy", &self.ntfy_url.is_some())
            .field("webhook", &self.webhook_url.is_some())
            .field(
                "telegram",
                &(self.telegram_bot_token.is_some() && self.telegram_chat_id.is_some()),
            )
            .finish()
    }
}

impl NotifyConfig {
    pub fn from_env(env: &Env) -> Self {
        let non_empty = |key: &str| {
            env.raw(key)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        Self {
            ntfy_url: non_empty("CASHPILOT_NTFY_URL"),
            webhook_url: non_empty("CASHPILOT_WEBHOOK_URL"),
            telegram_bot_token: non_empty("CASHPILOT_TELEGRAM_BOT_TOKEN"),
            telegram_chat_id: non_empty("CASHPILOT_TELEGRAM_CHAT_ID"),
            telegram_base: None,
            timeout: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn with_ntfy(mut self, url: impl Into<String>) -> Self {
        let s = url.into().trim().to_owned();
        self.ntfy_url = (!s.is_empty()).then_some(s);
        self
    }

    pub fn with_webhook(mut self, url: impl Into<String>) -> Self {
        let s = url.into().trim().to_owned();
        self.webhook_url = (!s.is_empty()).then_some(s);
        self
    }

    pub fn with_telegram(
        mut self,
        bot_token: impl Into<String>,
        chat_id: impl Into<String>,
        base_override: Option<String>,
    ) -> Self {
        let tok = bot_token.into().trim().to_owned();
        let chat = chat_id.into().trim().to_owned();
        self.telegram_bot_token = (!tok.is_empty()).then_some(tok);
        self.telegram_chat_id = (!chat.is_empty()).then_some(chat);
        self.telegram_base = base_override.map(|b| b.trim_end_matches('/').to_owned());
        self
    }

    pub fn channels(&self) -> Channels {
        Channels {
            ntfy: self.ntfy_url.is_some(),
            webhook: self.webhook_url.is_some(),
            telegram: self.telegram_bot_token.is_some() && self.telegram_chat_id.is_some(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.channels().is_enabled()
    }
}

static LOCALE_TABLES: LazyLock<BTreeMap<String, Value>> = LazyLock::new(|| {
    let mut map = BTreeMap::new();
    for (code, raw) in cashpilot_bundled_assets::locales() {
        if let Ok(val) = serde_json::from_slice::<Value>(raw) {
            map.insert(code.clone(), val);
        }
    }
    map
});

/// Return a `cashpilot_i18n::Catalog` for `locale` (falling back to English).
pub fn i18n_catalog(locale: &str) -> cashpilot_i18n::Catalog<'static> {
    let english = LOCALE_TABLES.get("en").unwrap_or(&Value::Null);
    let resolved = cashpilot_i18n::supported(locale).unwrap_or("en");
    let translated = if resolved == "en" {
        &Value::Null
    } else {
        LOCALE_TABLES.get(resolved).unwrap_or(&Value::Null)
    };
    cashpilot_i18n::Catalog::web(resolved, english, translated)
}

/// Translate `key` in `locale` (falling back to English), interpolating `params`.
pub fn translate(locale: &str, key: &str, params: &[(&str, Value)]) -> String {
    let english = LOCALE_TABLES.get("en").unwrap_or(&Value::Null);
    let resolved = cashpilot_i18n::supported(locale).unwrap_or("en");
    let translated = if resolved == "en" {
        &Value::Null
    } else {
        LOCALE_TABLES.get(resolved).unwrap_or(&Value::Null)
    };
    let cat = Messages::web(resolved, english, translated);
    let mut map = serde_json::Map::new();
    for (k, v) in params {
        map.insert((*k).to_owned(), v.clone());
    }
    cat.t(key, &Value::Object(map))
}

/// Only keys starting with `reason.` may be selected by worker-supplied wire payloads
/// (`app/i18n/__init__.py:reword`).
pub const REASON_PREFIX: &str = "reason.";

/// Extract every argument name referenced by an ICU message template (including
/// inside `plural` / `select` branches), matching `app/i18n/__init__.py:_arg_names`.
fn extract_icu_arg_names(template: &str) -> std::collections::BTreeSet<String> {
    fn parse_slice(
        bytes: &[u8],
        mut i: usize,
        out: &mut std::collections::BTreeSet<String>,
    ) -> usize {
        while i < bytes.len() {
            match bytes[i] {
                b'\'' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else if i + 1 < bytes.len() && matches!(bytes[i + 1], b'{' | b'}' | b'#') {
                        i += 2;
                        while i < bytes.len() {
                            if bytes[i] == b'\'' {
                                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                                    i += 2;
                                } else {
                                    i += 1;
                                    break;
                                }
                            } else {
                                i += 1;
                            }
                        }
                    } else {
                        i += 1;
                    }
                }
                b'}' => return i,
                b'{' => {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    let start = i;
                    while i < bytes.len()
                        && !matches!(bytes[i], b',' | b'}')
                        && !bytes[i].is_ascii_whitespace()
                    {
                        i += 1;
                    }
                    if i > start
                        && let Ok(name) = std::str::from_utf8(&bytes[start..i])
                        && !name.is_empty()
                        && name != "#"
                    {
                        out.insert(name.to_owned());
                    }
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i] == b'}' {
                        i += 1;
                        continue;
                    }
                    if i < bytes.len() && bytes[i] == b',' {
                        i += 1;
                        while i < bytes.len() && !matches!(bytes[i], b',' | b'}') {
                            i += 1;
                        }
                        if i < bytes.len() && bytes[i] == b',' {
                            i += 1;
                            while i < bytes.len() {
                                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                                    i += 1;
                                }
                                if i >= bytes.len() || bytes[i] == b'}' {
                                    if i < bytes.len() {
                                        i += 1;
                                    }
                                    break;
                                }
                                while i < bytes.len() && !matches!(bytes[i], b'{' | b'}') {
                                    i += 1;
                                }
                                if i < bytes.len() && bytes[i] == b'{' {
                                    i = parse_slice(bytes, i + 1, out);
                                    if i < bytes.len() && bytes[i] == b'}' {
                                        i += 1;
                                    }
                                }
                            }
                        } else if i < bytes.len() && bytes[i] == b'}' {
                            i += 1;
                        }
                    }
                }
                _ => i += 1,
            }
        }
        i
    }
    let mut names = std::collections::BTreeSet::new();
    parse_slice(template.as_bytes(), 0, &mut names);
    names
}

/// Translate a worker-supplied `{"code": "reason....", "params": {...}}` payload into `locale`,
/// falling back to `text` whenever `wired` is missing, malformed, lacks the `reason.` prefix,
/// has non-scalar params, or omits any `{arg}` placeholder in the English template.
///
/// Port of `app/i18n/__init__.py:reword`.
pub fn reword_reason(text: Option<&str>, wired: Option<&Value>, locale: &str) -> Option<String> {
    let fallback = text.map(str::to_owned);
    let Some(obj) = wired.and_then(Value::as_object) else {
        return fallback;
    };
    let Some(key) = obj.get("code").and_then(Value::as_str) else {
        return fallback;
    };
    if !key.starts_with(REASON_PREFIX) {
        return fallback;
    }
    let en = LOCALE_TABLES.get("en").unwrap_or(&Value::Null);
    let Some(template) = en.get(key).and_then(Value::as_str) else {
        return fallback;
    };
    let Some(params_obj) = obj.get("params").and_then(Value::as_object) else {
        return fallback;
    };
    if !params_obj.values().all(|v| v.is_string() || v.is_number()) {
        return fallback;
    }
    let required = extract_icu_arg_names(template);
    if required.iter().any(|name| !params_obj.contains_key(name)) {
        return fallback;
    }
    let resolved = cashpilot_i18n::supported(locale).unwrap_or("en");
    let translated = if resolved == "en" {
        &Value::Null
    } else {
        LOCALE_TABLES.get(resolved).unwrap_or(&Value::Null)
    };
    let cat = Messages::web(resolved, en, translated);
    Some(cat.t(key, &Value::Object(params_obj.clone())))
}

/// JSON-value wrapper around [`reword_reason`] for route responses (`app/i18n/__init__.py:reword`).
pub fn reword_reason_value(text: Option<&Value>, wired: Option<&Value>, locale: &str) -> Value {
    match reword_reason(text.and_then(Value::as_str), wired, locale) {
        Some(rendered) if wired.is_some() => {
            if text.and_then(Value::as_str) == Some(rendered.as_str()) {
                text.cloned().unwrap_or(Value::Null)
            } else {
                Value::String(rendered)
            }
        }
        _ => text.cloned().unwrap_or(Value::Null),
    }
}

/// Build `DeviceMasks` from the loaded catalog (`slug = None` covers all unique shapes + claim links).
pub fn device_masks(catalog: &Catalog, slug: Option<&str>) -> DeviceMasks {
    DeviceMasks::from_catalog(catalog.services().iter().map(|s| s.data()), slug)
}

/// Active background locale from `ServerJobs::health`.
pub fn background_locale(jobs: &ServerJobs) -> String {
    jobs.health
        .lock()
        .map(|h| h.background_locale.clone())
        .unwrap_or_else(|_| "en".to_owned())
}

/// Resolve owner's local `(weekday, hour, minute)` for quiet-hours checks.
pub fn owner_local_time(jobs: &ServerJobs, now: DateTime<Utc>) -> Option<LocalTime> {
    let tz_name = jobs
        .store
        .owner_timezone()
        .ok()
        .flatten()
        .or_else(|| jobs.settings.timezone.clone())
        .unwrap_or_else(|| "UTC".to_owned());
    if let Ok(ts) = jiff::Timestamp::from_second(now.timestamp())
        && let Ok(tz) = jiff::tz::TimeZone::get(tz_name.trim())
    {
        let zoned = ts.to_zoned_datetime(tz);
        let day = zoned.weekday().to_monday_zero_offset() as u8;
        let hour = zoned.hour() as u8;
        let minute = zoned.minute() as u8;
        return LocalTime::new(day, hour, minute);
    }
    LocalTime::new(
        now.weekday().num_days_from_monday() as u8,
        now.hour() as u8,
        now.minute() as u8,
    )
}

/// Encode non-ASCII ntfy `Title` headers using RFC 2047 UTF-8 Base64 (`=?utf-8?B?...?=`)
/// so accented/localized titles are never dropped by HTTP header validation.
pub fn encode_ntfy_title(title: &str) -> String {
    if title.is_ascii() && !title.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return title.to_owned();
    }
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = title.as_bytes();
    let mut b64 = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        b64.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        b64.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            b64.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            b64.push('=');
        }
        if chunk.len() > 2 {
            b64.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            b64.push('=');
        }
    }
    format!("=?utf-8?B?{b64}?=")
}

/// Deliver one planned payload list using the real TLS `HttpClient` with bounded timeout & size.
/// Returns the number of targets that accepted the request (never logs secrets or full URLs).
async fn deliver_payloads(
    client: &HttpClient,
    config: &NotifyConfig,
    payloads: &[Payload],
) -> usize {
    let http = client
        .clone()
        .with_timeout(config.timeout.unwrap_or(NOTIFY_TIMEOUT))
        .with_max_body(NOTIFY_MAX_BODY);
    let mut delivered = 0usize;
    for payload in payloads {
        let result = match payload {
            Payload::Ntfy { title, body } => {
                if let Some(url) = config.ntfy_url.as_deref() {
                    let encoded_title = encode_ntfy_title(title);
                    http.post_bytes(url, &[("Title", encoded_title.as_str())], body.clone())
                        .await
                } else {
                    continue;
                }
            }
            Payload::Webhook(body) => {
                if let Some(url) = config.webhook_url.as_deref() {
                    http.post_json(url, &[], body, None).await
                } else {
                    continue;
                }
            }
            Payload::Telegram(body) => {
                if let (Some(token), Some(chat_id)) = (
                    config.telegram_bot_token.as_deref(),
                    config.telegram_chat_id.as_deref(),
                ) {
                    let base = config.telegram_base.as_deref().unwrap_or(TELEGRAM_API_BASE);
                    let mut obj = body.as_object().cloned().unwrap_or_default();
                    obj.insert("chat_id".to_owned(), Value::String(chat_id.to_owned()));
                    let url = format!("{base}/bot{token}/sendMessage");
                    http.post_json(&url, &[], &Value::Object(obj), None).await
                } else {
                    continue;
                }
            }
        };
        match result {
            Ok(resp) if (200..300).contains(&resp.status) => delivered += 1,
            Ok(_) | Err(_) => {
                let target = match payload {
                    Payload::Ntfy { .. } => "ntfy",
                    Payload::Webhook(_) => "webhook",
                    Payload::Telegram(_) => "telegram",
                };
                eprintln!("Alert delivery to {target} failed");
            }
        }
    }
    delivered
}

/// Port of `app/main.py:_push_alert`.
/// Returns `true` when settled (no retry needed) and `false` when the next cycle should retry.
#[allow(clippy::too_many_arguments)]
pub async fn push_alert(
    jobs: &ServerJobs,
    kind: &str,
    subject: &str,
    title: &str,
    message: &str,
    alert_id: i64,
    urgent: Option<bool>,
    now: DateTime<Utc>,
) -> bool {
    let prefs = jobs.fleet.notification_prefs();
    let local = if prefs.needs_clock(kind) {
        let jobs_c = jobs.clone();
        tokio::task::spawn_blocking(move || owner_local_time(&jobs_c, now))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let channels = jobs.notify.channels();
    let masks = device_masks(&jobs.catalog, None);
    let plan = prefs.plan(
        Alert {
            title,
            message,
            kind,
            subject,
        },
        local,
        urgent,
        channels,
        &masks,
    );

    let delivered = if plan.payloads().is_empty() {
        0
    } else {
        deliver_payloads(&jobs.client, &jobs.notify, plan.payloads()).await
    };
    if channels.is_enabled() && !plan.payloads().is_empty() {
        let delivered_at = Utc::now().timestamp_millis() as f64 / 1000.0;
        let ok = delivered > 0;
        cashpilot_metrics_api::live::inc(
            "notify_delivery_total",
            &[if ok { "success" } else { "error" }],
            1.0,
            delivered_at,
        );
        if ok {
            cashpilot_metrics_api::live::set("notify_last_success_timestamp", delivered_at);
        }
    }

    let settlement = {
        let store = jobs.store.clone();
        let catalog = jobs.catalog.clone();
        let prefs = prefs.clone();
        let title = title.to_owned();
        let message = message.to_owned();
        let kind = kind.to_owned();
        let subject = subject.to_owned();
        tokio::task::spawn_blocking(move || {
            let masks = device_masks(&catalog, None);
            let settle_plan = prefs.plan(
                Alert {
                    title: &title,
                    message: &message,
                    kind: &kind,
                    subject: &subject,
                },
                local,
                urgent,
                channels,
                &masks,
            );
            store.with_connection_mut(|conn| {
                let ns = NotificationStore::new(conn, &masks)?;
                ns.settle(alert_id, &settle_plan, delivered)
            })
        })
        .await
        .map_err(|_| ())
        .and_then(|r| r.map_err(|_| ()))
    };

    match settlement {
        Ok(s) => {
            if s.release_worker_floor {
                jobs.fleet.release_worker_push_floor(subject);
            }
            // A row that could not be released was not delivered: the caller must know.
            !s.retry && s.release_error.is_none()
        }
        Err(_) => {
            if plan.release_worker_floor(delivered) {
                jobs.fleet.release_worker_push_floor(subject);
            }
            delivered > 0
        }
    }
}

/// Port of `app/main.py:_push_account_disabled_alert`.
pub async fn push_account_disabled_alert(
    jobs: &ServerJobs,
    subject: &str,
    title: &str,
    message: &str,
    alert_id: i64,
    now: DateTime<Utc>,
) {
    if !jobs.fleet.begin_account_disabled_push(alert_id) {
        return;
    }
    let pending = {
        let store = jobs.store.clone();
        let catalog = jobs.catalog.clone();
        tokio::task::spawn_blocking(move || {
            let masks = device_masks(&catalog, None);
            store.with_connection_mut(|conn| {
                let ns = NotificationStore::new(conn, &masks)?;
                ns.alert_push_pending(alert_id)
            })
        })
        .await
        .map_err(|_| ())
        .and_then(|r| r.map_err(|_| ()))
    };
    let Ok(pending) = pending else {
        // Keep any "already sent" mark so a failed pending read never causes a second push.
        jobs.fleet.end_account_disabled_push(alert_id);
        return;
    };
    if pending {
        let already_sent = jobs.fleet.is_account_disabled_push_sent(alert_id);
        let ok = if already_sent {
            true
        } else {
            let sent = push_alert(
                jobs,
                "account_disabled",
                subject,
                title,
                message,
                alert_id,
                Some(true),
                now,
            )
            .await;
            if sent {
                jobs.fleet
                    .mark_account_disabled_push_sent(alert_id, subject);
            }
            sent
        };
        if ok {
            let store = jobs.store.clone();
            let catalog = jobs.catalog.clone();
            let acked = tokio::task::spawn_blocking(move || {
                let masks = device_masks(&catalog, None);
                store.with_connection_mut(|conn| {
                    let ns = NotificationStore::new(conn, &masks)?;
                    ns.acknowledge_alert_push(alert_id)
                })
            })
            .await
            .is_ok_and(|r| r.is_ok());
            if acked {
                jobs.fleet.clear_account_disabled_push_sent(alert_id);
            }
        }
    } else {
        jobs.fleet.clear_account_disabled_push_sent(alert_id);
    }
    jobs.fleet.end_account_disabled_push(alert_id);
}

/// Spawn `push_alert` in a background task tracked by `jobs.fleet` so a slow or hanging
/// notification channel never blocks a scheduled sweep (`app/main.py:_spawn(_push_alert(...))`).
#[allow(clippy::too_many_arguments)]
pub fn spawn_push_alert(
    jobs: &ServerJobs,
    kind: &str,
    subject: &str,
    title: &str,
    message: &str,
    alert_id: i64,
    urgent: Option<bool>,
    now: DateTime<Utc>,
) {
    let jobs_cloned = jobs.clone();
    let kind = kind.to_owned();
    let subject = subject.to_owned();
    let title = title.to_owned();
    let message = message.to_owned();
    let handle = tokio::spawn(async move {
        let _ = push_alert(
            &jobs_cloned,
            &kind,
            &subject,
            &title,
            &message,
            alert_id,
            urgent,
            now,
        )
        .await;
    });
    jobs.fleet.track_push_task(handle);
}

/// Spawn `push_account_disabled_alert` in a background task tracked by `jobs.fleet`.
pub fn spawn_push_account_disabled_alert(
    jobs: &ServerJobs,
    subject: &str,
    title: &str,
    message: &str,
    alert_id: i64,
    now: DateTime<Utc>,
) {
    let jobs_cloned = jobs.clone();
    let subject = subject.to_owned();
    let title = title.to_owned();
    let message = message.to_owned();
    let handle = tokio::spawn(async move {
        push_account_disabled_alert(&jobs_cloned, &subject, &title, &message, alert_id, now).await;
    });
    jobs.fleet.track_push_task(handle);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reword_reason_translates_worker_code_params_in_spanish() {
        let wired = json!({"code": "reason.fence.incomplete", "params": {}});
        let out = reword_reason(Some("English fallback"), Some(&wired), "es").unwrap();
        assert!(
            out.contains("barrera de la LAN"),
            "expected Spanish translation for reason.fence.incomplete, got: {out}"
        );
    }

    #[test]
    fn reword_reason_rejects_non_reason_prefix_and_missing_placeholders() {
        let non_reason = json!({"code": "alert.title.missing_everywhere", "params": {"name": "X"}});
        assert_eq!(
            reword_reason(Some("raw English text"), Some(&non_reason), "es").as_deref(),
            Some("raw English text")
        );
        let missing_param = json!({"code": "reason.fence.mode_unread", "params": {}});
        assert_eq!(
            reword_reason(Some("raw English text"), Some(&missing_param), "es").as_deref(),
            Some("raw English text")
        );
    }

    #[test]
    fn reword_reason_translates_all_37_worker_reasons_in_spanish() {
        let en = LOCALE_TABLES.get("en").unwrap().as_object().unwrap();
        let reason_keys: Vec<&String> =
            en.keys().filter(|k| k.starts_with(REASON_PREFIX)).collect();
        assert!(
            reason_keys.len() >= 37,
            "expected at least 37 reason.* keys, found {}",
            reason_keys.len()
        );
        for key in reason_keys {
            let template = en.get(key).and_then(Value::as_str).unwrap();
            let args = extract_icu_arg_names(template);
            let mut params = serde_json::Map::new();
            for arg in &args {
                if template.contains(&format!("{{{arg}, plural")) {
                    params.insert(arg.clone(), json!(2));
                } else {
                    params.insert(arg.clone(), json!("sample"));
                }
            }
            let wired = json!({"code": key, "params": params});
            let en_out = reword_reason(Some("FALLBACK"), Some(&wired), "en").unwrap();
            let es_out = reword_reason(Some("FALLBACK"), Some(&wired), "es").unwrap();
            assert_ne!(
                es_out, "FALLBACK",
                "Spanish reword_reason fell back to raw text for {key} (args={args:?})"
            );
            assert_ne!(
                es_out, en_out,
                "Spanish reword_reason stayed English for {key}: {es_out}"
            );
        }
    }

    #[tokio::test]
    async fn push_alert_records_last_success_timestamp_after_delivery_not_planning_now() {
        use axum::{Router, http::StatusCode, routing::post};
        use cashpilot_collectors_live::EndpointOverrides;
        use cashpilot_config::ServerSettings;
        use cashpilot_store_server::{OpenOptions, ServerStore};
        use tokio::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let settings = ServerSettings::read(&Env::from_pairs([(
            "CASHPILOT_DATA_DIR",
            dir.path().to_str().unwrap(),
        )]))
        .settings
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new().route("/topic", post(|| async { StatusCode::OK }));
            let _ = axum::serve(listener, app).await;
        });

        let jobs = ServerJobs::new(
            store.clone(),
            settings,
            HttpClient::default(),
            EndpointOverrides::new(),
        )
        .with_notify(NotifyConfig::default().with_ntfy(format!("http://{addr}/topic")));

        let alert_id: i64 = store
            .with_connection_mut(|conn| -> rusqlite::Result<i64> {
                conn.execute(
                    "INSERT INTO alerts (kind, subject, message) VALUES ('collector', 'ts-test', 'm')",
                    [],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .unwrap();

        // Pin planning `now` far in the past while wall-clock time is current.
        let planning_now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let before_delivery = Utc::now().timestamp_millis() as f64 / 1000.0;

        let settled = push_alert(
            &jobs,
            "collector",
            "ts-test",
            "Title",
            "Body",
            alert_id,
            None,
            planning_now,
        )
        .await;
        assert!(settled);

        let text = cashpilot_metrics_api::live::exposition(&json!({}));
        let ts = text
            .lines()
            .find_map(|l| {
                l.strip_prefix("cashpilot_notify_last_success_timestamp")
                    .and_then(|v| v.trim().parse::<f64>().ok())
            })
            .unwrap_or(0.0);
        assert!(
            ts >= before_delivery - 1.0,
            "notify_last_success_timestamp must use post-delivery time (>= {before_delivery}), got {ts}"
        );
        server.abort();
    }
}

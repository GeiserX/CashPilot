//! Activity mail and LAN alerts raised on heartbeat ingest.
//!
//! Port of `app/activity_ui.py:49-53, 174-221` (`alert_findings`) and
//! `app/main.py:15547-15562` (`_ingest_activity` alert recording and push).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
    time::Duration,
};

use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_notifications::{
    Alert as NotifyAlert, CONFIG_KEY, Channels, DeviceMasks, LocalTime, Payload, Preferences,
    RowAction,
};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

pub const MAIL_PORTS: &[u16] = &[25, 465, 587, 2525];
pub const LAN_ALERT_CLASSES: &[&str] = &[
    "lan",
    "tailnet",
    "docker_host",
    "docker_peer",
    "metadata",
    "link_local",
];
pub const MAIL_COOLDOWN_HOURS: u32 = 24;
pub const LAN_COOLDOWN_HOURS: u32 = 6;

#[derive(Debug, Clone)]
pub(crate) struct OutboundDest {
    pub proto: String,
    pub port: u16,
    pub class: String,
    pub syn_sent: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct SampleSummary {
    pub container: String,
    pub out: Vec<OutboundDest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    pub kind: &'static str,
    pub container: String,
    pub detail: String,
    pub message: String,
}

fn background_locale(store: &ServerStore) -> &'static str {
    let raw = store
        .get_config("_background_locale")
        .ok()
        .flatten()
        .unwrap_or_default();
    cashpilot_i18n::supported(raw.trim()).unwrap_or("en")
}

/// Pure port of `app/activity_ui.py:alert_findings(window)`.
pub(crate) fn alert_findings(samples: &[SampleSummary], locale: &'static str) -> Vec<Finding> {
    let msgs = crate::deployed::messages_for(locale);
    let mut found = Vec::new();
    for s in samples {
        let mail: Vec<&OutboundDest> = s
            .out
            .iter()
            .filter(|d| d.proto == "tcp" && d.class == "public" && MAIL_PORTS.contains(&d.port))
            .collect();
        if !mail.is_empty() {
            let ports: Vec<String> = mail
                .iter()
                .map(|d| d.port)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|p| p.to_string())
                .collect();
            let message = msgs.t(
                "alert.activity.mail",
                &json!({
                    "container": s.container,
                    "n": mail.len(),
                    "ports": ports.join(", "),
                }),
            );
            found.push(Finding {
                kind: "activity_mail",
                container: s.container.clone(),
                detail: String::new(),
                message,
            });
        }

        let mut by_class: BTreeMap<&str, Vec<&OutboundDest>> = BTreeMap::new();
        for d in &s.out {
            if LAN_ALERT_CLASSES.contains(&d.class.as_str()) {
                by_class.entry(d.class.as_str()).or_default().push(d);
            }
        }
        for (cls, rows) in by_class {
            let pending = rows.iter().any(|d| d.syn_sent > 0);
            let ports: Vec<String> = rows
                .iter()
                .map(|d| d.port)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(5)
                .map(|p| p.to_string())
                .collect();
            let mut message = if cls == "metadata" {
                msgs.t(
                    "alert.activity.metadata",
                    &json!({
                        "container": s.container,
                        "ports": ports.join(", "),
                    }),
                )
            } else {
                msgs.t(
                    "alert.activity.reached",
                    &json!({
                        "container": s.container,
                        "where": cls,
                        "n": rows.len(),
                        "ports": ports.join(", "),
                    }),
                )
            };
            if pending {
                message.push(' ');
                message.push_str(&msgs.t("alert.activity.pending", &Value::Null));
            }
            found.push(Finding {
                kind: "activity_lan",
                container: s.container.clone(),
                detail: cls.to_owned(),
                message,
            });
        }
    }
    found
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PushTargets {
    pub ntfy: String,
    pub webhook: String,
    pub token: String,
    pub chat: String,
}

impl PushTargets {
    pub fn from_env() -> Self {
        let read = |key| std::env::var(key).unwrap_or_default().trim().to_owned();
        Self {
            ntfy: read("CASHPILOT_NTFY_URL"),
            webhook: read("CASHPILOT_WEBHOOK_URL"),
            token: read("CASHPILOT_TELEGRAM_BOT_TOKEN"),
            chat: read("CASHPILOT_TELEGRAM_CHAT_ID"),
        }
    }

    fn channels(&self) -> Channels {
        Channels {
            ntfy: !self.ntfy.is_empty(),
            webhook: !self.webhook.is_empty(),
            telegram: !self.token.is_empty() && !self.chat.is_empty(),
        }
    }

    async fn deliver(&self, payloads: &[Payload]) -> usize {
        if payloads.is_empty() {
            return 0;
        }
        let Ok(client) = crate::worker_proxy::outbound_client_builder().and_then(|b| {
            b.redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|_| ())
        }) else {
            return 0;
        };
        let mut delivered = 0usize;
        for payload in payloads {
            let request = match payload {
                Payload::Ntfy { title, body } => client
                    .post(&self.ntfy)
                    .header("Title", title)
                    .body(body.clone()),
                Payload::Webhook(body) => client.post(&self.webhook).json(body),
                Payload::Telegram(body) => {
                    let mut data = body.clone();
                    data["chat_id"] = json!(self.chat);
                    client
                        .post(format!(
                            "https://api.telegram.org/bot{}/sendMessage",
                            self.token
                        ))
                        .json(&data)
                }
            };
            if let Ok(resp) = request.send().await
                && resp.status().is_success()
                && resp.bytes().await.is_ok()
            {
                delivered += 1;
            }
        }
        delivered
    }
}

fn local_time(store: &ServerStore, now: DateTime<Utc>) -> Option<LocalTime> {
    let dt = crate::net_earnings_routes::obligations_now(store, now)?;
    LocalTime::new(
        dt.weekday().to_monday_zero_offset() as u8,
        dt.hour() as u8,
        dt.minute() as u8,
    )
}

/// Record findings into `alerts` (with cooldown) and spawn background push notifications
/// without holding any database lock across HTTP calls (`app/main.py:15547-15562`).
pub(crate) fn raise_for_window(
    store: &Arc<ServerStore>,
    cid: &str,
    worker_name: &str,
    samples: &[SampleSummary],
    now: DateTime<Utc>,
    targets_override: Option<PushTargets>,
) {
    if samples.is_empty() {
        return;
    }
    let locale = background_locale(store);
    let findings = alert_findings(samples, locale);
    if findings.is_empty() {
        return;
    }
    let msgs = crate::deployed::messages_for(locale);
    let masks = Arc::new(DeviceMasks::from_catalog(
        crate::live_routes::load_catalog()
            .services()
            .iter()
            .map(|s| s.data()),
        None,
    ));

    let mut to_push: Vec<(&'static str, String, String, String, i64)> = Vec::new();
    for f in findings {
        let subject = if f.detail.is_empty() {
            format!("{cid}:{}", f.container)
        } else {
            format!("{cid}:{}:{}", f.container, f.detail)
        };
        let cooldown = if f.kind == "activity_mail" {
            MAIL_COOLDOWN_HOURS
        } else {
            LAN_COOLDOWN_HOURS
        };
        let message = msgs.t(
            "alert.activity.on",
            &json!({ "name": worker_name, "message": f.message }),
        );
        let mut alert = StoreAlert::new(f.kind, &subject, &message);
        alert.cooldown_hours = cooldown;
        let recorded = store.with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &masks)?;
            ns.record_alert(&alert, now)
        });
        if let Ok(Some(alert_id)) = recorded {
            let title_key = if f.kind == "activity_mail" {
                "alert.title.activity_mail"
            } else {
                "alert.title.activity_lan"
            };
            let title = msgs.t(title_key, &json!({ "name": f.container }));
            to_push.push((f.kind, subject, title, message, alert_id));
        }
    }

    if to_push.is_empty() {
        return;
    }
    static PUSH_SEMAPHORE: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    let sem = Arc::clone(PUSH_SEMAPHORE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(4))));
    let targets = Arc::new(targets_override.unwrap_or_else(PushTargets::from_env));
    let channels = targets.channels();
    for (kind, subject, title, message, alert_id) in to_push {
        let store = Arc::clone(store);
        let targets = Arc::clone(&targets);
        let sem = Arc::clone(&sem);
        let masks = Arc::clone(&masks);
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            let prefs = match store.get_config(CONFIG_KEY) {
                Ok(raw) => Preferences::load(raw.as_deref()),
                Err(_) => return,
            };
            let plan = prefs.plan(
                NotifyAlert {
                    kind,
                    subject: &subject,
                    title: &title,
                    message: &message,
                },
                local_time(&store, Utc::now()),
                None,
                channels,
                &masks,
            );
            let delivered = targets.deliver(plan.payloads()).await;
            if channels.is_enabled() && !plan.payloads().is_empty() {
                crate::metrics_bridge::record_notify_delivery(delivered > 0);
            }
            if plan.row_action(delivered) == RowAction::Release {
                let _ = store
                    .with_connection(|c| c.execute("DELETE FROM alerts WHERE id=?", [alert_id]));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use cashpilot_store_server::OpenOptions;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn raise_for_window_pushes_activity_alert_to_mock_webhook() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);

        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let app = Router::new().route(
            "/hook",
            post(move |axum::Json(body): axum::Json<Value>| {
                let tx = tx.clone();
                async move {
                    let _ = tx.send(body);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let samples = vec![SampleSummary {
            container: "cashpilot-honeygain".into(),
            out: vec![OutboundDest {
                proto: "tcp".into(),
                port: 25,
                class: "public".into(),
                syn_sent: 0,
            }],
        }];
        let targets = PushTargets {
            webhook: format!("http://{addr}/hook"),
            ..Default::default()
        };
        raise_for_window(
            &store,
            "cid-1",
            "box-1",
            &samples,
            Utc::now(),
            Some(targets),
        );

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("webhook timeout")
            .expect("webhook payload");
        assert_eq!(payload["kind"], json!("activity_mail"));
        assert!(
            payload["title"]
                .as_str()
                .unwrap_or("")
                .contains("cashpilot-honeygain")
        );
        assert!(payload["message"].as_str().unwrap_or("").contains("box-1"));
        server.abort();
    }

    #[tokio::test]
    async fn raise_for_window_releases_alert_row_when_push_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);

        // Bind then drop a listener so the port refuses connections immediately.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = listener.local_addr().unwrap();
        drop(listener);

        let samples = vec![SampleSummary {
            container: "cashpilot-honeygain".into(),
            out: vec![OutboundDest {
                proto: "tcp".into(),
                port: 25,
                class: "public".into(),
                syn_sent: 0,
            }],
        }];
        let targets = PushTargets {
            webhook: format!("http://{dead_addr}/hook"),
            ..Default::default()
        };
        raise_for_window(
            &store,
            "cid-dead",
            "box-dead",
            &samples,
            Utc::now(),
            Some(targets),
        );

        let mut remaining = 1i64;
        for _ in 0..100 {
            remaining = store
                .with_connection(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM alerts WHERE kind = 'activity_mail' AND subject = 'cid-dead:cashpilot-honeygain'",
                        [],
                        |r| r.get(0),
                    )
                })
                .unwrap();
            if remaining == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            remaining, 0,
            "alert row must be released after failed push delivery"
        );
    }

    #[tokio::test]
    async fn raise_for_window_uses_send_time_for_quiet_hours_and_caps_concurrent_pushes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);

        // Configure quiet hours in UTC around `now - 12h`, so the heartbeat timestamp is inside
        // quiet hours while the actual send time (`Utc::now()`) is outside quiet hours.
        let hb_time = Utc::now() - chrono::Duration::hours(12);
        let q_start = (hb_time - chrono::Duration::hours(1))
            .format("%H:%M")
            .to_string();
        let q_end = (hb_time + chrono::Duration::hours(1))
            .format("%H:%M")
            .to_string();
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO users (id, username, password, role) VALUES (1, 'owner', 'x', 'owner')",
                    [],
                )?;
                c.execute(
                    "INSERT INTO user_preferences (user_id, timezone) VALUES (1, 'UTC')",
                    [],
                )
            })
            .unwrap();
        assert!(local_time(&store, hb_time).is_some());
        store
            .set_config(
                CONFIG_KEY,
                &json!({
                    "quiet": {
                        "on": true,
                        "from": q_start,
                        "to": q_end,
                        "days": [0, 1, 2, 3, 4, 5, 6],
                        "let_through": "none"
                    }
                })
                .to_string(),
            )
            .unwrap();

        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let total = Arc::new(AtomicUsize::new(0));
        let (i_c, p_c, t_c) = (
            Arc::clone(&in_flight),
            Arc::clone(&peak),
            Arc::clone(&total),
        );
        let app = Router::new().route(
            "/hook",
            post(move |_body: axum::Json<Value>| {
                let (i_c, p_c, t_c) = (Arc::clone(&i_c), Arc::clone(&p_c), Arc::clone(&t_c));
                async move {
                    let cur = i_c.fetch_add(1, Ordering::SeqCst) + 1;
                    p_c.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    i_c.fetch_sub(1, Ordering::SeqCst);
                    t_c.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let samples: Vec<SampleSummary> = (0..8)
            .map(|idx| SampleSummary {
                container: format!("cashpilot-svc-{idx}"),
                out: vec![OutboundDest {
                    proto: "tcp".into(),
                    port: 25,
                    class: "public".into(),
                    syn_sent: 0,
                }],
            })
            .collect();
        let targets = PushTargets {
            webhook: format!("http://{addr}/hook"),
            ..Default::default()
        };
        raise_for_window(
            &store,
            "cid-batch",
            "box-batch",
            &samples,
            hb_time,
            Some(targets),
        );

        for _ in 0..80 {
            if total.load(Ordering::SeqCst) >= 8 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            total.load(Ordering::SeqCst),
            8,
            "all 8 alerts must deliver because send time is outside quiet hours"
        );
        let observed_peak = peak.load(Ordering::SeqCst);
        assert!(
            observed_peak <= 4,
            "concurrent alert pushes must stay at or below 4, got {observed_peak}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn raise_for_window_releases_alert_row_on_http_error_status_and_keeps_on_2xx_body() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);

        let ok_hits = Arc::new(AtomicUsize::new(0));
        let ok_hits_c = Arc::clone(&ok_hits);
        let app = Router::new()
            .route(
                "/rate-limited",
                post(|| async { axum::http::StatusCode::TOO_MANY_REQUESTS }),
            )
            .route(
                "/server-error",
                post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
            )
            .route(
                "/ok-body-error",
                post(move || {
                    let ok_hits = Arc::clone(&ok_hits_c);
                    async move {
                        ok_hits.fetch_add(1, Ordering::SeqCst);
                        (
                            axum::http::StatusCode::OK,
                            r#"{"ok":false,"description":"rejected"}"#,
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let samples = vec![SampleSummary {
            container: "cashpilot-honeygain".into(),
            out: vec![OutboundDest {
                proto: "tcp".into(),
                port: 25,
                class: "public".into(),
                syn_sent: 0,
            }],
        }];

        let count_for = |subject: &str| -> i64 {
            store
                .with_connection(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM alerts WHERE kind = 'activity_mail' AND subject = ?1",
                        [subject],
                        |r| r.get(0),
                    )
                })
                .unwrap()
        };

        raise_for_window(
            &store,
            "cid-429",
            "box-429",
            &samples,
            Utc::now(),
            Some(PushTargets {
                webhook: format!("http://{addr}/rate-limited"),
                ..Default::default()
            }),
        );
        let mut remaining_429 = 1i64;
        for _ in 0..60 {
            remaining_429 = count_for("cid-429:cashpilot-honeygain");
            if remaining_429 == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            remaining_429, 0,
            "HTTP 429 must not count as delivered and must release the alert row"
        );

        raise_for_window(
            &store,
            "cid-500",
            "box-500",
            &samples,
            Utc::now(),
            Some(PushTargets {
                ntfy: format!("http://{addr}/server-error"),
                ..Default::default()
            }),
        );
        let mut remaining_500 = 1i64;
        for _ in 0..60 {
            remaining_500 = count_for("cid-500:cashpilot-honeygain");
            if remaining_500 == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            remaining_500, 0,
            "HTTP 500 must not count as delivered and must release the alert row"
        );

        raise_for_window(
            &store,
            "cid-200",
            "box-200",
            &samples,
            Utc::now(),
            Some(PushTargets {
                ntfy: format!("http://{addr}/ok-body-error"),
                ..Default::default()
            }),
        );
        for _ in 0..60 {
            if ok_hits.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(ok_hits.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            count_for("cid-200:cashpilot-honeygain"),
            1,
            "2xx response with error body must keep today's delivered behaviour"
        );

        server.abort();
    }
}

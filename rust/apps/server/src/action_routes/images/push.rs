//! Delivery is detached from a check. Only the alert row owned by a failed
//! attempt may be released. A newer failure can arrive while HTTP is in flight.
use super::*;
use cashpilot_notifications::{
    Alert, CONFIG_KEY, Channels, DeviceMasks, LocalTime, Payload, Preferences, RowAction,
};

fn local_time(state: &ActionState) -> Option<LocalTime> {
    let now = crate::net_earnings_routes::obligations_now(&state.store, state.images.now())?;
    LocalTime::new(
        now.weekday().to_monday_zero_offset() as u8,
        now.hour() as u8,
        now.minute() as u8,
    )
}

#[derive(Default)]
struct Targets {
    ntfy: String,
    webhook: String,
    token: String,
    chat: String,
}

pub(super) fn build_client() -> Result<reqwest::Client, ()> {
    crate::worker_proxy::outbound_client_builder()?
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ())
}

impl Targets {
    fn configured() -> Self {
        let read = |key| std::env::var(key).unwrap_or_default().trim().to_owned();
        Self {
            ntfy: read("CASHPILOT_NTFY_URL"),
            webhook: read("CASHPILOT_WEBHOOK_URL"),
            token: read("CASHPILOT_TELEGRAM_BOT_TOKEN"),
            chat: read("CASHPILOT_TELEGRAM_CHAT_ID"),
        }
    }

    async fn deliver(&self, payloads: &[Payload]) -> usize {
        if payloads.is_empty() {
            return 0;
        }
        let Ok(client) = build_client() else {
            return 0;
        };
        let mut delivered = 0;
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
            if let Ok(response) = request.send().await
                && response.status().is_success()
            {
                delivered += 1;
            }
        }
        delivered
    }
}

pub(super) async fn send(
    state: &ActionState,
    key: &str,
    row_id: i64,
    alert_id: i64,
    title: &str,
    message: &str,
) -> Result<(), ApiError> {
    send_with_targets(
        state,
        Targets::configured(),
        key,
        row_id,
        alert_id,
        title,
        message,
    )
    .await
}

async fn send_with_targets(
    state: &ActionState,
    targets: Targets,
    key: &str,
    row_id: i64,
    alert_id: i64,
    title: &str,
    message: &str,
) -> Result<(), ApiError> {
    let store = &state.store;
    let channels = Channels {
        ntfy: !targets.ntfy.is_empty(),
        webhook: !targets.webhook.is_empty(),
        telegram: !targets.token.is_empty() && !targets.chat.is_empty(),
    };
    let prefs = match store.get_config(CONFIG_KEY) {
        Ok(raw) => Preferences::load(raw.as_deref()),
        Err(err) => {
            store
                .with_connection(|c| c.execute("DELETE FROM alerts WHERE id=?", [alert_id]))
                .map_err(internal)?;
            return Err(internal(err));
        }
    };
    let masks = DeviceMasks::from_catalog(load_catalog().services().iter().map(|s| s.data()), None);
    let alert = Alert {
        kind: "image_update",
        subject: key,
        title,
        message,
    };
    let plan = prefs.plan(alert, local_time(state), None, channels, &masks);
    let delivered = targets.deliver(plan.payloads()).await;
    if channels.is_enabled() && !plan.payloads().is_empty() {
        crate::metrics_bridge::record_notify_delivery(delivered > 0);
    }

    let mut bell = state.images.bell_update.lock().unwrap();
    if plan.row_action(delivered) == RowAction::Release {
        bell.loaded = false;
        store
            .with_connection(|c| c.execute("DELETE FROM alerts WHERE id=?", [alert_id]))
            .map_err(internal)?;
        return Ok(());
    }
    // Disabled and quiet channels count as handled in _push_alert. A
    // configured attempt that reached no channel can never get this far.
    let mut pushed = bell::marks(store, "image_updates_pushed")?;
    pushed[key] = json!(row_id);
    store
        .set_config("image_updates_pushed", &bell::sorted(&pushed)?)
        .map_err(internal)
}

#[cfg(test)]
mod proxy_tests {
    use super::build_client;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn image_push_client_routes_through_configured_http_proxy_never_direct() {
        const CHILD_ENV: &str = "CASHPILOT_TEST_PUSH_PROXY_TARGET";
        if let Ok(target) = std::env::var(CHILD_ENV) {
            let client = build_client().expect("push build_client must succeed");
            let body: serde_json::Value = client
                .get(&target)
                .send()
                .await
                .expect("proxied push request must succeed")
                .json()
                .await
                .unwrap();
            assert_eq!(body, serde_json::json!({"via": "http-proxy"}));
            return;
        }

        let direct_hits = Arc::new(Mutex::new(0usize));
        let dh = direct_hits.clone();
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = target_listener.accept().await {
                *dh.lock().unwrap() += 1;
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"via\":\"direct\"}",
                    )
                    .await;
            }
        });

        let proxy_hits = Arc::new(Mutex::new(0usize));
        let ph = proxy_hits.clone();
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = proxy_listener.accept().await {
                *ph.lock().unwrap() += 1;
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{\"via\":\"http-proxy\"}",
                    )
                    .await;
            }
        });

        let exe = std::env::current_exe().unwrap();
        let status = tokio::task::spawn_blocking(move || {
            std::process::Command::new(exe)
                .arg("--exact")
                .arg("action_routes::images::push::proxy_tests::image_push_client_routes_through_configured_http_proxy_never_direct")
                .env_remove("http_proxy")
                .env_remove("https_proxy")
                .env_remove("HTTPS_PROXY")
                .env_remove("all_proxy")
                .env_remove("ALL_PROXY")
                .env_remove("no_proxy")
                .env_remove("NO_PROXY")
                .env("HTTP_PROXY", format!("http://{proxy_addr}"))
                .env(CHILD_ENV, format!("http://{target_addr}/notify"))
                .status()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(status.success(), "image push proxy child failed");
        assert_eq!(
            *direct_hits.lock().unwrap(),
            0,
            "image pushes must make 0 direct hits"
        );
        assert_eq!(
            *proxy_hits.lock().unwrap(),
            1,
            "image pushes must hit the configured proxy"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::post};
    use cashpilot_store_server::{OpenOptions, ServerStore};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn image_update_push_records_notify_delivery_metric_only_when_channel_configured() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);
        let auth = Arc::new(
            cashpilot_server_auth::AuthState::new(
                Arc::clone(&store),
                cashpilot_config::secrets::Secret::new("fixture-secret-key-img-push"),
                cashpilot_server_auth::BearerKeys {
                    readonly: None,
                    admin: None,
                    fleet: None,
                    metrics: None,
                },
                0.0,
                cashpilot_server_auth::SecureCookiePolicy::Never,
                false,
            )
            .unwrap(),
        );
        let state = ActionState::new(auth, None);

        let read_metric = |prefix: &str| {
            cashpilot_metrics_api::live::exposition(&json!({}))
                .lines()
                .find_map(|l| {
                    l.strip_prefix(prefix)
                        .and_then(|v| v.trim().parse::<f64>().ok())
                })
                .unwrap_or(0.0)
        };

        // 1. No channel configured -> notify_delivery_total must not increment.
        // Other tests in this process record deliveries on the same counters, so
        // one quiet attempt is enough. A push that counts itself is never quiet.
        let read_totals = || {
            (
                read_metric("cashpilot_notify_delivery_total{result=\"success\"}"),
                read_metric("cashpilot_notify_delivery_total{result=\"error\"}"),
            )
        };
        let mut quiet = false;
        for _ in 0..50 {
            let alert_none: i64 = store
                .with_connection_mut(|c| -> rusqlite::Result<i64> {
                    c.execute(
                        "INSERT INTO alerts (kind, subject, message) VALUES ('image_update', 'k1', 'm1')",
                        [],
                    )?;
                    Ok(c.last_insert_rowid())
                })
                .unwrap();
            let before = read_totals();
            send_with_targets(&state, Targets::default(), "k1", 1, alert_none, "t", "m")
                .await
                .unwrap();
            if read_totals() == before {
                quiet = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            quiet,
            "a push without a channel must not count as a delivery"
        );

        // 2. Configured ntfy channel -> records delivery success.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let app = Router::new().route("/topic", post(|| async { StatusCode::OK }));
            let _ = axum::serve(listener, app).await;
        });
        let alert_ok: i64 = store
            .with_connection_mut(|c| -> rusqlite::Result<i64> {
                c.execute(
                    "INSERT INTO alerts (kind, subject, message) VALUES ('image_update', 'k2', 'm2')",
                    [],
                )?;
                Ok(c.last_insert_rowid())
            })
            .unwrap();
        let targets = Targets {
            ntfy: format!("http://{addr}/topic"),
            ..Targets::default()
        };
        let before_succ = read_metric("cashpilot_notify_delivery_total{result=\"success\"}");
        send_with_targets(&state, targets, "k2", 2, alert_ok, "Update", "Body")
            .await
            .unwrap();
        assert!(
            read_metric("cashpilot_notify_delivery_total{result=\"success\"}") >= before_succ + 1.0,
            "image-update push must increment notify_delivery_total{{result=\"success\"}}"
        );
    }

    #[tokio::test]
    async fn image_update_push_counts_non_2xx_as_error_and_releases_alert_row() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..OpenOptions::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);
        let auth = Arc::new(
            cashpilot_server_auth::AuthState::new(
                Arc::clone(&store),
                cashpilot_config::secrets::Secret::new("fixture-key-img-push-non2xx"),
                cashpilot_server_auth::BearerKeys {
                    readonly: None,
                    admin: None,
                    fleet: None,
                    metrics: None,
                },
                0.0,
                cashpilot_server_auth::SecureCookiePolicy::Never,
                false,
            )
            .unwrap(),
        );
        let state = ActionState::new(auth, None);

        let read_metric = |prefix: &str| {
            cashpilot_metrics_api::live::exposition(&json!({}))
                .lines()
                .find_map(|l| {
                    l.strip_prefix(prefix)
                        .and_then(|v| v.trim().parse::<f64>().ok())
                })
                .unwrap_or(0.0)
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = Router::new()
                .route(
                    "/server-error",
                    post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
                )
                .route(
                    "/rate-limited",
                    post(|| async { StatusCode::TOO_MANY_REQUESTS }),
                );
            let _ = axum::serve(listener, app).await;
        });

        let alert_500: i64 = store
            .with_connection_mut(|c| -> rusqlite::Result<i64> {
                c.execute(
                    "INSERT INTO alerts (kind, subject, message) VALUES ('image_update', 'k500', 'm500')",
                    [],
                )?;
                Ok(c.last_insert_rowid())
            })
            .unwrap();
        let before_err = read_metric("cashpilot_notify_delivery_total{result=\"error\"}");

        send_with_targets(
            &state,
            Targets {
                ntfy: format!("http://{addr}/server-error"),
                ..Targets::default()
            },
            "k500",
            10,
            alert_500,
            "Update",
            "Body",
        )
        .await
        .unwrap();

        assert!(
            read_metric("cashpilot_notify_delivery_total{result=\"error\"}") >= before_err + 1.0,
            "HTTP 500 must increment notify_delivery_total{{result=\"error\"}}"
        );
        let remaining_500: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM alerts WHERE id = ?1",
                    [alert_500],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(remaining_500, 0, "HTTP 500 must release the alert row");
        assert!(
            bell::marks(&store, "image_updates_pushed")
                .unwrap()
                .get("k500")
                .is_none(),
            "HTTP 500 must not mark image_updates_pushed"
        );

        let alert_429: i64 = store
            .with_connection_mut(|c| -> rusqlite::Result<i64> {
                c.execute(
                    "INSERT INTO alerts (kind, subject, message) VALUES ('image_update', 'k429', 'm429')",
                    [],
                )?;
                Ok(c.last_insert_rowid())
            })
            .unwrap();
        let before_err_2 = read_metric("cashpilot_notify_delivery_total{result=\"error\"}");
        send_with_targets(
            &state,
            Targets {
                webhook: format!("http://{addr}/rate-limited"),
                ..Targets::default()
            },
            "k429",
            11,
            alert_429,
            "Update",
            "Body",
        )
        .await
        .unwrap();
        assert!(
            read_metric("cashpilot_notify_delivery_total{result=\"error\"}") >= before_err_2 + 1.0,
            "HTTP 429 must increment notify_delivery_total{{result=\"error\"}}"
        );
        let remaining_429: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM alerts WHERE id = ?1",
                    [alert_429],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(remaining_429, 0, "HTTP 429 must release the alert row");

        server.abort();
    }

    #[tokio::test]
    async fn a_push_counts_by_its_status_and_the_body_is_not_read() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let targets = Targets {
            webhook: format!("http://{}/hook", listener.local_addr().unwrap()),
            ..Default::default()
        };
        // A success status, then a body that never comes whole.
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 4096]).await;
            let head = b"HTTP/1.1 200 OK\r\ncontent-length: 1000000000\r\n\r\nx";
            socket.write_all(head).await.unwrap();
        });
        let payloads = [Payload::Webhook(json!({"message": "hello"}))];
        assert_eq!(targets.deliver(&payloads).await, 1);
        server.await.unwrap();
    }
}

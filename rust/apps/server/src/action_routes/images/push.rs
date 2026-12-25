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
            // notify.send counts completed responses, including non-2xx.
            if let Ok(response) = request.send().await
                && response.bytes().await.is_ok()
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
    let store = &state.store;
    let targets = Targets::configured();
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

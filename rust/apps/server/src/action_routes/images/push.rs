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

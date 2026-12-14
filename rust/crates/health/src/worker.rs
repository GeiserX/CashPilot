use std::time::Duration;

use axum::{Json, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Health;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub worker: String,
    pub heartbeat: Heartbeat,
    pub docker: Docker,
}

/// The caller supplies the URL policy decision, never a UI address or a key.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Heartbeat {
    Unconfigured,
    Refused,
    Configured {
        consecutive_failures: u64,
        last_success_age_ms: u64,
        #[serde(deserialize_with = "heartbeat_stamp")]
        last_heartbeat: String,
        error: Option<HeartbeatError>,
    },
}

// Only the fixed display stamp from worker_api.py belongs on the public endpoint.
fn heartbeat_stamp<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let stamp = String::deserialize(input)?;
    if stamp == "never" {
        return Ok(stamp);
    }
    let valid = stamp.strip_suffix(" UTC").is_some_and(|clock| {
        let mut parts = clock.split(':');
        [24, 60, 60].into_iter().all(|limit| {
            parts.next().is_some_and(|part| {
                part.len() == 2
                    && part.bytes().all(|b| b.is_ascii_digit())
                    && part.parse::<u8>().is_ok_and(|n| n < limit)
            })
        }) && parts.next().is_none()
    });
    if valid {
        Ok(stamp)
    } else {
        Err(serde::de::Error::custom("expected never or HH:MM:SS UTC"))
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeartbeatError {
    Unauthorized,
    Forbidden,
    Connection,
    Preparation,
}

impl HeartbeatError {
    fn message(self) -> &'static str {
        match self {
            Self::Unauthorized => "authentication rejected (401)",
            Self::Forbidden => "authentication rejected (403)",
            Self::Connection => "connection failed",
            Self::Preparation => "internal error preparing the heartbeat",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Docker {
    Reachable,
    Unreachable { outage_ms: u64, proxied: bool },
}

const REFUSAL: &str = concat!(
    "CASHPILOT_UI_URL is plain http:// to a host, which is not a private address, ",
    "so this worker sends the UI nothing: its key would cross the internet unencrypted. ",
    "Set CASHPILOT_UI_URL to an https:// address, or to an http:// address on your own network: ",
    "localhost, a LAN, link-local or Tailscale IP (10.x.x.x, 172.16-31.x.x, 192.168.x.x, ",
    "169.254.x.x, 100.64-127.x.x, or IPv6 fc00::/7 or fe80::/10), a single-label name such as ",
    "cashpilot-ui, or a name under .local, .lan, .home.arpa, .internal or .ts.net. ",
    "Then recreate this container."
);
const PROXY_FIX: &str = concat!(
    "The Docker socket proxy is not answering. Check that the ",
    "cashpilot-socket-proxy container is running (docker compose ps) and ",
    "read its log (docker logs cashpilot-socket-proxy). If the log says the ",
    "upstream Docker socket is unreachable, Docker replaced its socket ",
    "(a Docker update does this): docker restart cashpilot-socket-proxy."
);
const SOCKET_FIX: &str = concat!(
    "Docker socket not available. Mount /var/run/docker.sock to ",
    "enable container management. If it is mounted, Docker may have ",
    "replaced it (a Docker update does this): restart this worker."
);

impl Health for Worker {
    fn report(&self, elapsed: Duration) -> (StatusCode, Json<Value>) {
        let mut body = json!({"status":"ok","worker":self.worker});
        let mut reasons = Vec::new();
        match &self.heartbeat {
            Heartbeat::Unconfigured => {}
            Heartbeat::Refused => {
                reasons.push("not reporting to the UI");
                body["error"] = REFUSAL.into();
            }
            Heartbeat::Configured {
                consecutive_failures,
                last_success_age_ms,
                last_heartbeat,
                error,
            } => {
                let age = Duration::from_millis(*last_success_age_ms).saturating_add(elapsed);
                // Keep the cycle count separate from the longer hung-task window.
                if *consecutive_failures >= 12 || age > Duration::from_secs(16 * 60) {
                    reasons.push("not reporting to the UI");
                    body["last_heartbeat"] = json!(last_heartbeat);
                    body["consecutive_failures"] = consecutive_failures.to_string().into();
                    body["last_success_age"] = format!("{}s", age.as_secs()).into();
                    if let Some(error) = error {
                        body["error"] = error.message().into();
                    }
                }
            }
        }
        if let Docker::Unreachable { outage_ms, proxied } = &self.docker {
            let age = Duration::from_millis(*outage_ms).saturating_add(elapsed);
            if age > Duration::from_secs(10 * 60) {
                reasons.push("cannot reach Docker");
                body["docker_unreachable_for"] = format!("{}s", age.as_secs()).into();
                body["docker"] = Value::from(if *proxied { PROXY_FIX } else { SOCKET_FIX });
            }
        }
        if reasons.is_empty() {
            (StatusCode::OK, Json(body))
        } else {
            body["status"] = "degraded".into();
            body["reason"] = reasons.join("; ").into();
            (StatusCode::SERVICE_UNAVAILABLE, Json(body))
        }
    }
}

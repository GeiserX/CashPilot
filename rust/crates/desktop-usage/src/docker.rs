//! Live Docker adapter for proxied-copy usage units (D02/D03).
//!
//! Ported from Go `usage_sampler.go:33`, `heartbeat_traffic.go:138-173` (`proxiedUnits`,
//! `withProxiedUnits`), and `internal/runtime/proxied.go` (`ReadProxied`).

use crate::sampler::ExtraUnitsReader;
use cashpilot_desktop_app::ContainerInfo;
use cashpilot_docker_engine::{
    DESKTOP_RUNTIME_LABEL, DockerEngine, LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_RUNTIME,
    LABEL_SERVICE, ROLE_TUNNEL,
};
use http::Method;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const STATS_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
struct ContainerSummary {
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(rename = "Names", default)]
    names: Vec<String>,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize)]
struct DockerStatsPayload {
    #[serde(default)]
    networks: Option<BTreeMap<String, DockerNetIface>>,
}

#[derive(Debug, Deserialize)]
struct DockerNetIface {
    #[serde(default)]
    rx_bytes: u64,
    #[serde(default)]
    tx_bytes: u64,
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Build an [`ExtraUnitsReader`] backed by a live [`DockerEngine`], matching Go
/// `withProxiedUnits(a.services.List, a.services.ReadProxiedCopies)`
/// (`usage_sampler.go:33`, `heartbeat_traffic.go:160-173`).
pub fn docker_proxied_units_reader(engine: Arc<DockerEngine>) -> ExtraUnitsReader {
    Arc::new(move |cancel: CancellationToken| {
        let engine = Arc::clone(&engine);
        Box::pin(async move { read_proxied_units(&engine, cancel).await })
    })
}

/// Read all proxied copies on `engine` as [`ContainerInfo`] usage units, attaching each
/// copy's tunnel container ID and tunnel network byte counters (`heartbeat_traffic.go:138-154`).
///
/// CPU and memory are left unknown (`cpu_known: false`, `memory_known: false`), and a failed
/// Docker listing returns `Err` so `sample_usage_once_with_clock` records nothing instead of
/// clearing stall alerts for running proxied copies.
pub async fn read_proxied_units(
    engine: &DockerEngine,
    cancel: CancellationToken,
) -> Result<Vec<ContainerInfo>, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".to_owned());
    }
    let session = engine
        .open_engine_session()
        .await
        .map_err(|e| e.to_string())?;

    let res = read_proxied_units_on_session(&session, cancel).await;
    session.close().await;
    res
}

async fn read_proxied_units_on_session(
    session: &cashpilot_docker_engine::EngineSession,
    cancel: CancellationToken,
) -> Result<Vec<ContainerInfo>, String> {
    let filters = serde_json::json!({
        "label": [
            format!("{LABEL_MANAGED}=true"),
            format!("{LABEL_RUNTIME}={DESKTOP_RUNTIME_LABEL}"),
        ]
    })
    .to_string();
    let path = format!(
        "/containers/json?all=1&filters={}",
        percent_encode_query(&filters)
    );

    let resp = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err("cancelled".to_owned()),
        r = session.request(Method::GET, &path, None, None, LIST_TIMEOUT) => {
            r.map_err(|e| e.to_string())?
        }
    };
    if !resp.status.is_success() {
        return Err(format!("docker list containers returned {}", resp.status));
    }

    let summaries: Vec<ContainerSummary> =
        serde_json::from_slice(&resp.body).map_err(|e| format!("decode containers: {e}"))?;

    // Index tunnels by (slug, proxy_id) -> (tunnel_id, tunnel_running).
    let mut tunnels: BTreeMap<(String, i64), (String, bool)> = BTreeMap::new();
    let mut earners: Vec<(String, i64, String, String)> = Vec::new();

    for c in summaries {
        let labels = c.labels.unwrap_or_default();
        let Some(proxy_raw) = labels.get(LABEL_PROXY) else {
            continue;
        };
        let Ok(proxy_id) = proxy_raw.trim().parse::<i64>() else {
            continue;
        };
        if proxy_id <= 0 {
            continue;
        }
        let slug = labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
        let name = c
            .names
            .first()
            .map(|n| n.trim_start_matches('/').to_owned())
            .unwrap_or_default();
        if slug.is_empty() || name.is_empty() {
            continue;
        }
        let role = labels.get(LABEL_ROLE).map(String::as_str).unwrap_or("");
        if role == ROLE_TUNNEL {
            let running = c.state.eq_ignore_ascii_case("running");
            tunnels.insert((slug, proxy_id), (c.id, running));
        } else {
            earners.push((slug, proxy_id, name, c.state.to_ascii_lowercase()));
        }
    }

    let mut out = Vec::with_capacity(earners.len());
    for (slug, proxy_id, name, status) in earners {
        if cancel.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        let (tunnel_id, rx_bytes, tx_bytes) = match tunnels.get(&(slug.clone(), proxy_id)) {
            Some((tid, true)) => {
                let (rx, tx) = read_tunnel_net_bytes(session, tid, &cancel).await;
                (tid.clone(), rx, tx)
            }
            Some((tid, false)) => (tid.clone(), None, None),
            None => (String::new(), None, None),
        };
        out.push(ContainerInfo {
            slug,
            name,
            status,
            container_id: tunnel_id,
            net_rx_bytes: rx_bytes,
            net_tx_bytes: tx_bytes,
            cpu_known: false,
            memory_known: false,
            ..ContainerInfo::default()
        });
    }
    Ok(out)
}

async fn read_tunnel_net_bytes(
    session: &cashpilot_docker_engine::EngineSession,
    tunnel_id: &str,
    cancel: &CancellationToken,
) -> (Option<u64>, Option<u64>) {
    let path = format!("/containers/{tunnel_id}/stats?stream=false&one-shot=true");
    let resp = tokio::select! {
        biased;
        () = cancel.cancelled() => return (None, None),
        r = session.request(Method::GET, &path, None, None, STATS_TIMEOUT) => {
            match r {
                Ok(resp) if resp.status.is_success() => resp,
                _ => return (None, None),
            }
        }
    };
    let Ok(payload) = serde_json::from_slice::<DockerStatsPayload>(&resp.body) else {
        return (None, None);
    };
    let Some(nets) = payload.networks else {
        return (None, None);
    };
    let mut rx: u64 = 0;
    let mut tx: u64 = 0;
    let mut any = false;
    for (iface, stats) in nets {
        if iface == "lo" {
            continue;
        }
        rx = rx.saturating_add(stats.rx_bytes);
        tx = tx.saturating_add(stats.tx_bytes);
        any = true;
    }
    if any {
        (Some(rx), Some(tx))
    } else {
        (None, None)
    }
}

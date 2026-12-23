//! Live Docker adapter for proxied-copy usage units (D02/D03).
//!
//! Ported from Go `usage_sampler.go:33`, `heartbeat_traffic.go:138-173` (`proxiedUnits`,
//! `withProxiedUnits`), and `internal/runtime/proxied.go` (`ReadProxied`).

use crate::sampler::ExtraUnitsReader;
use cashpilot_desktop_app::ContainerInfo;
use cashpilot_docker_engine::{
    DESKTOP_RUNTIME_LABEL, DockerEngine, LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_RUNTIME,
    LABEL_SERVICE, ROLE_TUNNEL, container_name, is_desktop_container,
};
use http::Method;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const STATS_TIMEOUT: Duration = Duration::from_secs(10);
/// Staged tunnel/earner suffix excluded until promoted (`internal/runtime/proxied.go:321,1795`).
const STAGED_SUFFIX: &str = "-next";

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

    #[derive(Default)]
    struct ProxiedPair {
        earner_name: Option<String>,
        earner_status: Option<String>,
        tunnel_id: Option<String>,
        tunnel_running: bool,
    }

    // Group containers by `(slug, proxy_id)` matching Go `proxiedPairs`
    // (`internal/runtime/proxied.go:1792-1813`): exclude staged `-next` containers and
    // emit one unit per pair, including tunnel-only copies with `status = "missing"`.
    let mut pairs: BTreeMap<(String, i64), ProxiedPair> = BTreeMap::new();

    for c in summaries {
        let labels = c.labels.unwrap_or_default();
        if !is_desktop_container(&labels) {
            continue;
        }
        let name = c
            .names
            .first()
            .map(|n| n.trim_start_matches('/').to_owned())
            .unwrap_or_default();
        if name.ends_with(STAGED_SUFFIX) {
            continue;
        }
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
        if slug.is_empty() {
            continue;
        }
        let entry = pairs.entry((slug, proxy_id)).or_default();
        let role = labels.get(LABEL_ROLE).map(String::as_str).unwrap_or("");
        if role == ROLE_TUNNEL {
            entry.tunnel_id = Some(c.id);
            entry.tunnel_running = c.state.eq_ignore_ascii_case("running");
        } else if !name.is_empty() {
            entry.earner_name = Some(name);
            entry.earner_status = Some(c.state.to_ascii_lowercase());
        }
    }

    let mut out = Vec::with_capacity(pairs.len());
    for ((slug, proxy_id), pair) in pairs {
        if cancel.is_cancelled() {
            return Err("cancelled".to_owned());
        }
        let name = pair
            .earner_name
            .unwrap_or_else(|| format!("{}-p{proxy_id}", container_name(&slug, 1)));
        let status = pair.earner_status.unwrap_or_else(|| "missing".to_owned());
        let (tunnel_id, rx_bytes, tx_bytes) = match pair.tunnel_id {
            Some(tid) if pair.tunnel_running => {
                let (rx, tx) = read_tunnel_net_bytes(session, &tid, &cancel).await;
                // Cut short, so its missing counters are no reading.
                if cancel.is_cancelled() {
                    return Err("cancelled".to_owned());
                }
                (tid, rx, tx)
            }
            Some(tid) => (tid, None, None),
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
            proxy_id,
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

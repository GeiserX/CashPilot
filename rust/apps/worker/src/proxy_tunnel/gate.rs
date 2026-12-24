//! Isolated tunnels and their gates (`app/proxy_tunnel.py:1323-1778`).
//!
//! Copies with `NET_ADMIN`, `NET_RAW`, or `/dev/net/tun` run inside an `inner` container
//! (`cp-inner`) on an internal `macvlan` network whose only peer is a `gate` container
//! (`cp-tunnel` with `gate=1` and `ip_forward=1`).

use std::{collections::BTreeMap, io::Write};

use cashpilot_tunnel_spec::{
    GATE_SLUG, LABEL_GATE, LABEL_GATE_OF, SECRET_KEYS, SidecarSpec, gate_name, hostname_for, is_ip,
    redact, sidecar_create_body,
};
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use serde_json::{Value, json};

use crate::{
    deploy::proxy_refusal,
    guards::{id_of, label, name_of, status_of},
    i18n::t,
    proxy_tunnel::{
        ProxyError, SIDECAR_STOP_SECONDS, TRIP_EXIT, resolve_tunnel_image,
        sidecar::{
            container_dns, container_network_bridge, exit_code_of, exited_killed, exited_tripped,
            get_container, is_live, put_secret_files, read_secret_file_or_raise, wait_ready,
        },
    },
    state::{LABEL_DEPLOYED_BY, WorkerState},
};

const ISOLATED_CAPS: [&str; 2] = ["NET_ADMIN", "NET_RAW"];

pub fn is_isolated(tunnel: Option<&Value>) -> bool {
    tunnel
        .and_then(|t| label(t, LABEL_GATE))
        .is_some_and(|s| !s.is_empty())
}

pub fn needs_isolation(cap_add: Option<&[String]>, devices: Option<&[String]>) -> bool {
    let has_cap = cap_add.is_some_and(|caps| {
        caps.iter().any(|c| {
            let up = c.to_ascii_uppercase();
            let norm = up.strip_prefix("CAP_").unwrap_or(&up);
            ISOLATED_CAPS.contains(&norm)
        })
    });
    let has_dev = devices.is_some_and(|d| !d.is_empty());
    has_cap || has_dev
}

pub fn member_needs_isolation(member: &Value) -> bool {
    let caps: Vec<String> = member
        .pointer("/HostConfig/CapAdd")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let devs: Vec<String> = member
        .pointer("/HostConfig/Devices")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|d| d.get("PathOnHost").and_then(Value::as_str))
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    needs_isolation(Some(&caps), Some(&devs))
}

pub async fn gate_of(state: &WorkerState, tunnel: &Value) -> Result<Option<Value>, DockerError> {
    let Some(tag) = label(tunnel, LABEL_GATE).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(gate) = get_container(state, &gate_name(tag)).await? else {
        return Ok(None);
    };
    if label(&gate, LABEL_GATE_OF) == Some(tag) {
        Ok(Some(gate))
    } else {
        Ok(None)
    }
}

pub async fn gate_running(state: &WorkerState, tunnel: &Value) -> Result<bool, DockerError> {
    let gate = gate_of(state, tunnel).await?;
    Ok(gate.as_ref().is_some_and(|g| status_of(g) == "running"))
}

pub async fn gate_serves(state: &WorkerState, tunnel: &Value, retry_transient: bool) -> bool {
    if !is_isolated(Some(tunnel)) {
        return true;
    }
    match gate_running(state, tunnel).await {
        Ok(up) => up,
        Err(err) => {
            let transient = matches!(
                err,
                DockerError::Timeout | DockerError::Connect(_) | DockerError::Protocol(_)
            );
            if !retry_transient || !transient {
                return false;
            }
            gate_running(state, tunnel).await.unwrap_or(false)
        }
    }
}

/// Remove the gate container and its internal macvlan network (`proxy_tunnel._drop_gate`).
pub async fn drop_gate(state: &WorkerState, tag: &str) {
    let name = gate_name(tag);
    if let Ok(Some(gate)) = get_container(state, &name).await
        && label(&gate, LABEL_GATE_OF) == Some(tag)
    {
        let cid = id_of(&gate);
        let _ = state
            .docker
            .stop_container(cid, Some(SIDECAR_STOP_SECONDS))
            .await;
        let _ = state
            .docker
            .remove_container_and_anonymous_volumes(cid)
            .await;
    }
    if let Ok(net) = state.docker.inspect_network(&name).await
        && net
            .pointer("/Labels")
            .and_then(|l| l.get(LABEL_GATE_OF))
            .and_then(Value::as_str)
            == Some(tag)
    {
        let _ = state.docker.remove_network(&name).await;
    }
}

/// Stop the gate of an isolated tunnel (`proxy_tunnel._stop_gate`).
pub async fn stop_gate(
    state: &WorkerState,
    tunnel: &Value,
    strict: bool,
) -> Result<(), ProxyError> {
    if !is_isolated(Some(tunnel)) {
        return Ok(());
    }
    let gate = match gate_of(state, tunnel).await {
        Ok(g) => g,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not stop the gate of {}: {}",
                name_of(tunnel),
                redact::redact(&err.to_string(), &[])
            );
            return if strict {
                Err(ProxyError::Docker(err))
            } else {
                Ok(())
            };
        }
    };
    if let Some(g) = gate
        && is_live(&g)
        && let Err(err) = state
            .docker
            .stop_container(id_of(&g), Some(SIDECAR_STOP_SECONDS))
            .await
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not stop the gate of {}: {}",
            name_of(tunnel),
            redact::redact(&err.to_string(), &[])
        );
        if strict {
            return Err(ProxyError::Docker(err));
        }
    }
    Ok(())
}

/// Create or verify the internal `macvlan` network for an isolated gate (`proxy_tunnel._gate_network`).
pub async fn gate_network(state: &WorkerState, tag: &str) -> Result<String, ProxyError> {
    let name = gate_name(tag);
    match state.docker.inspect_network(&name).await {
        Ok(net) => {
            if net
                .pointer("/Labels")
                .and_then(|l| l.get(LABEL_GATE_OF))
                .and_then(Value::as_str)
                != Some(tag)
            {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.network_named_cashpilot_did_not",
                    json!({"name": name}),
                )));
            }
            Ok(name)
        }
        Err(DockerError::NotFound(_)) => {
            let body = json!({
                "Name": name,
                "Driver": "macvlan",
                "Internal": true,
                "Labels": {
                    MANAGED_LABEL: "true",
                    LABEL_DEPLOYED_BY: "worker",
                    LABEL_GATE_OF: tag,
                },
            });
            state
                .docker
                .create_network(&body)
                .await
                .map_err(ProxyError::Docker)?;
            Ok(name)
        }
        Err(err) => Err(ProxyError::Docker(err)),
    }
}

/// Stop a failed gate and remove it only once Docker confirms an ordinary exit.
pub async fn retire_failed_gate(state: &WorkerState, gate_id: &str) -> Result<bool, DockerError> {
    let _ = state
        .docker
        .stop_container(gate_id, Some(SIDECAR_STOP_SECONDS))
        .await;
    let Some(gate) = get_container(state, gate_id).await? else {
        return Ok(true);
    };
    let st = status_of(&gate);
    if matches!(st, "exited" | "dead") && exit_code_of(&gate) == Some(TRIP_EXIT) {
        return Ok(true);
    }
    if !matches!(st, "created" | "exited" | "dead") {
        return Ok(false);
    }
    match state
        .docker
        .remove_container_and_anonymous_volumes(gate_id)
        .await
    {
        Ok(()) | Err(DockerError::NotFound(_)) => Ok(true),
        Err(err) => Err(err),
    }
}

/// Start a fresh gate for an isolated tunnel and push `gate_ip` into the inner tunnel
/// (`proxy_tunnel._gate_up`).
pub async fn gate_up(
    state: &WorkerState,
    tunnel: &Value,
    keep_trip: bool,
    retry_gate: Option<&str>,
    cap_copy: Option<&str>,
) -> Result<(), ProxyError> {
    let Some(tag) = label(tunnel, LABEL_GATE).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let tid = id_of(tunnel);
    let gname = gate_name(tag);
    let mut files = BTreeMap::new();
    for key in SECRET_KEYS {
        let val = read_secret_file_or_raise(state, tid, key)
            .await
            .map_err(|err| {
                let d = proxy_refusal(&err).unwrap_or_else(|| err.to_string());
                ProxyError::tunnel(t(
                    "err.proxy_tunnel.gate_could_not_start",
                    json!({"detail": d}),
                ))
            })?
            .unwrap_or_default();
        files.insert(key.to_owned(), val);
    }
    files.insert("gate".to_owned(), "1".to_owned());
    let secrets = redact::file_secrets(&files);

    let map_gate_err = |err: DockerError| {
        let d = proxy_refusal(&err).unwrap_or_else(|| err.to_string());
        ProxyError::tunnel(redact::redact(
            &t(
                "err.proxy_tunnel.gate_could_not_start",
                json!({"detail": d}),
            ),
            &secrets,
        ))
    };

    // Both can be refused by the owner's settings: before the old gate is touched.
    let bridge_net = container_network_bridge(state).await?;
    let dns = container_dns(state, bridge_net.as_deref())?;

    if let Some(old) = get_container(state, &gname).await.map_err(&map_gate_err)? {
        if label(&old, LABEL_GATE_OF) != Some(tag) {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.container_named_cashpilot_did_not",
                json!({"final": gname}),
            )));
        }
        let old_id = id_of(&old);
        let preserve_trip = keep_trip && retry_gate != Some(old_id);
        let stop_res = state
            .docker
            .stop_container(old_id, Some(SIDECAR_STOP_SECONDS))
            .await;
        if let Err(err) = stop_res {
            if let Some(copy) = cap_copy {
                super::watchdog::hold_copies_and_stop_gate(state, tunnel, Some(copy)).await;
                return Err(ProxyError::TunnelTripped {
                    message: format!("{copy}: {}", t("fleet.copy.tripped", json!({}))),
                });
            }
            return Err(map_gate_err(err));
        }
        let reloaded = if preserve_trip {
            get_container(state, old_id)
                .await
                .map_err(&map_gate_err)?
                .unwrap_or(old.clone())
        } else {
            old.clone()
        };
        if preserve_trip {
            if let Some(copy) = cap_copy
                && (exited_tripped(Some(&reloaded))
                    || exited_killed(Some(&reloaded))
                    || is_live(&reloaded))
            {
                super::watchdog::hold_copies_and_stop_gate(state, tunnel, Some(copy)).await;
                return Err(ProxyError::TunnelTripped {
                    message: format!("{copy}: {}", t("fleet.copy.tripped", json!({}))),
                });
            }
            if exited_tripped(Some(&reloaded)) {
                return Err(ProxyError::tunnel(t(
                    "err.proxy_tunnel.gate_could_not_start",
                    json!({"detail": format!("{} tripped its watchdog", name_of(&reloaded))}),
                )));
            }
        }
        state
            .docker
            .remove_container_and_anonymous_volumes(old_id)
            .await
            .map_err(&map_gate_err)?;
    }

    let net_name = gate_network(state, tag).await?;
    let image = resolve_tunnel_image(state)?;
    let host = hostname_for(&gname);
    let body = sidecar_create_body(&SidecarSpec {
        image: &image,
        slug: GATE_SLUG,
        proxy_id: None,
        network: bridge_net.as_deref(),
        dns: dns.as_deref(),
        hostname: &host,
        tunnel_for: None,
        gate_tag: None,
        gate_of: Some(tag),
        isolated_inner: false,
    });

    let gate_id = state
        .docker
        .create_container(&gname, &body)
        .await
        .map_err(&map_gate_err)?;
    state
        .proxied
        .pending_gate_stops
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(tid);

    let res: Result<(), ProxyError> = async {
        state
            .docker
            .connect_network(&net_name, &gate_id, &json!({}))
            .await
            .map_err(&map_gate_err)?;
        put_secret_files(state, &gate_id, &files)
            .await
            .map_err(|_| {
                ProxyError::tunnel(t(
                    "err.proxy_tunnel.could_not_hand_gate_settings",
                    json!({}),
                ))
            })?;
        state
            .docker
            .start_container(&gate_id)
            .await
            .map_err(&map_gate_err)?;
        wait_ready(state, &gate_id, state.proxied.ready_timeout).await?;
        let gate_inspected = get_container(state, &gate_id)
            .await
            .map_err(&map_gate_err)?
            .ok_or_else(|| {
                ProxyError::tunnel(t("err.proxy_tunnel.gate_got_no_address", json!({})))
            })?;
        let address = gate_inspected
            .pointer(&format!("/NetworkSettings/Networks/{gname}/IPAddress"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !is_ip(Some(address)) {
            return Err(ProxyError::tunnel(t(
                "err.proxy_tunnel.gate_got_no_address",
                json!({}),
            )));
        }
        let mut ip_file = BTreeMap::new();
        ip_file.insert("gate_ip".to_owned(), address.to_owned());
        put_secret_files(state, tid, &ip_file).await.map_err(|_| {
            ProxyError::tunnel(t("err.proxy_tunnel.could_not_hand_gate_address", json!({})))
        })?;
        Ok(())
    }
    .await;

    if let Err(err) = res {
        match retire_failed_gate(state, &gate_id).await {
            Ok(true) => {}
            Ok(false) => {
                state
                    .proxied
                    .failed_gates
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(tid.to_owned(), gate_id);
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not confirm {gname} stopped; will retry"
                );
            }
            Err(cleanup) => {
                state
                    .proxied
                    .failed_gates
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(tid.to_owned(), gate_id);
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not remove the gate {gname}: {}",
                    redact::redact(&cleanup.to_string(), &secrets)
                );
            }
        }
        return Err(err.redact_with(&secrets));
    }
    Ok(())
}

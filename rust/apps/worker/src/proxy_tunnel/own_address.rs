//! Compares the exits of running tunnels with this box's current public address.
//!
//! `cp-watch` compares a tunnel's exit with the address the box had when the tunnel started.
//! The worker covers a change of that address while the tunnel runs: when the two differ, it
//! asks the tunnel for its exit now, and an exit equal to the box's current address counts as
//! a watchdog trip.

use std::{future::Future, io::Write, sync::Arc, time::Duration};

use cashpilot_tunnel_spec::LABEL_PROXY;
use cashpilot_worker_runtime::{DockerError, MANAGED_LABEL};
use serde_json::{Value, json};

use crate::{
    guards::{id_of, label, name_of, status_of},
    heartbeat::public_ip,
    state::WorkerState,
};

use super::{
    markers, ops,
    sidecar::{self, is_earner, is_live, is_tunnel, started_at},
    watchdog,
};

/// How long the worker waits for the answer of a probe, which ends itself after 45 s.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a finding waits for a deploy, start or stop on the same proxy to finish.
const LOCK_WAIT: Duration = Duration::from_secs(60);

/// Why a tunnel has to stop.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reason {
    /// Its exit is this box's own address.
    OwnAddress,
    /// The watchdog stopped every copy in it, but the tunnel itself still runs.
    LeftRunning,
}

struct Finding {
    reason: Reason,
    proxy_id: i64,
    /// `StartedAt` of the run that was looked at.
    run: String,
}

/// `work`, or `None` as soon as the worker shuts down.
async fn unless_stopping<T>(state: &WorkerState, work: impl Future<Output = T>) -> Option<T> {
    let mut stop = state.shutdown_rx();
    tokio::select! {
        biased;
        _ = stop.wait_for(|s| *s) => None,
        out = work => Some(out),
    }
}

/// One round over every running tunnel. Each tunnel is checked in its own task, so a slow one
/// holds up no other. No lock is held during the lookup or a probe.
pub async fn check_round(state: &Arc<WorkerState>) {
    let Some(Some((tunnels, copies_run))) = unless_stopping(state, running_tunnels(state)).await
    else {
        return;
    };
    let mut fence_changed = false;
    let own = if copies_run {
        let Some(own) = unless_stopping(state, ops::refresh_own_egress_ip(state)).await else {
            return;
        };
        fence_changed = crate::lan_fence::set_egress_ip(state, own.as_deref());
        own.as_deref().and_then(public_ip)
    } else {
        None
    };

    let mut checks = tokio::task::JoinSet::new();
    for tunnel_id in tunnels {
        let state = state.clone();
        let own = own.clone();
        checks.spawn(async move { check_tunnel(&state, &tunnel_id, own.as_deref()).await });
    }
    let checked = async {
        while let Some(res) = checks.join_next().await {
            if res.is_err_and(|err| err.is_panic()) {
                let _ = writeln!(
                    std::io::stderr(),
                    "ERROR: The own-address check of a tunnel panicked — continuing"
                );
            }
        }
    };
    // As after a heartbeat that sees a new address.
    let fenced = async {
        if fence_changed {
            let reconcile = crate::loops::run_fence_reconcile_isolated(state.clone());
            let _ = unless_stopping(state, reconcile).await;
        }
    };
    tokio::join!(checked, fenced);
}

/// The ids of the running tunnels, and whether any proxied copy runs. `None` without a tunnel.
async fn running_tunnels(state: &WorkerState) -> Option<(Vec<String>, bool)> {
    let filters = json!({"label": [format!("{MANAGED_LABEL}=true"), LABEL_PROXY]});
    let listed = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await
        .ok()?;
    let tunnels: Vec<String> = listed
        .iter()
        .filter(|c| is_tunnel(Some(c), None) && status_of(c) == "running")
        .map(|c| id_of(c).to_owned())
        .collect();
    let copies_run = listed.iter().any(|c| is_earner(Some(c)) && is_live(c));
    (!tunnels.is_empty()).then_some((tunnels, copies_run))
}

async fn check_tunnel(state: &WorkerState, tunnel_id: &str, own: Option<&str>) {
    let Some(Some(found)) = unless_stopping(state, look(state, tunnel_id, own)).await else {
        return;
    };
    let lock = state.proxied.proxy_lock(found.proxy_id);
    let waited = unless_stopping(state, tokio::time::timeout(LOCK_WAIT, lock.lock())).await;
    let Some(Ok(_guard)) = waited else {
        return;
    };
    // A deploy, start, stop or move may have run since: only the run that was looked at counts.
    let Ok(tunnel) = state.docker.inspect_container(tunnel_id).await else {
        return;
    };
    if status_of(&tunnel) != "running" || started_at(&tunnel) != found.run {
        return;
    }
    // This box may have another address since: the next round compares with that one.
    if found.reason == Reason::OwnAddress {
        let now = ops::last_own_egress_ip(state).and_then(|ip| public_ip(&ip));
        if now.is_some_and(|now| own != Some(now.as_str())) {
            return;
        }
    }
    let Ok(members) = sidecar::members(state, &tunnel).await else {
        return;
    };
    if found.reason == Reason::LeftRunning && !all_stopped_by_watchdog(state, &members) {
        return;
    }
    let Ok(copies) = watchdog::copies_in(state, &members).await else {
        return;
    };
    let why = match found.reason {
        Reason::OwnAddress => "leaves from this box's own public address",
        Reason::LeftRunning => "still runs after the watchdog stopped its copies",
    };
    let _ = writeln!(
        std::io::stderr(),
        "WARNING: The tunnel {} {why}. It stops, and its copies stay stopped until you start them",
        name_of(&tunnel)
    );
    watchdog::trip_running_tunnel(state, &tunnel, &members, &copies).await;
}

/// Read one tunnel without a lock. `None` when nothing has to change or something is unknown.
async fn look(state: &WorkerState, tunnel_id: &str, own: Option<&str>) -> Option<Finding> {
    let tunnel = state.docker.inspect_container(tunnel_id).await.ok()?;
    if status_of(&tunnel) != "running" {
        return None;
    }
    let proxy_id = label(&tunnel, LABEL_PROXY)?.parse::<i64>().ok()?;
    let members = sidecar::members(state, &tunnel).await.ok()?;
    let reason = if members.iter().any(is_live) {
        let own = own?;
        // `cp-watch` compares every probe of its own with the address recorded at the start.
        let recorded = sidecar::read_secret_file(state, tunnel_id, "own_ip").await;
        if recorded.as_deref().and_then(public_ip).as_deref() == Some(own) {
            return None;
        }
        if live_exit(state, &tunnel, own).await? != own {
            return None;
        }
        Reason::OwnAddress
    } else if all_stopped_by_watchdog(state, &members) {
        Reason::LeftRunning
    } else {
        return None;
    };
    Some(Finding {
        reason,
        proxy_id,
        run: started_at(&tunnel).to_owned(),
    })
}

fn all_stopped_by_watchdog(state: &WorkerState, members: &[Value]) -> bool {
    let Ok(tripped) = markers::tripped_copies(&state.proxied, &state.data_dir) else {
        return false;
    };
    !members.is_empty()
        && members
            .iter()
            .all(|m| !is_live(m) && tripped.contains(&watchdog::watchdog_name(m)))
}

/// The address `tunnel` reaches the internet from now, in the form `public_ip` gives.
async fn live_exit(state: &WorkerState, tunnel: &Value, own: &str) -> Option<String> {
    let cmd: Vec<String> = cashpilot_socket_policy::TUNNEL_PROBE_COMMAND
        .iter()
        .map(|&arg| arg.to_owned())
        .collect();
    let probe = state.docker.exec_run(id_of(tunnel), &cmd);
    let answer = tokio::time::timeout(state.proxied.own_ip_probe_timeout, probe).await;
    let (exit, result) = read_answer(answer.unwrap_or(Err(DockerError::Timeout)), own);
    let _ = writeln!(
        std::io::stderr(),
        "INFO: Checked the exit of the tunnel {}: {result}",
        name_of(tunnel)
    );
    exit
}

/// The exit in a probe's answer, and what the log says about it.
fn read_answer(
    answer: Result<(Option<i64>, String), DockerError>,
    own: &str,
) -> (Option<String>, &'static str) {
    let exit = match answer {
        Ok((Some(0), out)) => out
            .trim()
            .lines()
            .last()
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .and_then(|answer| answer.get("ip").and_then(Value::as_str).and_then(public_ip)),
        Err(err) if crate::read_routes::proxy_refusal(&err).is_some() => {
            return (
                None,
                "the Docker socket proxy refused the probe, so nothing changes. \
                 Give the socket proxy the same version as this worker",
            );
        }
        _ => None,
    };
    let result = match exit.as_deref() {
        None => "no usable answer, so nothing changes until the next check",
        Some(ip) if ip == own => "it is this box's own public address",
        Some(_) => "it is not this box's public address",
    };
    (exit, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_probe_is_told_apart_from_one_without_an_answer() {
        let own = "8.8.4.4";
        let refused = DockerError::Api {
            status: 403,
            message: "sockguard:exec command is not allowlisted".into(),
        };
        let (exit, said) = read_answer(Err(refused), own);
        assert_eq!(exit, None);
        assert!(said.contains("socket proxy") && said.contains("same version"));

        for other in [
            Err(DockerError::Timeout),
            Err(DockerError::Api {
                status: 500,
                message: "exec failed".into(),
            }),
            Ok((Some(1), String::new())),
        ] {
            let (exit, said) = read_answer(other, own);
            assert_eq!(exit, None);
            assert!(!said.contains("socket proxy"));
        }
        let (exit, said) = read_answer(Ok((Some(0), format!(r#"{{"ip":"{own}"}}"#))), own);
        assert_eq!(exit.as_deref(), Some(own));
        assert!(!said.contains(own));
    }
}

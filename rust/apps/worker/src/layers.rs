//! Security layers facts and gVisor check cache (`app/layers.py`).
//!
//! Reports `system_info.layers` for heartbeats: Docker's registered runtimes
//! (and whether each is gVisor with `--network=host` / `--net-raw`), KVM
//! availability on Linux, environment-variable runtime pins, socket-proxy
//! allowed runtimes, and the last `POST /api/layers/gvisor-check` result.

use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::http::Method;
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};

use crate::state::WorkerState;

/// Seconds `report()` caches Docker's `/info` (`layers.INFO_TTL`).
pub const INFO_TTL: Duration = Duration::from_secs(120);
const INFO_TIMEOUT: Duration = Duration::from_secs(5);

/// Runtimes allowed by the shipped socket proxy policy (`socket_policy.ALLOWED_RUNTIMES`).
pub const PROXY_ALLOWED_RUNTIMES: &[&str] =
    &["runc", "runsc", "runsc-hostnet", "runsc-hostnet-raw"];

/// Cached Docker `/info` and last gVisor self-test result.
#[derive(Default)]
pub struct LayersCache {
    info: Mutex<Option<(Instant, Value)>>,
    last_check: Mutex<Option<Value>>,
}

impl LayersCache {
    /// Store the last `POST /api/layers/gvisor-check` result (`layers.set_last_check`)
    /// and invalidate cached `/info` so the next heartbeat picks up fresh runtimes.
    pub fn set_last_check(&self, result: Value) {
        *self.last_check.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        *self.info.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn last_check(&self) -> Option<Value> {
        self.last_check
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Docker's `/info`, cached for `INFO_TTL` (`layers.docker_info`).
    pub async fn docker_info(&self, docker: &DockerClient, fresh: bool) -> Option<Value> {
        let now = Instant::now();
        if !fresh {
            let guard = self.info.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, val)) = guard.as_ref()
                && now.duration_since(*at) < INFO_TTL
            {
                return Some(val.clone());
            }
        }
        let reply = docker
            .request_with_timeout(Method::GET, "/info", None, INFO_TIMEOUT)
            .await
            .ok()?;
        if reply.status != 200 {
            return None;
        }
        let fetched = reply.json().ok()?;
        if !fetched.is_object() {
            return None;
        }
        *self.info.lock().unwrap_or_else(|e| e.into_inner()) = Some((now, fetched.clone()));
        Some(fetched)
    }

    /// Build `system_info.layers` for the heartbeat (`app/layers.py:report`).
    pub async fn report(&self, state: &WorkerState) -> Value {
        let info = self.docker_info(&state.docker, false).await;
        let runtimes = info
            .as_ref()
            .and_then(|i| i.get("Runtimes"))
            .and_then(runtime_facts);
        let default_runtime = info
            .as_ref()
            .and_then(|i| i.get("DefaultRuntime"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let proxy_runtimes: Option<Vec<&str>> = state
            .docker_proxied
            .then(|| PROXY_ALLOWED_RUNTIMES.to_vec());
        let default_pin = state.container_runtime.as_deref().filter(|s| !s.is_empty());
        let pins = if let Some(err) = state.container_runtime_overrides_error.as_deref() {
            json!({
                "default": default_pin,
                "overrides": {},
                "error": err,
            })
        } else {
            json!({
                "default": default_pin,
                "overrides": state.container_runtime_overrides,
            })
        };
        json!({
            "runtimes": runtimes,
            "default_runtime": default_runtime,
            "kvm": kvm(Path::new("/sys"), &state.docker_host),
            "pins": pins,
            "proxy_runtimes": proxy_runtimes,
            "gvisor_check": self.last_check(),
        })
    }
}

fn spec_args(spec: &Value) -> Vec<&str> {
    let from_key = |key: &str| -> Option<Vec<&str>> {
        let arr = spec.get(key)?.as_array()?;
        let items: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        (!items.is_empty()).then_some(items)
    };
    from_key("runtimeArgs")
        .or_else(|| from_key("args"))
        .unwrap_or_default()
}

/// `"gvisor"` or `"runc"` for a runtime name, judged from what the daemon registered (`app/layers.py:kind`).
pub fn kind(runtime: &str, facts: Option<&[Value]>) -> &'static str {
    if let Some(list) = facts {
        for f in list {
            if f.get("name").and_then(Value::as_str) == Some(runtime) {
                return if f.get("gvisor").and_then(Value::as_bool) == Some(true) {
                    "gvisor"
                } else {
                    "runc"
                };
            }
        }
    }
    if runtime.starts_with("runsc") {
        "gvisor"
    } else {
        "runc"
    }
}

fn has_flag(args: &[&str], flag: &str, value: Option<&str>) -> bool {
    for (i, arg) in args.iter().enumerate() {
        let (name, sep_val) = match arg.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (*arg, None),
        };
        if name != flag {
            continue;
        }
        match value {
            None => {
                return sep_val.is_none_or(|v| v.eq_ignore_ascii_case("true") || v == "1");
            }
            Some(want) => {
                if let Some(v) = sep_val {
                    return v == want;
                }
                return args.get(i + 1).is_some_and(|next| *next == want);
            }
        }
    }
    false
}

/// One entry per runtime Docker registered (`app/layers.py:runtime_facts`), sorted by name.
pub fn runtime_facts(runtimes: &Value) -> Option<Vec<Value>> {
    let map = runtimes.as_object()?;
    let mut names: Vec<&String> = map.keys().collect();
    names.sort();
    let mut facts = Vec::with_capacity(names.len());
    for name in names {
        let spec = map.get(name).unwrap_or(&Value::Null);
        let path = spec.get("path").and_then(Value::as_str).unwrap_or("");
        let args = spec_args(spec);
        let gvisor = if !path.is_empty() {
            Path::new(path)
                .file_name()
                .and_then(|f| f.to_str())
                .is_some_and(|f| f.starts_with("runsc"))
        } else {
            name.starts_with("runsc")
        };
        let hostnet = gvisor && has_flag(&args, "--network", Some("host"));
        let net_raw = gvisor && has_flag(&args, "--net-raw", None);
        facts.push(json!({
            "name": name,
            "gvisor": gvisor,
            "hostnet": hostnet,
            "net_raw": net_raw,
        }));
    }
    Some(facts)
}

/// Whether `docker_host` points to the local machine (`app/gpu.py:local_endpoint`).
pub fn is_local_docker_endpoint(docker_host: &str) -> bool {
    let trimmed = docker_host.trim();
    trimmed.is_empty() || trimmed.starts_with("unix://") || trimmed.starts_with("npipe://")
}

/// Whether the Linux host running Docker has KVM (`/sys/class/misc/kvm`, `app/layers.py:kvm`).
/// Returns `None` when not on Linux, when Docker is remote, or when sysfs is unreadable.
pub fn kvm(sysfs: &Path, docker_host: &str) -> Option<bool> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    if !is_local_docker_endpoint(docker_host) {
        return None;
    }
    let misc = sysfs.join("class").join("misc");
    if !misc.is_dir() {
        return None;
    }
    Some(misc.join("kvm").exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a clean read on Docker's own machine may say that a host has no KVM.
    #[test]
    fn kvm_is_unknown_unless_this_machine_can_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let linux = |answer| cfg!(target_os = "linux").then_some(answer);
        let local = "unix:///run/cashpilot-docker/docker.sock";
        assert_eq!(kvm(dir.path(), local), None, "no sysfs");
        std::fs::create_dir_all(dir.path().join("class/misc")).unwrap();
        assert_eq!(kvm(dir.path(), local), linux(false));
        std::fs::create_dir(dir.path().join("class/misc/kvm")).unwrap();
        assert_eq!(kvm(dir.path(), local), linux(true));
        for remote in ["tcp://10.0.0.5:2375", "ssh://admin@nas"] {
            assert_eq!(kvm(dir.path(), remote), None, "{remote}");
        }
    }

    #[test]
    fn runtime_facts_parses_gvisor_flags_and_sorts() {
        let runtimes = json!({
            "runsc-hostnet-raw": {
                "path": "/usr/bin/runsc",
                "runtimeArgs": ["--network=host", "--net-raw"]
            },
            "runc": {
                "path": "runc"
            },
            "runsc-hostnet": {
                "path": "/usr/local/bin/runsc",
                "runtimeArgs": ["--network", "host"]
            }
        });
        let facts = runtime_facts(&runtimes).unwrap();
        assert_eq!(facts.len(), 3);
        assert_eq!(
            facts[0],
            json!({"name": "runc", "gvisor": false, "hostnet": false, "net_raw": false})
        );
        assert_eq!(
            facts[1],
            json!({"name": "runsc-hostnet", "gvisor": true, "hostnet": true, "net_raw": false})
        );
        assert_eq!(
            facts[2],
            json!({"name": "runsc-hostnet-raw", "gvisor": true, "hostnet": true, "net_raw": true})
        );
    }

    #[test]
    fn runtime_facts_returns_none_for_non_object() {
        assert!(runtime_facts(&Value::Null).is_none());
        assert!(runtime_facts(&json!([])).is_none());
    }
}

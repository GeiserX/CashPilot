//! What the LAN fence needs beside the containers: its settings, its network, its helper and the
//! public addresses of the user.

use crate::docker::{LiveDocker, ours, summaries};
use crate::fleet::Fleet;
use cashpilot_desktop_app::{BoxFuture, ContainerError, ContainerRuntime, DesktopApp};
use cashpilot_desktop_fence::docker::{FENCE_NETWORK, LABEL_ROLE, Summary, is_desktop_container};
use cashpilot_desktop_fence::lanfence::{
    FENCE_HELPER_NAME, FENCE_HELPER_TIMEOUT, FENCE_LABEL, FENCE_LABEL_VALUE, FENCE_PROBE_LABEL,
    HELPER_GRACE, HelperSpec, HelperState, NetworkCreate, ROLE_TUNNEL, helper_busy, tunnel_entry,
};
use cashpilot_desktop_fence::reconcile::{FenceIo, HelperError, Network};
use cashpilot_desktop_services::image_updates::{app_dir_of, update_config_locked};
use cashpilot_docker_engine::fence::OneShot;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Where a tunnel has its settings (Go `tunnelSecretDir`).
const TUNNEL_SECRET_DIR: &str = "/run/cashpilot-secret";
/// Answers with the public IP of who asks, as plain text (Go `publicIPURL`).
const PUBLIC_IP_URL: &str = "https://api.ipify.org";
const PUBLIC_IP_LIMIT: Duration = Duration::from_secs(6);
const MAX_PUBLIC_IP: usize = 64;

/// Asks for the public IP of this computer. Empty when it is not known.
pub type EgressLookup = fn() -> BoxFuture<'static, String>;

pub(crate) struct LiveFence {
    docker: LiveDocker,
    lookup: EgressLookup,
    fleet: Arc<Fleet>,
    /// The engine that the network of the fence was seen on. The filter is for that one.
    on: Mutex<String>,
    memory: Arc<Memory>,
}

/// That isolation is on, as it goes into the settings.
#[derive(Default)]
struct Memory {
    /// The last wish. Who writes takes this one, so an older one never comes last.
    on: AtomicBool,
    /// The last write failed, and the user knows.
    failing: AtomicBool,
}

impl LiveFence {
    pub fn new(docker: LiveDocker, lookup: EgressLookup, fleet: Arc<Fleet>) -> Self {
        Self {
            docker,
            lookup,
            fleet,
            on: Mutex::default(),
            memory: Arc::default(),
        }
    }

    fn app(&self) -> Result<Arc<DesktopApp>, String> {
        self.docker.app()
    }

    fn on(&self) -> std::sync::MutexGuard<'_, String> {
        self.on.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn tunnels(&self) -> Result<Vec<String>, String> {
        let mut labels = ours();
        labels.push(format!("{LABEL_ROLE}={ROLE_TUNNEL}"));
        let raw = self.docker.list(json!({ "label": labels })).await;
        let raw = raw.map_err(|e| e.to_string())?;
        let mut entries = Vec::new();
        for (c, raw) in summaries(raw.clone())?.into_iter().zip(raw) {
            // Asked again, so that an engine that ignores a filter gives no other one an exception.
            let role = c.labels.get(LABEL_ROLE);
            if !is_desktop_container(&c.labels)
                || role.is_none_or(|r| r != ROLE_TUNNEL)
                || c.state != "running"
            {
                continue;
            }
            let at = &raw["NetworkSettings"]["Networks"][FENCE_NETWORK]["IPAddress"];
            let mut files = Vec::new();
            for name in ["kind", "proxy_ip", "proxy_port"] {
                let file = format!("{TUNNEL_SECRET_DIR}/{name}");
                files.push((name, self.docker.engine.small_file(&c.id, &file).await));
            }
            let read = |name: &str| {
                let file = files.iter().find(|(n, _)| *n == name);
                file.map(|(_, text)| text.clone()).unwrap_or_default()
            };
            entries.push(tunnel_entry(at.as_str(), read));
        }
        entries.retain(|e| !e.is_empty());
        entries.sort();
        Ok(entries)
    }
}

fn network(n: &Value) -> Network {
    let map = |v: &Value| {
        let pairs = v.as_object().into_iter().flatten();
        pairs
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect()
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let subnets = n["IPAM"]["Config"].as_array().into_iter().flatten();
    Network {
        id: text(&n["Id"]),
        config: NetworkCreate {
            driver: text(&n["Driver"]),
            options: map(&n["Options"]),
            labels: map(&n["Labels"]),
            enable_ipv6: n["EnableIPv6"].as_bool(),
        },
        subnets: subnets.map(|c| text(&c["Subnet"])).collect(),
        in_use: n["Containers"].as_object().is_some_and(|c| !c.is_empty()),
    }
}

fn helper_body(spec: &HelperSpec) -> Value {
    json!({
        "Image": spec.image,
        "Entrypoint": spec.entrypoint,
        "Cmd": spec.cmd,
        "Env": spec.env,
        "User": spec.user,
        "Labels": spec.labels,
        "Healthcheck": { "Test": spec.healthcheck },
        "HostConfig": {
            "NetworkMode": spec.network_mode,
            "ReadonlyRootfs": spec.readonly_rootfs,
            "Tmpfs": spec.tmpfs,
            "CapDrop": spec.cap_drop,
            "CapAdd": spec.cap_add,
            "SecurityOpt": spec.security_opt,
            "Privileged": spec.privileged,
            "PidsLimit": spec.pids_limit,
            "Memory": spec.memory,
        },
    })
}

/// Whether another process still needs the helper that Docker describes like this.
fn in_use(c: &Value) -> bool {
    let at = |v: &Value| {
        let at = chrono::DateTime::parse_from_rfc3339(v.as_str()?).ok()?;
        Some(at.timestamp_millis() as f64 / 1000.0)
    };
    let state = &c["State"];
    let state = state.is_object().then(|| HelperState {
        running: state["Running"] == true,
        restarting: state["Restarting"] == true,
        status: state["Status"].as_str().unwrap_or_default().to_owned(),
        finished_at: at(&state["FinishedAt"]),
    });
    let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
    helper_busy(state.as_ref(), at(&c["Created"]), now)
}

/// The [`EgressLookup`] of the product (Go `LookupPublicIP`).
pub(crate) fn public_ip_now() -> BoxFuture<'static, String> {
    Box::pin(async {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let asked = async {
            let client = reqwest::Client::builder().timeout(PUBLIC_IP_LIMIT).build();
            let mut answer = client.ok()?.get(PUBLIC_IP_URL).send().await.ok()?;
            if answer.status() != reqwest::StatusCode::OK {
                return None;
            }
            let mut text = Vec::new();
            while text.len() < MAX_PUBLIC_IP {
                let Some(more) = answer.chunk().await.ok()? else {
                    break;
                };
                text.extend_from_slice(&more);
            }
            text.truncate(MAX_PUBLIC_IP);
            Some(String::from_utf8_lossy(&text).into_owned())
        };
        asked.await.unwrap_or_default()
    })
}

impl FenceIo for LiveFence {
    fn setting(&self) -> String {
        let config = self.app().and_then(|app| app.live_config());
        config.map(|c| c.isolation).unwrap_or_default()
    }

    fn remembered(&self) -> bool {
        let config = self.app().and_then(|app| app.live_config());
        config.is_ok_and(|c| c.isolation_on)
    }

    /// Another process can keep the settings for a moment, so this does not wait. A write that
    /// failed is tried again at the next check, because the settings still say the other.
    fn remember(&self, on: bool) {
        self.memory.on.store(on, Ordering::SeqCst);
        let Ok(app) = self.app() else {
            return;
        };
        // The app is closing. The next start finds out again.
        let Ok(work) = app.running().begin() else {
            return;
        };
        let memory = Arc::clone(&self.memory);
        tokio::task::spawn_blocking(move || {
            let _work = work;
            let saved = app_dir_of(&app).and_then(|dir| {
                update_config_locked(&dir, |c| {
                    c.isolation_on = memory.on.load(Ordering::SeqCst);
                    Ok(())
                })?;
                app.reload_config()
            });
            let failed = saved.is_err();
            let known = memory.failing.swap(failed, Ordering::SeqCst);
            if let Err(e) = saved
                && !known
            {
                let what = cashpilot_desktop_app::i18n::say("go.app.isolation.saveOnFailed", &[]);
                app.emit_error("isolation", &format!("{what}: {e}"));
            }
        });
    }

    fn podman(&self) -> BoxFuture<'_, bool> {
        Box::pin(self.docker.engine.is_podman())
    }

    fn network(&self) -> BoxFuture<'_, Result<Option<Network>, String>> {
        Box::pin(async {
            self.app()?;
            let label = (FENCE_LABEL, FENCE_LABEL_VALUE);
            let found = self.docker.engine.network_named(FENCE_NETWORK, label).await;
            Ok(found.map_err(|e| e.to_string())?.map(|(engine, n)| {
                *self.on() = engine;
                network(&n)
            }))
        })
    }

    fn create_network(&self, config: NetworkCreate) -> BoxFuture<'_, Result<Network, String>> {
        Box::pin(async move {
            let body = json!({
                "Name": FENCE_NETWORK,
                // Before API 1.44 Docker takes a second network of one name without this.
                "CheckDuplicate": true,
                "Driver": config.driver,
                "Options": config.options,
                "Labels": config.labels,
                "EnableIPv6": config.enable_ipv6,
            });
            let made = (self.docker).change(|engine| async move { engine.new_network(body).await });
            let (engine, n) = made.await.map_err(|e| e.to_string())?;
            *self.on() = engine;
            Ok(network(&n))
        })
    }

    fn attached<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<Summary>, String>> {
        Box::pin(async move {
            // The name too: a container that never ran can have an endpoint without an ID yet.
            let on = json!({ "network": [id, FENCE_NETWORK] });
            summaries(self.docker.list(on).await.map_err(|e| e.to_string())?)
        })
    }

    fn disconnect_force<'a>(
        &'a self,
        network: &'a str,
        id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (network, id) = (network.to_owned(), id.to_owned());
            let done = (self.docker)
                .change(|engine| async move { engine.disconnect(&network, &id).await });
            done.await.map_err(|e| e.to_string())
        })
    }

    fn connect<'a>(&'a self, network: &'a str, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (network, id) = (network.to_owned(), id.to_owned());
            let never = CancellationToken::new();
            let done = (self.docker)
                .change(|engine| async move { engine.connect_network(&network, &id, never).await });
            done.await.map_err(|e| e.to_string())
        })
    }

    fn stop<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let id = id.to_owned();
            let done = (self.docker).change(|engine| async move { engine.stop_by_id(&id).await });
            done.await.map_err(|e| e.to_string())
        })
    }

    fn helper(&self, spec: HelperSpec) -> BoxFuture<'_, Result<String, HelperError>> {
        Box::pin(async move {
            let not_run = |why| HelperError { ran: false, why };
            // The shutdown waits until the helper is removed.
            let app = self.app().map_err(not_run)?;
            let work = app.running().begin().map_err(not_run)?;
            let started = Arc::new(AtomicBool::new(false));
            let one = OneShot {
                name: FENCE_HELPER_NAME,
                label: (FENCE_PROBE_LABEL, "fence"),
                body: helper_body(&spec),
                limit: FENCE_HELPER_TIMEOUT,
                patience: FENCE_HELPER_TIMEOUT + HELPER_GRACE,
                in_use,
                started: Arc::clone(&started),
            };
            let on = self.on().clone();
            let ran = self.docker.engine.run_one_shot(one, &on, work).await;
            ran.map_err(|e: ContainerError| HelperError {
                ran: started.load(Ordering::SeqCst),
                why: e.to_string(),
            })
        })
    }

    fn lookup_egress(&self) -> BoxFuture<'_, String> {
        (self.lookup)()
    }

    /// The lines of the other computers of the user: those that report here, and those that the
    /// server knows while this computer is joined to it (Go `fenceOtherExits`). A phone reports
    /// the address of its carrier.
    fn other_exits(&self) -> (Vec<String>, bool) {
        let Ok(app) = self.app() else {
            return (Vec::new(), false);
        };
        let (mut ips, complete) = match app.live_config() {
            Ok(c) if c.upstream_url.trim().is_empty() => (Vec::new(), true),
            Ok(_) => self.fleet.server_exits(),
            Err(_) => (Vec::new(), false),
        };
        let read = app.with_store(|store| -> rusqlite::Result<Vec<String>> {
            let sql = "SELECT egress_ip FROM fleet_devices WHERE kind <> 'mobile'";
            let mut devices = store.connection().prepare(sql)?;
            devices.query_map([], |row| row.get(0))?.collect()
        });
        match read {
            Ok(Ok(devices)) => {
                ips.extend(devices);
                (ips, complete)
            }
            // Not "no others".
            _ => (ips, false),
        }
    }

    fn gated_services(&self) -> Vec<String> {
        self.docker.catalog.gated()
    }

    fn tunnel_entries(&self) -> BoxFuture<'_, Vec<String>> {
        // One that cannot be read gets no exception.
        Box::pin(async { self.tunnels().await.unwrap_or_default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_that_ended_a_moment_ago_is_still_in_use() {
        let ago = |s: i64| (chrono::Utc::now() - chrono::Duration::seconds(s)).to_rfc3339();
        let ended =
            |s| json!({"State": {"Status": "exited", "FinishedAt": ago(s)}, "Created": ago(90)});
        assert!(in_use(&ended(1)));
        assert!(!in_use(&ended(30)));
        assert!(in_use(
            &json!({"State": {"Status": "running", "Running": true}})
        ));
        let made = |s| json!({"State": {"Status": "created"}, "Created": ago(s)});
        assert!(in_use(&made(1)));
        assert!(!in_use(&made(30)));
        assert!(!in_use(
            &json!({"State": {"Status": "created"}, "Created": "?"})
        ));
        assert!(!in_use(&json!({})));
    }
}

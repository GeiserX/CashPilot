//! The heartbeat's `socket_proxy`: this computer's socket proxy is older than its worker needs,
//! and how to renew it. The in-app update renews the server and the worker, never the proxy.

use std::time::Duration;

use axum::http::Method;
use cashpilot_socket_policy::{
    DENY_REASON,
    proxy_version::{self, PROXY_VERSION_FILE, ProxyFound},
};
use serde_json::{Value, json};

use crate::{guards, read_routes, state::WorkerState};

/// Folders in which an app store or Portainer keeps a Compose file it owns. An edit there is
/// undone by the next update, so these installs get no commands.
const MANAGED_FOLDERS: &[&str] = &["casaos", "umbrel", "runtipi", "ix-apps", "/data/compose/"];

/// `None` unless the proxy is known to be too old for this worker.
pub(crate) async fn old_proxy(state: &WorkerState) -> Option<Value> {
    if !state.docker_proxied || !proxy_version::worker_needs_it(&state.version) {
        return None;
    }
    let read = |path: &std::path::Path| std::fs::read_to_string(path).ok();
    let digest = read(&state.proxy_digest_path);
    let version = read(&state.proxy_digest_path.with_file_name(PROXY_VERSION_FILE));
    let (found, me) = match proxy_version::judge(digest.as_deref(), version.as_deref()) {
        ProxyFound::NoNotice => return None,
        ProxyFound::Old(version) => (version, read_routes::self_container(state).await),
        ProxyFound::NoDigest => {
            // The Home Assistant add-on runs its own current proxy without this file, and its
            // worker is no Compose service. Only a Compose install can have a 3.x proxy here.
            let me = read_routes::self_container(state).await?;
            guards::label(&me, "com.docker.compose.project")?;
            if !answers_as_ours(state).await {
                return None;
            }
            ("3".to_owned(), Some(me))
        }
    };
    Some(json!({
        "version": found,
        "image": image_line(&state.version),
        "compose_args": me.as_ref().and_then(compose_args),
    }))
}

/// Whether the proxy refuses an unlisted call in CashPilot's own words. A refused call never
/// reaches Docker, and this one only reads.
async fn answers_as_ours(state: &WorkerState) -> bool {
    state
        .docker
        .request_with_timeout(Method::GET, "/swarm", None, Duration::from_secs(5))
        .await
        .is_ok_and(|answer| {
            answer.status == 403 && answer.json().is_ok_and(|v| v["reason"] == DENY_REASON)
        })
}

/// The proxy image for this worker's release line, as the shipped Compose files name it.
fn image_line(worker: &str) -> String {
    let (major, minor, _) = proxy_version::release(worker).unwrap_or_default();
    format!("drumsergio/cashpilot-socket-proxy:{major}.{minor}")
}

/// What goes between `docker compose` and `pull`: empty for the files Compose finds by itself,
/// `-f <file>` for any other. `None` when this install has no Compose file of the user's own.
fn compose_args(me: &Value) -> Option<String> {
    let files = guards::label(me, "com.docker.compose.project.config_files")?;
    let dir = guards::label(me, "com.docker.compose.project.working_dir").unwrap_or_default();
    let prefix = format!("{}/", dir.trim_end_matches('/'));
    let plain = |f: &&str| {
        !f.is_empty()
            && f.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
    };
    if MANAGED_FOLDERS.iter().any(|m| files.contains(m)) {
        return None;
    }
    let names: Vec<&str> = files
        .split(',')
        .map(|f| f.trim().strip_prefix(&prefix).unwrap_or(f.trim()))
        .collect();
    if !names.iter().all(plain) {
        return None;
    }
    let found_by_itself = match names.as_slice() {
        [file] => is_default(file),
        [file, extra] => is_default(file) && extra.contains("compose.override."),
        _ => false,
    };
    Some(if found_by_itself {
        String::new()
    } else {
        names.iter().map(|f| format!("-f {f} ")).collect()
    })
}

fn is_default(file: &str) -> bool {
    matches!(
        file,
        "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(files: &str) -> Value {
        json!({"Config": {"Labels": {
            "com.docker.compose.project": "cashpilot",
            "com.docker.compose.project.working_dir": "/srv/cashpilot",
            "com.docker.compose.project.config_files": files,
        }}})
    }

    #[test]
    fn the_commands_name_the_file_only_when_compose_does_not_find_it() {
        for (files, want) in [
            ("/srv/cashpilot/docker-compose.yml", Some("")),
            ("/srv/cashpilot/compose.yaml", Some("")),
            (
                "/srv/cashpilot/docker-compose.yml,/srv/cashpilot/docker-compose.override.yml",
                Some(""),
            ),
            (
                "/srv/cashpilot/docker-compose.worker.yml",
                Some("-f docker-compose.worker.yml "),
            ),
            (
                "/srv/cashpilot/docker-compose.yml,/srv/cashpilot/gpu.yml",
                Some("-f docker-compose.yml -f gpu.yml "),
            ),
            (
                "/etc/other/docker-compose.yml",
                Some("-f /etc/other/docker-compose.yml "),
            ),
            ("/var/lib/casaos/apps/cashpilot/docker-compose.yml", None),
            ("/data/compose/7/docker-compose.yml", None),
            ("/srv/cashpilot/a b.yml", None),
            ("/srv/cashpilot/$(reboot).yml", None),
            ("", None),
        ] {
            assert_eq!(compose_args(&worker(files)).as_deref(), want, "{files}");
        }
        assert_eq!(compose_args(&json!({"Config": {"Labels": {}}})), None);
    }

    #[test]
    fn the_image_follows_the_release_line_of_the_worker() {
        assert_eq!(image_line("4.1.3"), "drumsergio/cashpilot-socket-proxy:4.1");
    }
}

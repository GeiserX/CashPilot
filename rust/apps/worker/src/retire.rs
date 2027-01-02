//! Ask the UI to forget this worker (`cashpilot-worker retire`, 3.x `python -m app.worker_retire`).
//!
//! Run by `scripts/cashpilot-vm remove` inside a Secure VM guest before removing the VM.
//! Signs `POST {UI_URL}/api/workers/retire` with `<data_dir>/.worker_key` and sends
//! `{"client_id": <worker_id>}`. Exits 0 when the UI forgot the worker, 1 otherwise,
//! printing the reason on stdout (matching `app/worker_retire.py:19-52`).

use crate::heartbeat::{build_http_client, link, load_or_create_client_id, ui_url_refusal};
use crate::load_worker_key;
use cashpilot_config::{Env, WorkerSettings};
use serde_json::Value;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

const RETIRE_TIMEOUT: Duration = Duration::from_secs(15);

/// Perform the retire request, returning `(ok, message)` matching `app/worker_retire.py:retire`.
pub async fn retire(env: &Env, hostname: &str) -> (bool, String) {
    retire_with_timeout(env, hostname, RETIRE_TIMEOUT).await
}

/// Perform the retire request with a caller-supplied timeout (used by tests to avoid a 15 s wait).
pub async fn retire_with_timeout(env: &Env, hostname: &str, timeout: Duration) -> (bool, String) {
    let loaded = WorkerSettings::read(env, hostname);
    let plain_url = env
        .raw("CASHPILOT_UI_URL")
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let fleet_url = loaded
        .settings
        .as_ref()
        .and_then(|settings| settings.ui_fleet_url.clone())
        // Another setting that cannot be read must not keep this box on the server's list.
        .or_else(|| {
            let url = env.raw("CASHPILOT_UI_FLEET_URL")?.trim();
            url.starts_with("https://").then(|| url.to_owned())
        });
    let (data_dir, worker_name) = match loaded.settings {
        Some(s) => (s.common.data_dir, s.name),
        None => (
            env.raw("CASHPILOT_DATA_DIR")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("/data")),
            env.raw("CASHPILOT_WORKER_NAME")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(hostname)
                .to_owned(),
        ),
    };
    // A paired worker's key opens nothing over plain HTTP, and must not travel there.
    let (ui_url, client) = match link::client_if_paired(&data_dir, timeout) {
        Err(why) => return (false, why),
        Ok(Some(client)) => match fleet_url {
            Some(url) => (url, client),
            None => return (false, "CASHPILOT_UI_FLEET_URL is not set".to_owned()),
        },
        Ok(None) if plain_url.is_empty() => {
            return (false, "CASHPILOT_UI_URL is not set".to_owned());
        }
        Ok(None) => {
            if let Some(refusal) = ui_url_refusal(&plain_url, true) {
                return (false, refusal);
            }
            match build_http_client() {
                Ok(client) => (plain_url, client),
                Err(e) => return (false, format!("the UI did not answer: {e}")),
            }
        }
    };
    let Some(key) = load_worker_key(&data_dir) else {
        return (
            false,
            "this worker has no key of its own yet, so the UI has nothing to forget".to_owned(),
        );
    };
    let in_docker = Path::new("/.dockerenv").exists();
    let client_id = load_or_create_client_id(&data_dir, &worker_name, true, in_docker);

    let endpoint = format!("{}/api/workers/retire", ui_url.trim_end_matches('/'));
    let resp = match client
        .post(&endpoint)
        .header("Authorization", format!("Bearer {}", key.expose()))
        .json(&serde_json::json!({ "client_id": client_id }))
        .timeout(timeout)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            let kind = if e.is_timeout() {
                "TimeoutException"
            } else if e.is_connect() {
                "ConnectError"
            } else {
                "HTTPError"
            };
            return (false, format!("the UI did not answer: {kind}"));
        }
    };

    let status = resp.status();
    if status.as_u16() == 200 {
        return (true, "the UI forgot this worker".to_owned());
    }
    let reason = status.canonical_reason().unwrap_or("");
    let detail = resp
        .text()
        .await
        .ok()
        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
        .and_then(|v| match v.get("detail") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Null) | None => None,
            Some(other) => Some(other.to_string()),
        });
    (
        false,
        format!(
            "the UI refused ({}): {}",
            status.as_u16(),
            detail.as_deref().unwrap_or(reason)
        ),
    )
}

/// CLI entrypoint for `cashpilot-worker retire`.
pub fn run_cli(env: &Env, hostname: &str) -> ExitCode {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start retire runtime");
    let (ok, message) = rt.block_on(retire(env, hostname));
    println!("{message}");
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

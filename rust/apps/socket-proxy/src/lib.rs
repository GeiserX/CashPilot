//! Entrypoint logic for `drumsergio/cashpilot-socket-proxy`.
//!
//! Maps `CASHPILOT_COMPOSE_DIR` (or the proxy container's own
//! `com.docker.compose.project.working_dir` label read via `/var/run/docker.sock`)
//! and `CASHPILOT_PROXY_BIND_MOUNTS` into
//! `SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS`, atomically
//! writes the baked policy digest into `/run/cashpilot-docker/policy.digest`,
//! and prepares the `sockguard` invocation.

use cashpilot_socket_policy::{DEFAULT_DIGEST_PATH, digest as embedded_digest, write_digest_file};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
#[cfg(unix)]
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

pub const COMPOSE_DIR_UNSET: &str = "/dev/null/cashpilot-compose-dir-unset";
pub const BIND_MOUNTS_UNSET: &str = "/dev/null/cashpilot-bind-mounts-unset";
pub const DEFAULT_SOCKGUARD_BIN: &str = "/sockguard";
pub const DEFAULT_POLICY_PATH: &str = "/etc/sockguard/sockguard.yaml";
pub const DEFAULT_BAKED_DIGEST_PATH: &str = "/etc/sockguard/policy.digest";
pub const DEFAULT_DOCKER_SOCK: &str = "/var/run/docker.sock";
pub const SOCKGUARD_BIND_MOUNTS_ENV: &str =
    "SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS";

/// Validate a host bind-mount path using sockguard's exact spelling rules:
/// absolute path, no trailing slash, no `//`, no `.` or `..` segments, no
/// control characters.
pub fn validate_bind_mount(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("bind mount path must not be empty".to_owned());
    }
    if !path.starts_with('/') {
        return Err(format!("bind mount path {path:?} must be absolute"));
    }
    if path == "/" || path.ends_with('/') {
        return Err(format!(
            "bind mount path {path:?} must not be '/' or have a trailing slash"
        ));
    }
    if path.contains("//") {
        return Err(format!("bind mount path {path:?} must not contain '//'"));
    }
    if path.chars().any(|c| c.is_control()) {
        return Err(format!(
            "bind mount path {path:?} must not contain control characters"
        ));
    }
    for segment in path.split('/').skip(1) {
        if segment == "." || segment == ".." {
            return Err(format!(
                "bind mount path {path:?} must not contain '.' or '..' segments"
            ));
        }
    }
    Ok(())
}

/// Build the comma-separated `SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS`
/// value from `CASHPILOT_COMPOSE_DIR` (or detected `working_dir`) and
/// `CASHPILOT_PROXY_BIND_MOUNTS`.
pub fn build_allowed_bind_mounts(
    compose_dir: Option<&str>,
    extra_bind_mounts: Option<&str>,
) -> Result<String, String> {
    let mut entries: Vec<String> = Vec::new();

    match compose_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(dir) => {
            validate_bind_mount(dir)?;
            entries.push(dir.to_owned());
        }
        None => entries.push(COMPOSE_DIR_UNSET.to_owned()),
    }

    let mut extra_count = 0usize;
    if let Some(raw) = extra_bind_mounts {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            validate_bind_mount(trimmed)?;
            if !entries.iter().any(|existing| existing == trimmed) {
                entries.push(trimmed.to_owned());
            }
            extra_count += 1;
        }
    }
    if extra_count == 0 {
        entries.push(BIND_MOUNTS_UNSET.to_owned());
    }

    Ok(entries.join(","))
}

/// Query Docker over a local Unix socket for the proxy container's own
/// `com.docker.compose.project.working_dir` label.
#[cfg(unix)]
pub fn detect_compose_working_dir(docker_sock: &Path, container_id: &str) -> Option<String> {
    let id = container_id.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.') {
        return None;
    }
    let mut stream = UnixStream::connect(docker_sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let request = format!(
        "GET /containers/{id}/json HTTP/1.0\r\nHost: localhost\r\nAccept: application/json\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let response = String::from_utf8(raw).ok()?;
    let (head, body) = response.split_once("\r\n\r\n")?;
    let status_line = head.lines().next()?;
    let status_code = status_line.split_whitespace().nth(1)?;
    if status_code != "200" {
        return None;
    }

    let doc: serde_json::Value = serde_json::from_str(body).ok()?;
    let working_dir = doc
        .get("Config")?
        .get("Labels")?
        .get("com.docker.compose.project.working_dir")?
        .as_str()?
        .trim();
    if working_dir.is_empty() {
        None
    } else {
        Some(working_dir.to_owned())
    }
}

/// Best-effort discovery of this container's ID from `/etc/hostname` or `HOSTNAME`.
#[cfg(not(unix))]
pub fn detect_compose_working_dir(_docker_sock: &Path, _container_id: &str) -> Option<String> {
    None
}

pub fn current_container_id() -> Option<String> {
    if let Ok(host) = env::var("HOSTNAME")
        && !host.trim().is_empty()
    {
        return Some(host.trim().to_owned());
    }
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Configuration for preparing a proxy launch (injectable for tests).
pub struct LaunchConfig {
    pub docker_sock: PathBuf,
    pub baked_digest_path: PathBuf,
    pub runtime_digest_path: PathBuf,
    pub policy_path: PathBuf,
    pub sockguard_bin: PathBuf,
    pub container_id: Option<String>,
    pub compose_dir_env: Option<String>,
    pub proxy_bind_mounts_env: Option<String>,
}

impl LaunchConfig {
    pub fn from_env() -> Self {
        Self {
            docker_sock: PathBuf::from(DEFAULT_DOCKER_SOCK),
            baked_digest_path: PathBuf::from(DEFAULT_BAKED_DIGEST_PATH),
            runtime_digest_path: PathBuf::from(DEFAULT_DIGEST_PATH),
            policy_path: PathBuf::from(DEFAULT_POLICY_PATH),
            sockguard_bin: PathBuf::from(DEFAULT_SOCKGUARD_BIN),
            container_id: current_container_id(),
            compose_dir_env: env::var("CASHPILOT_COMPOSE_DIR").ok(),
            proxy_bind_mounts_env: env::var("CASHPILOT_PROXY_BIND_MOUNTS").ok(),
        }
    }
}

/// Resolved sockguard launch parameters after writing `policy.digest`.
#[derive(Debug, PartialEq, Eq)]
pub struct PreparedLaunch {
    pub bin: PathBuf,
    pub args: Vec<String>,
    pub allowed_bind_mounts: String,
    pub policy_digest: String,
}

/// Resolve bind mounts, write the shared `policy.digest`, and build the sockguard argv.
pub fn prepare(config: &LaunchConfig) -> Result<PreparedLaunch, String> {
    let explicit_compose = config
        .compose_dir_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let compose_dir = match explicit_compose {
        Some(dir) => Some(dir),
        None => config
            .container_id
            .as_deref()
            .and_then(|id| detect_compose_working_dir(&config.docker_sock, id)),
    };

    let allowed_bind_mounts = build_allowed_bind_mounts(
        compose_dir.as_deref(),
        config.proxy_bind_mounts_env.as_deref(),
    )?;

    let policy_digest = match fs::read_to_string(&config.baked_digest_path) {
        Ok(text) if !text.trim().is_empty() => text.trim().to_owned(),
        _ => embedded_digest().map_err(|e| format!("failed to compute policy digest: {e}"))?,
    };

    write_digest_file(&config.runtime_digest_path, &policy_digest).map_err(|e| {
        format!(
            "failed to write {}: {e}",
            config.runtime_digest_path.display()
        )
    })?;

    Ok(PreparedLaunch {
        bin: config.sockguard_bin.clone(),
        args: vec![
            "serve".to_owned(),
            "--config".to_owned(),
            config.policy_path.display().to_string(),
        ],
        allowed_bind_mounts,
        policy_digest,
    })
}

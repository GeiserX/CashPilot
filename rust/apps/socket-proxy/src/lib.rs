//! Entrypoint logic for `drumsergio/cashpilot-socket-proxy`.
//!
//! Enforces fail-closed invariants before `exec`ing `/sockguard`:
//! - Refuses any CLI arguments other than none (serve) or `verify`.
//! - Refuses any `SOCKGUARD_*` environment variable (naming `CASHPILOT_PROXY_BIND_MOUNTS`
//!   for leftover `SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS`).
//! - Computes `digest_of()` over the exact `sockguard.yaml` file handed to sockguard
//!   and refuses if it differs from the baked release policy digest.
//! - Resolves `CASHPILOT_COMPOSE_DIR` from env or from this container's own
//!   `com.docker.compose.project.working_dir` label (using container ID from
//!   `/proc/self/mountinfo` or `/proc/self/cgroup`, never `HOSTNAME`), logging
//!   which branch was taken and why.
//! - Atomically writes the verified digest to `/run/cashpilot-docker/policy.digest`.

use cashpilot_socket_policy::{
    DEFAULT_DIGEST_PATH, Profile, digest as embedded_digest, digest_of, policy as baked_policy,
    write_custom_policy_marker, write_digest_file,
};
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

/// Allowed CLI modes for `cashpilot-socket-proxy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliMode {
    Serve,
    Verify,
}

/// Accept only no arguments (serve baked policy) or `["verify"]`.
pub fn parse_cli_mode(args: &[String]) -> Result<CliMode, String> {
    match args {
        [] => Ok(CliMode::Serve),
        [arg] if arg == "verify" => Ok(CliMode::Verify),
        other => Err(format!(
            "unexpected arguments {other:?}; cashpilot-socket-proxy accepts only no arguments or \
             \"verify\" (remove any saved PostArgs such as \"serve --config ...\" and configure \
             bind mounts via CASHPILOT_PROXY_BIND_MOUNTS)"
        )),
    }
}

/// Refuse any `SOCKGUARD_*` environment variable so the baked policy cannot be
/// weakened or silently overwritten.
pub fn reject_sockguard_env(vars: &[(String, String)]) -> Result<(), String> {
    let mut forbidden: Vec<&str> = vars
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| k.starts_with("SOCKGUARD_"))
        .collect();
    forbidden.sort_unstable();
    forbidden.dedup();

    if let Some(&key) = forbidden.iter().find(|&&k| k == SOCKGUARD_BIND_MOUNTS_ENV) {
        return Err(format!(
            "{key} is not accepted by cashpilot-socket-proxy; set CASHPILOT_PROXY_BIND_MOUNTS \
             (and CASHPILOT_COMPOSE_DIR if needed) instead and remove {key}"
        ));
    }
    if let Some(&key) = forbidden.first() {
        return Err(format!(
            "{key} is not accepted by cashpilot-socket-proxy; the baked sockguard policy cannot \
             be overridden via SOCKGUARD_* variables (use CASHPILOT_PROXY_BIND_MOUNTS / \
             CASHPILOT_COMPOSE_DIR instead)"
        ));
    }
    Ok(())
}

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

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Extract a 64-hex container ID from `/proc/self/mountinfo` or `/proc/self/cgroup`
/// contents. Never reads `HOSTNAME`, avoiding container-name collisions.
pub fn extract_container_id_from_proc(
    mountinfo: Option<&str>,
    cgroup: Option<&str>,
) -> Option<String> {
    if let Some(text) = mountinfo {
        for line in text.lines() {
            for token in line.split_whitespace() {
                for segment in token.split('/') {
                    if is_hex64(segment) {
                        return Some(segment.to_owned());
                    }
                }
            }
        }
    }
    if let Some(text) = cgroup {
        for line in text.lines() {
            for segment in line.split(['/', ':', '-', '.']) {
                if is_hex64(segment) {
                    return Some(segment.to_owned());
                }
            }
        }
    }
    None
}

/// Outcome of inspecting Docker for `com.docker.compose.project.working_dir`.
#[derive(Debug, PartialEq, Eq)]
pub enum WorkingDirDetection {
    Found(String),
    Fallback { reason: String },
}

/// Query Docker over a local Unix socket for the proxy container's own
/// `com.docker.compose.project.working_dir` label.
#[cfg(unix)]
pub fn detect_compose_working_dir(docker_sock: &Path, container_id: &str) -> WorkingDirDetection {
    let id = container_id.trim();
    if !is_hex64(id) {
        return WorkingDirDetection::Fallback {
            reason: format!("invalid container id {id:?}"),
        };
    }
    let mut stream = match UnixStream::connect(docker_sock) {
        Ok(s) => s,
        Err(err) => {
            return WorkingDirDetection::Fallback {
                reason: format!("could not connect to {}: {err}", docker_sock.display()),
            };
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let request = format!(
        "GET /containers/{id}/json HTTP/1.0\r\nHost: localhost\r\nAccept: application/json\r\n\r\n"
    );
    if let Err(err) = stream.write_all(request.as_bytes()) {
        return WorkingDirDetection::Fallback {
            reason: format!("failed writing Docker inspect request: {err}"),
        };
    }

    let mut raw = Vec::new();
    if let Err(err) = stream.read_to_end(&mut raw) {
        return WorkingDirDetection::Fallback {
            reason: format!("failed reading Docker inspect response: {err}"),
        };
    }
    let Ok(response) = String::from_utf8(raw) else {
        return WorkingDirDetection::Fallback {
            reason: "Docker inspect response was not valid UTF-8".to_owned(),
        };
    };
    let Some((head, body)) = response.split_once("\r\n\r\n") else {
        return WorkingDirDetection::Fallback {
            reason: "malformed HTTP response from Docker socket".to_owned(),
        };
    };
    let status_code = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("unknown");
    if status_code != "200" {
        return WorkingDirDetection::Fallback {
            reason: format!("Docker inspect for container {id} returned HTTP {status_code}"),
        };
    }

    let Ok(doc) = serde_json::from_str::<serde_json::Value>(body) else {
        return WorkingDirDetection::Fallback {
            reason: "Docker inspect response body was not valid JSON".to_owned(),
        };
    };
    let working_dir = doc
        .get("Config")
        .and_then(|c| c.get("Labels"))
        .and_then(|l| l.get("com.docker.compose.project.working_dir"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match working_dir {
        Some(dir) => WorkingDirDetection::Found(dir.to_owned()),
        None => WorkingDirDetection::Fallback {
            reason: format!(
                "container {id} has no com.docker.compose.project.working_dir label"
            ),
        },
    }
}

#[cfg(not(unix))]
pub fn detect_compose_working_dir(_docker_sock: &Path, _container_id: &str) -> WorkingDirDetection {
    WorkingDirDetection::Fallback {
        reason: "Unix socket inspection is not supported on this platform".to_owned(),
    }
}

/// Configuration for preparing a proxy launch (injectable for tests).
pub struct LaunchConfig {
    pub docker_sock: PathBuf,
    pub baked_digest_path: PathBuf,
    pub runtime_digest_path: PathBuf,
    pub policy_path: PathBuf,
    pub sockguard_bin: PathBuf,
    pub mountinfo_path: PathBuf,
    pub cgroup_path: PathBuf,
    pub env_vars: Vec<(String, String)>,
}

impl LaunchConfig {
    pub fn from_env() -> Self {
        Self {
            docker_sock: PathBuf::from(DEFAULT_DOCKER_SOCK),
            baked_digest_path: PathBuf::from(DEFAULT_BAKED_DIGEST_PATH),
            runtime_digest_path: PathBuf::from(DEFAULT_DIGEST_PATH),
            policy_path: PathBuf::from(DEFAULT_POLICY_PATH),
            sockguard_bin: PathBuf::from(DEFAULT_SOCKGUARD_BIN),
            mountinfo_path: PathBuf::from("/proc/self/mountinfo"),
            cgroup_path: PathBuf::from("/proc/self/cgroup"),
            env_vars: env::vars().collect(),
        }
    }

    fn env_get(&self, name: &str) -> Option<&str> {
        self.env_vars
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Resolved sockguard launch parameters after verifying policy and writing `policy.digest`.
#[derive(Debug, PartialEq, Eq)]
pub struct PreparedLaunch {
    pub bin: PathBuf,
    pub args: Vec<String>,
    pub allowed_bind_mounts: String,
    pub policy_digest: String,
    pub log_lines: Vec<String>,
}

/// Verify policy integrity, reject `SOCKGUARD_*` env overrides, resolve bind
/// mounts, write the shared `policy.digest`, and build the sockguard argv.
///
/// Whenever the running policy cannot be proven byte-equal to the baked policy
/// (stray `SOCKGUARD_*` env, extra CLI args, or modified/mounted config file),
/// `"custom policy"` is recorded at `runtime_digest_path` (overwriting any
/// stale baked digest) and startup is refused.
pub fn prepare_with_args(config: &LaunchConfig, cli_args: &[String]) -> Result<PreparedLaunch, String> {
    if let Err(err) = parse_cli_mode(cli_args) {
        let _ = write_custom_policy_marker(&config.runtime_digest_path);
        return Err(err);
    }
    if let Err(err) = reject_sockguard_env(&config.env_vars) {
        let _ = write_custom_policy_marker(&config.runtime_digest_path);
        return Err(err);
    }

    // Prove byte-for-byte equality between the config file handed to sockguard
    // and the baked release policy (Lead ruling #2).
    let policy_text = match fs::read_to_string(&config.policy_path) {
        Ok(text) => text,
        Err(e) => {
            let _ = write_custom_policy_marker(&config.runtime_digest_path);
            return Err(format!(
                "failed to read sockguard policy at {}: {e}",
                config.policy_path.display()
            ));
        }
    };
    let expected_policy = match baked_policy(Profile::Default) {
        Ok(text) => text,
        Err(e) => {
            let _ = write_custom_policy_marker(&config.runtime_digest_path);
            return Err(format!("failed to render baked policy: {e}"));
        }
    };
    let actual_digest = digest_of(&policy_text);
    let expected_digest = match fs::read_to_string(&config.baked_digest_path) {
        Ok(text) if !text.trim().is_empty() => text.trim().to_owned(),
        _ => match embedded_digest() {
            Ok(d) => d,
            Err(e) => {
                let _ = write_custom_policy_marker(&config.runtime_digest_path);
                return Err(format!("failed to compute baked policy digest: {e}"));
            }
        },
    };
    if policy_text != expected_policy || actual_digest != expected_digest {
        let _ = write_custom_policy_marker(&config.runtime_digest_path);
        return Err(format!(
            "sockguard policy at {} is not byte-equal to the baked policy (got digest \
             {actual_digest}, expected {expected_digest}); recorded \"custom policy\" and \
             refusing to start",
            config.policy_path.display()
        ));
    }

    let mut log_lines = Vec::new();
    let explicit_compose = config
        .env_get("CASHPILOT_COMPOSE_DIR")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let compose_dir = match explicit_compose {
        Some(dir) => {
            log_lines.push(format!(
                "cashpilot-socket-proxy: using explicit CASHPILOT_COMPOSE_DIR={dir}"
            ));
            Some(dir)
        }
        None => {
            let mountinfo = fs::read_to_string(&config.mountinfo_path).ok();
            let cgroup = fs::read_to_string(&config.cgroup_path).ok();
            match extract_container_id_from_proc(mountinfo.as_deref(), cgroup.as_deref()) {
                Some(cid) => match detect_compose_working_dir(&config.docker_sock, &cid) {
                    WorkingDirDetection::Found(dir) => {
                        log_lines.push(format!(
                            "cashpilot-socket-proxy: detected compose working_dir={dir} from container {cid}"
                        ));
                        Some(dir)
                    }
                    WorkingDirDetection::Fallback { reason } => {
                        log_lines.push(format!(
                            "cashpilot-socket-proxy: compose working_dir not detected ({reason}); using deny placeholder"
                        ));
                        None
                    }
                },
                None => {
                    log_lines.push(
                        "cashpilot-socket-proxy: could not determine container id from /proc/self/mountinfo or /proc/self/cgroup; using deny placeholder"
                            .to_owned(),
                    );
                    None
                }
            }
        }
    };

    let allowed_bind_mounts = build_allowed_bind_mounts(
        compose_dir.as_deref(),
        config.env_get("CASHPILOT_PROXY_BIND_MOUNTS"),
    )?;

    write_digest_file(&config.runtime_digest_path, &actual_digest).map_err(|e| {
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
        policy_digest: actual_digest,
        log_lines,
    })
}

/// Convenience wrapper for `prepare_with_args(config, &[])`.
pub fn prepare(config: &LaunchConfig) -> Result<PreparedLaunch, String> {
    prepare_with_args(config, &[])
}

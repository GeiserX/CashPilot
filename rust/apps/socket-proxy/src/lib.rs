//! Entrypoint logic for `drumsergio/cashpilot-socket-proxy`.
//!
//! Enforces fail-closed invariants before `exec`ing `/sockguard`:
//! - Refuses any CLI arguments other than none (serve) or `verify`.
//! - Allows only `SOCKGUARD_UPSTREAM_SOCKET`, `SOCKGUARD_LOG_LEVEL`, and an
//!   exact-matching `SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS`;
//!   refuses any other `SOCKGUARD_*` variable with `"custom policy"`.
//! - Proves `sockguard.yaml` is byte-equal to the baked release policy and
//!   refuses otherwise with `"custom policy"`.
//! - Never auto-detects `com.docker.compose.project.working_dir` (F5): when
//!   `CASHPILOT_COMPOSE_DIR` is unset/empty, always uses the deny placeholder
//!   so store installs such as Umbrel cannot expose `data/ui`.
//! - Atomically writes the verified digest to `/run/cashpilot-docker/policy.digest`.

use cashpilot_socket_policy::{
    DEFAULT_DIGEST_PATH, Profile, bind_mounts::find_nested_pair, digest as embedded_digest,
    digest_of, policy as baked_policy, write_custom_policy_marker, write_digest_file,
    write_proxy_version,
};
use std::{
    env,
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

pub const COMPOSE_DIR_UNSET: &str = "/dev/null/cashpilot-compose-dir-unset";
pub const BIND_MOUNTS_UNSET: &str = "/dev/null/cashpilot-bind-mounts-unset";
pub const DEFAULT_SOCKGUARD_BIN: &str = "/sockguard";
pub const DEFAULT_POLICY_PATH: &str = "/etc/sockguard/sockguard.yaml";
pub const DEFAULT_BAKED_DIGEST_PATH: &str = "/etc/sockguard/policy.digest";
pub const SOCKGUARD_BIND_MOUNTS_ENV: &str =
    "SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS";

/// Exact Unraid 3.7 Post Arguments that must be removed on 4.0 upgrade.
pub const UNRAID_POST_ARGS_HINT: &str = "Remove the Post Arguments 'serve --config /config/sockguard.yaml' from the CashPilot socket-proxy template in Unraid; see UPGRADING.md (4.0)";

/// `SOCKGUARD_*` variables explicitly allowed by D2 without invalidating the baked policy.
pub const ALLOWED_SOCKGUARD_ENV: &[&str] = &["SOCKGUARD_UPSTREAM_SOCKET", "SOCKGUARD_LOG_LEVEL"];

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
        [a, b, c] if a == "serve" && b == "--config" && c == "/config/sockguard.yaml" => {
            Err(UNRAID_POST_ARGS_HINT.to_owned())
        }
        [a, b] if a == "serve" && b == "--config=/config/sockguard.yaml" => {
            Err(UNRAID_POST_ARGS_HINT.to_owned())
        }
        other => Err(format!(
            "unexpected arguments {other:?}; remove these extra arguments so cashpilot-socket-proxy \
             runs with no arguments (or \"verify\" for healthcheck)"
        )),
    }
}

/// Refuse any `SOCKGUARD_*` environment variable outside the D2 allowlist
/// (`SOCKGUARD_UPSTREAM_SOCKET`, `SOCKGUARD_LOG_LEVEL`, plus
/// `SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS` which is
/// checked for exact equality against the computed value in `prepare_with_args`).
pub fn reject_sockguard_env(vars: &[(String, String)]) -> Result<(), String> {
    let mut forbidden: Vec<&str> = vars
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| {
            k.starts_with("SOCKGUARD_")
                && !ALLOWED_SOCKGUARD_ENV.contains(k)
                && *k != SOCKGUARD_BIND_MOUNTS_ENV
        })
        .collect();
    forbidden.sort_unstable();
    forbidden.dedup();

    if let Some(&key) = forbidden.first() {
        return Err(format!(
            "{key} is not accepted by cashpilot-socket-proxy; remove {key} from the container \
             environment (the baked sockguard policy cannot be overridden; use \
             CASHPILOT_PROXY_BIND_MOUNTS / CASHPILOT_COMPOSE_DIR instead)"
        ));
    }
    Ok(())
}

/// Validate a host bind-mount path using sockguard's exact spelling rules:
/// absolute path, no trailing slash, no `//`, no `.` or `..` segments, no
/// control characters. A comma would split the path in sockguard's list.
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
    if path.contains(',') {
        return Err(format!("bind mount path {path:?} must not contain ','"));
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
/// value from explicit `CASHPILOT_COMPOSE_DIR` and `CASHPILOT_PROXY_BIND_MOUNTS`,
/// falling back to `/dev/null/cashpilot-*-unset` deny placeholders when empty.
pub fn build_allowed_bind_mounts(
    compose_dir: Option<&str>,
    extra_bind_mounts: Option<&str>,
) -> Result<String, String> {
    let mut entries = Vec::new();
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

    let configured: Vec<&str> = entries
        .iter()
        .map(String::as_str)
        .filter(|p| *p != COMPOSE_DIR_UNSET && *p != BIND_MOUNTS_UNSET)
        .collect();
    if let Some((outer, inner)) = find_nested_pair(&configured) {
        return Err(format!(
            "nested bind mount paths {outer:?} and {inner:?} are not allowed; keep only one"
        ));
    }

    Ok(entries.join(","))
}

/// Configuration for preparing a proxy launch (injectable for tests).
#[derive(Debug, Clone)]
pub struct LaunchConfig {
    pub baked_digest_path: PathBuf,
    pub runtime_digest_path: PathBuf,
    pub policy_path: PathBuf,
    pub sockguard_bin: PathBuf,
    pub env_vars: Vec<(String, String)>,
}

impl LaunchConfig {
    pub fn from_env() -> Self {
        Self {
            baked_digest_path: PathBuf::from(DEFAULT_BAKED_DIGEST_PATH),
            runtime_digest_path: PathBuf::from(DEFAULT_DIGEST_PATH),
            policy_path: PathBuf::from(DEFAULT_POLICY_PATH),
            sockguard_bin: PathBuf::from(DEFAULT_SOCKGUARD_BIN),
            env_vars: env::vars_os()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect(),
        }
    }

    fn env_get(&self, key: &str) -> Option<&str> {
        self.env_vars
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PreparedLaunch {
    pub bin: PathBuf,
    /// Native arguments, so a non-UTF-8 verified policy path reaches sockguard unchanged.
    pub args: Vec<OsString>,
    pub verified_policy_path: PathBuf,
    pub runtime_digest_path: PathBuf,
    pub allowed_bind_mounts: String,
    pub policy_digest: String,
    pub log_lines: Vec<String>,
}

/// Write verified policy bytes atomically to one fixed private 0400 file
/// (`sockguard.yaml`) inside a 0700 directory so sockguard never reopens the
/// original `policy_path` (P1-6) and repeated container restarts never
/// accumulate stale copies in the persistent socket volume (N3).
fn write_verified_policy_copy(
    runtime_digest_path: &Path,
    policy_bytes: &[u8],
) -> std::io::Result<PathBuf> {
    let base_dir = runtime_digest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(env::temp_dir);
    let private_dir = base_dir.join(".sockguard-verified");
    let final_name = "sockguard.yaml";
    let tmp_name = ".sockguard.yaml.tmp";
    let final_path = private_dir.join(final_name);
    #[cfg(unix)]
    {
        use rustix::fs::{
            AtFlags, Dir, Mode, OFlags, fchmod, fstat, open, openat, renameat, unlinkat,
        };
        use std::os::unix::fs::DirBuilderExt;

        fs::create_dir_all(&base_dir)?;
        if let Err(err) = fs::DirBuilder::new().mode(0o700).create(&private_dir)
            && err.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(err);
        }
        // The worker shares this volume. Anchor every write and removal to
        // the same directory even if its name is replaced during startup.
        let dir = open(
            &private_dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        if fstat(&dir)?.st_uid != rustix::process::geteuid().as_raw() {
            return Err(std::io::Error::other("unexpected verified directory owner"));
        }
        fchmod(&dir, Mode::RWXU)?;
        let _ = unlinkat(&dir, tmp_name, AtFlags::empty());
        let mut file = fs::File::from(openat(
            &dir,
            tmp_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        file.write_all(policy_bytes)?;
        fchmod(&file, Mode::RUSR)?;
        file.sync_all()?;
        renameat(&dir, tmp_name, &dir, final_name)?;
        for entry in Dir::read_from(&dir)?.flatten() {
            let name = entry.file_name();
            if name.to_bytes().starts_with(b"sockguard-") && name.to_bytes().ends_with(b".yaml") {
                let _ = unlinkat(&dir, name, AtFlags::empty());
            }
        }
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(&private_dir)?;
        if !fs::symlink_metadata(&private_dir)?.is_dir() {
            return Err(std::io::Error::other(
                "expected a verified policy directory",
            ));
        }
        let tmp_path = private_dir.join(tmp_name);
        let _ = fs::remove_file(&tmp_path);
        let mut file = fs::File::create_new(&tmp_path)?;
        file.write_all(policy_bytes)?;
        file.sync_all()?;
        drop(file);
        let _ = fs::remove_file(&final_path);
        fs::rename(&tmp_path, &final_path)?;
        for entry in fs::read_dir(&private_dir)?.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("sockguard-") && name.ends_with(".yaml") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    Ok(final_path)
}

/// Remove any runtime digest marker (used when validation or exec fails so a
/// stale or premature digest can never survive a failed startup). A marker
/// that is already gone is not an error.
pub fn remove_digest_marker(digest_path: &Path) -> std::io::Result<()> {
    match fs::remove_file(digest_path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Clear the marker after a failed start and name any removal failure.
fn clear_marker_after(digest_path: &Path, message: String) -> String {
    match remove_digest_marker(digest_path) {
        Ok(()) => message,
        Err(err) => format!(
            "{message}; also failed to remove {}: {err}",
            digest_path.display()
        ),
    }
}

/// Validate the private verified policy with sockguard itself and publish
/// `policy.digest` only after validation succeeds (P1-6).
pub fn validate_and_publish(
    launch: &PreparedLaunch,
    env_vars: &[(String, String)],
) -> Result<(), String> {
    let mut cmd = Command::new(&launch.bin);
    cmd.args(["validate", "--strict", "--config"])
        .arg(&launch.verified_policy_path);
    cmd.env(SOCKGUARD_BIND_MOUNTS_ENV, &launch.allowed_bind_mounts);
    for (k, v) in env_vars {
        if ALLOWED_SOCKGUARD_ENV.contains(&k.as_str()) {
            cmd.env(k, v);
        }
    }
    let output = cmd.output().map_err(|e| {
        clear_marker_after(
            &launch.runtime_digest_path,
            format!("failed to run {:?} validate: {e}", launch.bin.display()),
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let message = format!(
            "sockguard config validation failed ({}): {}{}",
            output.status,
            stderr.trim(),
            if stdout.trim().is_empty() {
                String::new()
            } else {
                format!(" {}", stdout.trim())
            }
        );
        return Err(clear_marker_after(&launch.runtime_digest_path, message));
    }

    write_digest_file(&launch.runtime_digest_path, &launch.policy_digest).map_err(|e| {
        clear_marker_after(
            &launch.runtime_digest_path,
            format!(
                "failed to write {}: {e}",
                launch.runtime_digest_path.display()
            ),
        )
    })?;
    // Only a notice on the dashboard depends on this file, so a failure must not stop the proxy.
    let version = env_vars
        .iter()
        .rev()
        .find(|(k, _)| k == "CASHPILOT_VERSION")
        .map_or("dev", |(_, v)| v.as_str());
    if let Err(e) = write_proxy_version(&launch.runtime_digest_path, version, &launch.policy_digest)
    {
        eprintln!("cashpilot-socket-proxy: could not write this proxy's version: {e}");
    }
    Ok(())
}

/// Remove any stale baked digest first so it can never survive a refusal even
/// if writing the `"custom policy"` marker fails, then invoke `write_marker`.
pub fn refuse_with_custom_policy_using<F>(
    digest_path: &Path,
    reason: String,
    write_marker: F,
) -> String
where
    F: FnOnce(&Path) -> std::io::Result<()>,
{
    let remove_err = match fs::remove_file(digest_path) {
        Ok(()) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(e),
    };
    match write_marker(digest_path) {
        Ok(()) => reason,
        Err(write_err) => {
            let mut msg = format!(
                "{reason}; additionally failed to record \"custom policy\" at {}: {write_err}",
                digest_path.display()
            );
            if let Some(re) = remove_err {
                msg.push_str(&format!(" (and could not remove stale digest: {re})"));
            }
            msg
        }
    }
}

fn refuse_with_custom_policy(digest_path: &Path, reason: String) -> String {
    refuse_with_custom_policy_using(digest_path, reason, write_custom_policy_marker)
}

/// Verify policy integrity, reject `SOCKGUARD_*` env overrides, resolve bind
/// mounts, write the shared `policy.digest`, and build the sockguard argv.
///
/// Whenever the running policy cannot be proven byte-equal to the baked policy
/// (stray `SOCKGUARD_*` env, extra CLI args, or modified/mounted config file),
/// any stale digest is removed, `"custom policy"` is recorded at
/// `runtime_digest_path` (with any write failure surfaced, never ignored), and
/// startup is refused.
pub fn prepare_with_args(
    config: &LaunchConfig,
    cli_args: &[String],
) -> Result<PreparedLaunch, String> {
    if let Err(err) = parse_cli_mode(cli_args) {
        return Err(refuse_with_custom_policy(&config.runtime_digest_path, err));
    }
    if let Err(err) = reject_sockguard_env(&config.env_vars) {
        return Err(refuse_with_custom_policy(&config.runtime_digest_path, err));
    }

    // Prove byte-for-byte equality between the config file handed to sockguard
    // and the baked release policy (Lead ruling #2).
    let policy_text = match fs::read_to_string(&config.policy_path) {
        Ok(text) => text,
        Err(e) => {
            return Err(refuse_with_custom_policy(
                &config.runtime_digest_path,
                format!(
                    "failed to read sockguard policy at {}: {e}",
                    config.policy_path.display()
                ),
            ));
        }
    };
    let expected_policy = match baked_policy(Profile::Default) {
        Ok(text) => text,
        Err(e) => {
            return Err(refuse_with_custom_policy(
                &config.runtime_digest_path,
                format!("failed to render baked policy: {e}"),
            ));
        }
    };
    let actual_digest = digest_of(&policy_text);
    let expected_digest = match fs::read_to_string(&config.baked_digest_path) {
        Ok(text) if !text.trim().is_empty() => text.trim().to_owned(),
        _ => match embedded_digest() {
            Ok(d) => d,
            Err(e) => {
                return Err(refuse_with_custom_policy(
                    &config.runtime_digest_path,
                    format!("failed to compute baked policy digest: {e}"),
                ));
            }
        },
    };
    if policy_text != expected_policy || actual_digest != expected_digest {
        return Err(refuse_with_custom_policy(
            &config.runtime_digest_path,
            format!(
                "sockguard policy at {} is not byte-equal to the baked policy (got digest \
                 {actual_digest}, expected {expected_digest}); remove any mount or compose \
                 `configs:` entry over /etc/sockguard/sockguard.yaml; see UPGRADING.md (4.0)",
                config.policy_path.display()
            ),
        ));
    }

    let mut log_lines = Vec::new();
    let explicit_compose = config
        .env_get("CASHPILOT_COMPOSE_DIR")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    // One folder, so a value with a comma is not used. The proxy goes on without it: the worker
    // needs the proxy, and it binds this folder only for an update from the dashboard.
    let one_folder = explicit_compose.as_deref().filter(|dir| !dir.contains(','));
    match &explicit_compose {
        Some(dir) if one_folder.is_none() => log_lines.push(format!(
            "cashpilot-socket-proxy: CASHPILOT_COMPOSE_DIR={dir} is not used, because it has a \
             comma and takes one folder. Set it to the folder of your Compose file, and list \
             other folders in CASHPILOT_PROXY_BIND_MOUNTS"
        )),
        Some(dir) => log_lines.push(format!(
            "cashpilot-socket-proxy: using explicit CASHPILOT_COMPOSE_DIR={dir}"
        )),
        None => log_lines.push(
            "cashpilot-socket-proxy: CASHPILOT_COMPOSE_DIR unset; using deny placeholder"
                .to_owned(),
        ),
    }

    let allowed_bind_mounts = match build_allowed_bind_mounts(
        one_folder,
        config.env_get("CASHPILOT_PROXY_BIND_MOUNTS"),
    ) {
        Ok(v) => v,
        Err(err) => {
            return Err(refuse_with_custom_policy(
                &config.runtime_digest_path,
                format!("invalid CASHPILOT_PROXY_BIND_MOUNTS / CASHPILOT_COMPOSE_DIR: {err}"),
            ));
        }
    };

    // D2 + P1-5: accept SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS
    // when it equals the exact value computed by the proxy, OR when it is the
    // saved 3.x Unraid template's lone unset placeholder and no user bind paths
    // are configured.
    let default_unset = format!("{COMPOSE_DIR_UNSET},{BIND_MOUNTS_UNSET}");
    // A 3.x Compose file joins the two variables itself, so its value still has the folder that
    // is not used here.
    let joined = explicit_compose
        .as_deref()
        .map(|dir| allowed_bind_mounts.replacen(COMPOSE_DIR_UNSET, dir, 1));
    if let Some(existing) = config.env_get(SOCKGUARD_BIND_MOUNTS_ENV)
        && existing != allowed_bind_mounts
        && Some(existing) != joined.as_deref()
        && !(existing == BIND_MOUNTS_UNSET && allowed_bind_mounts == default_unset)
    {
        return Err(refuse_with_custom_policy(
            &config.runtime_digest_path,
            format!(
                "{SOCKGUARD_BIND_MOUNTS_ENV} does not match the computed allowlist; remove \
                 {SOCKGUARD_BIND_MOUNTS_ENV} and configure extra bind mounts via \
                 CASHPILOT_PROXY_BIND_MOUNTS (and CASHPILOT_COMPOSE_DIR if needed)"
            ),
        ));
    }

    // P1-6: clear any stale digest before validation/startup; digest is only
    // published by `validate_and_publish` after sockguard validates the private
    // verified copy.
    remove_digest_marker(&config.runtime_digest_path).map_err(|e| {
        format!(
            "failed to remove stale {}: {e}",
            config.runtime_digest_path.display()
        )
    })?;

    let verified_policy_path =
        write_verified_policy_copy(&config.runtime_digest_path, policy_text.as_bytes())
            .map_err(|e| format!("failed to write private verified policy copy: {e}"))?;

    Ok(PreparedLaunch {
        bin: config.sockguard_bin.clone(),
        args: vec![
            "serve".into(),
            "--config".into(),
            verified_policy_path.clone().into_os_string(),
        ],
        verified_policy_path,
        runtime_digest_path: config.runtime_digest_path.clone(),
        allowed_bind_mounts,
        policy_digest: actual_digest,
        log_lines,
    })
}

/// Convenience wrapper for `prepare_with_args(config, &[])`.
pub fn prepare(config: &LaunchConfig) -> Result<PreparedLaunch, String> {
    prepare_with_args(config, &[])
}

//! `cashpilot-worker migrate-owners` (3.x `python -m app.owner_migrate`, `main()` at
//! `app/owner_migrate.py:882-962`) and `cashpilot-worker migrate-copy` (the helper's job).
//!
//! Like 3.x, `migrate-owners` takes no options: arguments are ignored. It runs from the compose
//! file as root with the host's raw Docker socket and the state folder at `/state`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::engine::DockerEngine;
use super::{Engine, Log, Migrator, State, pairs};
use crate::docker::DockerClient;

/// Where the migrator finds Docker unless `DOCKER_HOST` names another socket.
pub const DEFAULT_DOCKER_HOST: &str = "unix:///var/run/docker.sock";
pub const STATE_DIR: &str = "/state";

/// 3.x `_docker_host`: `DOCKER_HOST` when set, else the host's usual socket. Only a Unix socket is
/// accepted, and any other value is refused without repeating it, because such a URL can carry a
/// login.
pub fn docker_host(raw: Option<&str>) -> Result<String, String> {
    let host = raw.unwrap_or("").trim();
    if host.is_empty() {
        return Ok(DEFAULT_DOCKER_HOST.to_owned());
    }
    if !host.starts_with("unix:///") {
        return Err("DOCKER_HOST must name a Unix socket (unix:///path/to/docker.sock): the migrator needs the \
                    host's own Docker socket. The value is not shown, because it can hold a login."
            .to_owned());
    }
    Ok(host.to_owned())
}

/// 3.x `_say_docker_host_is_wrong`: when `DOCKER_HOST` is set, the line that names it as the
/// likely cause of `what`. `None` when it is not set.
pub fn docker_host_is_wrong(what: &str, raw: Option<&str>) -> Option<String> {
    let host = raw.unwrap_or("").trim();
    if host.is_empty() {
        return None;
    }
    Some(format!(
        "{what} through DOCKER_HOST={host}. The migrator needs the host's own Docker socket, not the \
         socket proxy's: point DOCKER_HOST at the host socket you bind into cashpilot-migrate, or remove \
         it to use {DEFAULT_DOCKER_HOST}."
    ))
}

/// `%(asctime)s` as Python's logging writes it: `2026-12-20 03:18:30,123` (UTC in the container).
pub fn asctime() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let millis = now.subsec_millis();
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02},{millis:03}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn log_error(message: &str) {
    println!("{} ERROR {message}", asctime());
}

/// `migrate-owners`: returns the process exit code.
pub fn migrate_owners() -> u8 {
    let raw_host = std::env::var("DOCKER_HOST").ok();
    let host = match docker_host(raw_host.as_deref()) {
        Ok(h) => h,
        Err(msg) => {
            eprintln!("{msg}");
            return 1;
        }
    };
    let engine = match DockerClient::from_host(&host)
        .map_err(|e| super::EngineError::Other(e.to_string()))
        .and_then(DockerEngine::connect)
    {
        Ok(e) => e,
        Err(e) => {
            if let Some(line) = docker_host_is_wrong("Cannot reach Docker", raw_host.as_deref()) {
                log_error(&line);
            }
            eprintln!("cannot reach Docker: {e}");
            return 1;
        }
    };
    let me = match engine.container(&cashpilot_config::check::hostname()) {
        Ok(me) => me,
        Err(e) => {
            // The proxy's filtered socket hides this container (it has no owner label), and the
            // migration needs the unfiltered one anyway.
            if let Some(line) =
                docker_host_is_wrong("Cannot find this container", raw_host.as_deref())
            {
                log_error(&line);
            }
            eprintln!("cannot find this container: {e}");
            return 1;
        }
    };
    let project = me
        .get("Config")
        .and_then(|c| c.get("Labels"))
        .and_then(|l| l.get("com.docker.compose.project"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let self_id = me
        .get("Id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    // docker-py `container.image.id`: the image by the id the container records.
    let own_image = me
        .get("ImageID")
        .or_else(|| me.get("Image"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if let Err(e) = private_state_dir(Path::new(STATE_DIR)) {
        eprintln!("cannot use {STATE_DIR}: {e}");
        return 1;
    }
    let image = match engine.image_id(&own_image) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("cannot read this container's image: {e}");
            return 1;
        }
    };
    let raw_pairs = std::env::var("CASHPILOT_MIGRATE_COMPOSE_VOLUMES").unwrap_or_default();
    let mut migrator = Migrator::new(&engine, State::new(STATE_DIR), image, project, self_id)
        .with_log(Log::printing());
    match migrator.run(&pairs(&raw_pairs)) {
        Ok(code) => u8::try_from(code).unwrap_or(1),
        Err(fault) => {
            eprintln!("{fault}");
            1
        }
    }
}

#[cfg(unix)]
fn private_state_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn private_state_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::metadata(dir).map(|_| ())
}

/// `migrate-copy`: the helper's job on `/from` and `/to`, or with `digest` the digest of `/from`
/// alone; returns the process exit code. Any other argument is refused before anything is read.
pub fn migrate_copy(mode: Option<&str>) -> u8 {
    let outcome = match mode {
        None => super::copy::run(super::copy::FROM, super::copy::TO),
        Some(super::DIGEST_MODE) => super::copy::run_digest(super::copy::FROM),
        Some(other) => Err(format!("migrate-copy: unknown argument {other:?}")),
    };
    match outcome {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(msg) => {
            eprintln!("{msg}");
            1
        }
    }
}

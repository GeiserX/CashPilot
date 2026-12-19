//! Local Docker Desktop detection and named-pipe probing
//! (Go `internal/runtime/engine_local.go:11-78`).

use crate::engine_state::{REASON_ACCESS_DENIED, REASON_RUNNING, REASON_WINDOWS_CONTAINERS};

pub const DOCKER_DESKTOP_WINDOWS_PIPE: &str = "dockerDesktopWindowsEngine";

/// Prefer the pipes named by Docker Desktop's own contexts, then try the default
/// pipe, which Docker Desktop can use in either container mode
/// (Go `internal/runtime/engine_local.go:15-19`).
pub const DOCKER_DESKTOP_PIPES: [&str; 3] = [
    "dockerDesktopLinuxEngine",
    DOCKER_DESKTOP_WINDOWS_PIPE,
    "docker_engine",
];

/// Docker Desktop's own context names (Go `internal/runtime/engine_local.go:23-28`).
fn is_docker_desktop_context(docker_context: &str) -> bool {
    matches!(
        docker_context.trim().to_ascii_lowercase().as_str(),
        "" | "default" | "desktop-linux" | "desktop-windows"
    )
}

/// Whether the engine reached is this PC's own Docker Desktop
/// (Go `runtime.LocalDockerDesktop`, `internal/runtime/engine_local.go:35-58`).
pub fn local_docker_desktop(docker_host: &str, docker_context: &str) -> bool {
    if !is_docker_desktop_context(docker_context) {
        return false;
    }
    let host = docker_host.trim();
    if host.is_empty() {
        return true;
    }
    let lower = host.to_ascii_lowercase();
    if !lower.starts_with("npipe://") {
        return false;
    }
    // npipe:////./pipe/<name>: "." is this machine.
    let without_scheme = lower.strip_prefix("npipe:").unwrap_or("");
    let trimmed = without_scheme.trim_start_matches('/');
    let Some(name) = trimmed.strip_prefix("./pipe/") else {
        return false;
    };
    DOCKER_DESKTOP_PIPES
        .iter()
        .any(|pipe| name.eq_ignore_ascii_case(pipe))
}

/// Outcome of pinging a single Docker Desktop named pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipePingResult {
    /// Pipe answered with the daemon's `OSType` header (e.g. `"linux"` or `"windows"`).
    Ok { os_type: String },
    /// Pipe exists, but the current account received access denied (`fs.ErrPermission`).
    PermissionDenied,
    /// Pipe absent or other transient/connect error.
    Unavailable,
}

/// Probe Docker Desktop's three local named pipes in Go's exact order
/// (Go `probeDockerDesktopPipes`, `internal/runtime/engine_local.go:60-78`).
pub fn probe_docker_desktop_pipes<F>(mut ping: F) -> &'static str
where
    F: FnMut(&str) -> PipePingResult,
{
    let mut denied = false;
    for pipe in DOCKER_DESKTOP_PIPES {
        let host = format!("npipe:////./pipe/{pipe}");
        match ping(&host) {
            PipePingResult::Ok { os_type } => {
                if pipe == DOCKER_DESKTOP_WINDOWS_PIPE || os_type.eq_ignore_ascii_case("windows") {
                    return REASON_WINDOWS_CONTAINERS;
                }
                return REASON_RUNNING;
            }
            PipePingResult::PermissionDenied => {
                denied = true;
            }
            PipePingResult::Unavailable => {}
        }
    }
    if denied {
        return REASON_ACCESS_DENIED;
    }
    ""
}

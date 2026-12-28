//! Container engine readiness classification (Go `internal/runtime/engine_state.go:13-175`).

use crate::i18n;
use crate::traits::RuntimeStatus;
use serde::{Deserialize, Serialize};

pub const REASON_RUNNING: &str = "running";
pub const REASON_NOT_INSTALLED: &str = "not-installed";
pub const REASON_NOT_RUNNING: &str = "not-running";
pub const REASON_UNREACHABLE: &str = "unreachable";
pub const REASON_WINDOWS_CONTAINERS: &str = "windows-containers";
pub const REASON_ACCESS_DENIED: &str = "access-denied";
pub const REASON_WSL_MISSING: &str = "wsl-missing";
pub const REASON_WSL_OUTDATED: &str = "wsl-outdated";
pub const REASON_VIRTUALIZATION_OFF: &str = "virtualization-off";
pub const REASON_FIRST_START: &str = "first-start-pending";

pub const HINT_YES: &str = "yes";
pub const HINT_NO: &str = "no";

/// Host facts handed into engine status classification (Go `runtime.HostHints`,
/// `internal/runtime/engine_state.go:37-51`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHints {
    pub docker_installed: String,
    pub docker_started: String,
    pub docker_running: String,
    pub virtualization: String,
    pub wsl: String,
    pub wsl_version: String,
    pub docker_backend: String,
    pub docker_users_listed: String,
    pub docker_users_token: String,
    pub restart_pending: String,
}

/// What dialling the engine's endpoint itself said (Go `runtime.endpointState`,
/// `internal/runtime/engine_state.go:55-63`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EndpointState {
    #[default]
    Unknown,
    Present,
    Absent,
    Denied,
    Refused,
}

/// Everything `Status` observed, turned into `(reason, message)` by [`classify`]
/// (Go `runtime.dockerEvidence`, `internal/runtime/engine_state.go:66-75`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DockerEvidence {
    pub goos: String,
    pub ping_ok: bool,
    pub os_type: String,
    pub endpoint: EndpointState,
    pub host_set: bool,
    pub tools: bool,
    pub install: bool,
    pub host: HostHints,
}

/// Pure classification of container engine evidence into `(reason, message)`
/// (Go `internal/runtime/engine_state.go:79-138`).
pub fn classify(locale: &str, ev: &DockerEvidence) -> (&'static str, String) {
    let win = ev.goos == "windows";
    if ev.ping_ok {
        if ev.os_type.eq_ignore_ascii_case("windows") {
            return (
                REASON_WINDOWS_CONTAINERS,
                i18n::t(locale, "go.runtime.engine.windowsContainers", &[]),
            );
        }
        return (
            REASON_RUNNING,
            i18n::t(locale, "go.runtime.engine.running", &[]),
        );
    }
    let h = &ev.host;
    if ev.endpoint == EndpointState::Denied {
        return (REASON_ACCESS_DENIED, access_denied_message(locale, win, h));
    }
    if ev.host_set {
        return (
            REASON_UNREACHABLE,
            i18n::t(
                locale,
                "go.runtime.engine.hostUnreachable",
                &[("var", "DOCKER_HOST")],
            ),
        );
    }
    if not_installed(ev) {
        if win {
            return (
                REASON_NOT_INSTALLED,
                i18n::t(locale, "go.runtime.engine.desktopNotInstalled", &[]),
            );
        }
        return (
            REASON_NOT_INSTALLED,
            i18n::t(locale, "go.runtime.engine.chooseRuntime", &[]),
        );
    }
    let unreachable = i18n::t(locale, "go.runtime.engine.unreachable", &[]);
    if !win {
        if ev.install || ev.endpoint == EndpointState::Refused {
            return (
                REASON_NOT_RUNNING,
                i18n::t(locale, "go.runtime.engine.notRunning", &[]),
            );
        }
        return (REASON_UNREACHABLE, unreachable);
    }
    let restart = if h.restart_pending == HINT_YES {
        format!(
            " {}",
            i18n::t(locale, "go.runtime.engine.restartPending", &[])
        )
    } else {
        String::new()
    };
    let wsl = h.docker_backend != "hyperv";
    if h.virtualization == HINT_NO {
        return (
            REASON_VIRTUALIZATION_OFF,
            format!(
                "{}{restart}",
                i18n::t(locale, "go.runtime.engine.virtualizationOff", &[])
            ),
        );
    }
    if wsl && h.wsl == "missing" {
        return (
            REASON_WSL_MISSING,
            format!(
                "{}{restart}",
                i18n::t(
                    locale,
                    "go.runtime.engine.wslMissing",
                    &[("command", "wsl --install --no-distribution")],
                )
            ),
        );
    }
    if wsl && h.wsl == "outdated" {
        let message = if !h.wsl_version.is_empty() {
            i18n::t(
                locale,
                "go.runtime.engine.wslOutdated",
                &[
                    ("version", h.wsl_version.as_str()),
                    ("min", "2.1.5"),
                    ("command", "wsl --update"),
                ],
            )
        } else {
            i18n::t(
                locale,
                "go.runtime.engine.wslTooOld",
                &[("min", "2.1.5"), ("command", "wsl --update")],
            )
        };
        return (REASON_WSL_OUTDATED, format!("{message}{restart}"));
    }
    if h.docker_installed == HINT_YES && h.docker_started == HINT_NO && h.docker_running != HINT_YES
    {
        return (
            REASON_FIRST_START,
            format!(
                "{}{restart}",
                i18n::t(locale, "go.runtime.engine.firstStart", &[])
            ),
        );
    }
    if h.docker_running == HINT_YES {
        return (
            REASON_NOT_RUNNING,
            format!(
                "{}{restart}",
                i18n::t(locale, "go.runtime.engine.engineStarting", &[])
            ),
        );
    }
    if h.docker_installed == HINT_NO {
        return (
            REASON_UNREACHABLE,
            format!(
                "{}{restart}",
                i18n::t(locale, "go.runtime.engine.noEngine", &[])
            ),
        );
    }
    if h.docker_installed != HINT_YES {
        return (REASON_UNREACHABLE, format!("{unreachable}{restart}"));
    }
    (
        REASON_NOT_RUNNING,
        format!(
            "{}{restart}",
            i18n::t(locale, "go.runtime.engine.engineStopped", &[])
        ),
    )
}

/// Go `internal/runtime/engine_state.go:145-165`.
pub fn not_installed(ev: &DockerEvidence) -> bool {
    if ev.tools || ev.install {
        return false;
    }
    if matches!(
        ev.endpoint,
        EndpointState::Present | EndpointState::Refused | EndpointState::Denied
    ) {
        return false;
    }
    if ev.goos == "windows" {
        if ev.host.docker_running == HINT_YES {
            return false;
        }
        match ev.host.docker_installed.as_str() {
            HINT_YES => return false,
            HINT_NO => return true,
            _ => {}
        }
    }
    ev.endpoint == EndpointState::Absent
}

/// Go `internal/runtime/engine_state.go:167-175`.
pub fn access_denied_message(locale: &str, win: bool, h: &HostHints) -> String {
    if !win {
        return i18n::t(
            locale,
            "go.runtime.engine.deniedLinux",
            &[("command", "sudo usermod -aG docker $USER")],
        );
    }
    if h.docker_users_listed == HINT_YES && h.docker_users_token != HINT_YES {
        return i18n::t(
            locale,
            "go.runtime.engine.deniedSignIn",
            &[("group", "docker-users")],
        );
    }
    i18n::t(
        locale,
        "go.runtime.engine.deniedWindows",
        &[("group", "docker-users")],
    )
}

/// What this computer knows about its Docker besides what the engine itself says.
pub trait ThisPc: Send + Sync {
    /// What was read last. It returns at once: the state of the app asks this each time.
    fn hints(&self) -> HostHints;

    /// The next step of the setup of Docker for the user, or `""`.
    fn setup_task(&self, status: &RuntimeStatus, locale: &str) -> String;
}

impl RuntimeStatus {
    /// Say what was seen of Docker: whether it can run the services, why not, and what the user
    /// can do. Every status of Docker goes through this one, so that an engine which answers but
    /// runs Windows containers counts nowhere as available. A status without a look at Docker
    /// stays as it is.
    pub fn judge(&mut self, locale: &str, host: HostHints) {
        let Some(seen) = &mut self.seen else { return };
        seen.host = host;
        let (reason, message) = classify(locale, seen);
        self.available = reason == REASON_RUNNING;
        self.reason = reason.to_owned();
        self.message = message;
    }
}

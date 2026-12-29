//! Windows Docker setup checklist (A1–A12) derived from one reading of `HostFacts`
//! and the runtime's reason code (Go `internal/winvm/dockerguide.go:20-469` and
//! `host_check.go:67-78`).

use crate::engine_state::{REASON_ACCESS_DENIED, REASON_RUNNING, REASON_WINDOWS_CONTAINERS};
use crate::facts::{
    BACKEND_HYPERV, HostFacts, MIN_WSL_VERSION, Tri, WINDOWS11_BUILD, WSL_MISSING, WSL_OUTDATED,
    WSL_READY,
};
use cashpilot_desktop_app::i18n;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const STEP_DONE: &str = "done";
pub const STEP_NEEDS_YOU: &str = "needs-you";
pub const STEP_BLOCKED: &str = "blocked";
pub const STEP_UNKNOWN: &str = "unknown";
pub const STEP_NOTE: &str = "note";

pub const ACTION_NONE: &str = "";
pub const ACTION_URL: &str = "url";
pub const ACTION_WINDOWS_UPDATE: &str = "windows-update";
pub const ACTION_START_DOCKER: &str = "start-docker";
pub const ACTION_SHOW_DOCKER: &str = "show-docker";
pub const ACTION_FIRMWARE: &str = "firmware";
pub const ACTION_ELEVATED: &str = "elevated";
pub const ACTION_RUN: &str = "run";

pub const OP_WSL_INSTALL: &str = "wsl-install";
pub const OP_WSL_UPDATE: &str = "wsl-update";
pub const OP_DOCKER_USERS: &str = "docker-users";
pub const OP_LANMAN_SERVER: &str = "lanmanserver-auto";
pub const OP_DOCKER_INSTALL: &str = "docker-install";
pub const OP_LINUX_ENGINE: &str = "linux-engine";
pub const OP_HYPERVISOR_LAUNCH: &str = "hypervisor-launch";

pub const DOCKER_DOWNLOAD_URL: &str = "https://www.docker.com/products/docker-desktop/";
pub const VIRTUALIZATION_HELP_URL: &str = "https://support.microsoft.com/en-us/windows/enable-virtualization-on-windows-c5578302-6e43-4b4b-a12d-29d6d7b86a1c";

pub const MIN_WINDOWS10_BUILD: i32 = 19_045;
pub const MIN_WINDOWS11_BUILD: i32 = 22_631;

/// Next safe action for a checklist step (Go `winvm.StepAction`,
/// `internal/winvm/dockerguide.go:68-76`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepAction {
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub op: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub manual: String,
}

/// One row of the Windows Docker checklist (Go `winvm.Step`,
/// `internal/winvm/dockerguide.go:79-91`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub id: String,
    pub title: String,
    pub state: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blocked_by: String,
    pub action: StepAction,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub help: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub help_url: String,
}

fn step_after(id: &str) -> &'static [&'static str] {
    match id {
        "a4" => &["a3"],
        "a5" => &["a1"],
        "a6" => &["a2", "a3", "a4", "a5"],
        "a7" => &["a5"],
        "a9" => &["a6"],
        _ => &[],
    }
}

/// Derive the Windows Docker setup checklist (A1–A12)
/// (Go `winvm.DockerSteps`, `internal/winvm/dockerguide.go:106-135`).
///
/// `without_docker`: this version can run apps without Docker on this computer.
pub fn docker_steps(
    f: &HostFacts,
    reason: &str,
    local: bool,
    without_docker: bool,
    locale: &str,
) -> Vec<Step> {
    if !f.supported || f.os != "windows" {
        return Vec::new();
    }
    let reason = desktop_reason(f, reason, local);
    let proven = reason == REASON_RUNNING || reason == REASON_WINDOWS_CONTAINERS;
    let linux_proven = reason == REASON_RUNNING;
    let wsl_backend = f.docker_backend != BACKEND_HYPERV;

    let mut steps = vec![
        windows_step(f, proven, locale),
        virtualization_step(f, linux_proven, without_docker, locale),
    ];
    if wsl_backend {
        steps.push(wsl_feature_step(f, linux_proven, locale));
        steps.push(wsl_version_step(f, linux_proven, locale));
    }
    steps.push(installed_step(f, proven, locale));
    steps.push(running_step(f, proven, locale));
    steps.push(terms_step(f, reason, proven, locale));
    if reason == REASON_ACCESS_DENIED {
        steps.push(docker_users_step(f, locale));
    }
    steps.push(linux_containers_step(reason, locale));
    steps.push(other_hypervisor_step(f, linux_proven, locale));
    steps.push(virtual_machine_step(f, linux_proven, locale));
    steps.push(lanman_step(f, linux_proven, locale));
    mark_blocked(steps)
}

/// Whether this PC's own Docker Desktop runs Linux containers
/// (Go `winvm.LocalLinuxEngine`, `internal/winvm/dockerguide.go:142-144`).
pub fn local_linux_engine(f: &HostFacts, reason: &str, local: bool) -> bool {
    desktop_reason(f, reason, local) == REASON_RUNNING
}

/// Separate the setup checklist from the engine used for deploys
/// (Go `desktopReason`, `internal/winvm/dockerguide.go:147-155`).
pub fn desktop_reason<'a>(f: &'a HostFacts, reason: &'a str, local: bool) -> &'a str {
    if !f.desktop_engine_reason.is_empty() {
        return f.desktop_engine_reason.as_str();
    }
    if !local
        || ((reason == REASON_RUNNING || reason == REASON_WINDOWS_CONTAINERS)
            && f.docker_desktop_running != Tri::Yes)
    {
        return "";
    }
    reason
}

/// Extract the next local Windows checklist task text for `RuntimeStatus.setup_task`
/// (Go `dockerSetupTask`, `host_check.go:67-78`).
pub fn docker_setup_task(steps: &[Step]) -> String {
    let mut unknown = String::new();
    for step in steps {
        if step.state == STEP_NEEDS_YOU {
            return step.text.clone();
        }
        if step.id == "a6" && step.state == STEP_UNKNOWN {
            unknown = step.text.clone();
        }
    }
    unknown
}

fn mark_blocked(mut steps: Vec<Step>) -> Vec<Step> {
    let mut state: BTreeMap<String, String> = BTreeMap::new();
    for s in &mut steps {
        if s.state != STEP_DONE {
            for &dep in step_after(&s.id) {
                if let Some(st) = state.get(dep)
                    && (st == STEP_NEEDS_YOU || st == STEP_BLOCKED)
                {
                    s.state = STEP_BLOCKED.to_owned();
                    s.blocked_by = dep.to_owned();
                    s.action = StepAction::default();
                    break;
                }
            }
        }
        state.insert(s.id.clone(), s.state.clone());
    }
    steps
}

fn check_again_label(locale: &str) -> String {
    i18n::t(locale, "dockerguide.checkAgain", &[])
}

fn docker_terms_sentence(locale: &str) -> String {
    i18n::t(locale, "go.winvm.guide.termsSentence", &[])
}

fn bios_help(locale: &str) -> String {
    i18n::t(locale, "go.winvm.guide.biosHelp", &[])
}

fn hypervisor_names(names: &[String], locale: &str) -> String {
    match names.len() {
        0 => i18n::t(locale, "go.winvm.guide.a10.unnamed", &[]),
        1 => names[0].clone(),
        _ => {
            let sep = i18n::t(locale, "go.winvm.guide.a10.namesSeparator", &[]);
            let list = names[..names.len() - 1].join(&sep);
            let last = &names[names.len() - 1];
            i18n::t(
                locale,
                "go.winvm.guide.a10.namesAnd",
                &[("list", list.as_str()), ("last", last.as_str())],
            )
        }
    }
}

fn windows_step(f: &HostFacts, proven: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a1".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a1.title", &[]),
        ..Step::default()
    };
    if f.build == 0 {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a1.unknown", &[]);
        return s;
    }
    let win11 = f.build >= WINDOWS11_BUILD;
    let name = if win11 { "Windows 11" } else { "Windows 10" };
    let build = f.build.to_string();
    let supported = f.build >= MIN_WINDOWS11_BUILD || (!win11 && f.build >= MIN_WINDOWS10_BUILD);
    if supported || proven {
        s.state = STEP_DONE.to_owned();
        s.text = if win11 {
            i18n::t(locale, "go.winvm.guide.a1.win11", &[("build", &build)])
        } else {
            i18n::t(locale, "go.winvm.guide.a1.win10", &[("build", &build)])
        };
        return s;
    }
    let need = if win11 {
        MIN_WINDOWS11_BUILD
    } else {
        MIN_WINDOWS10_BUILD
    }
    .to_string();
    let check = check_again_label(locale);
    s.state = STEP_NEEDS_YOU.to_owned();
    s.text = i18n::t(
        locale,
        "go.winvm.guide.a1.tooOld",
        &[
            ("name", name),
            ("build", &build),
            ("need", &need),
            ("check", &check),
        ],
    );
    s.action = StepAction {
        kind: ACTION_WINDOWS_UPDATE.to_owned(),
        label: i18n::t(locale, "go.winvm.guide.a1.action", &[]),
        ..StepAction::default()
    };
    s
}

fn virtualization_step(f: &HostFacts, proven: bool, without_docker: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a2".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a2.title", &[]),
        ..Step::default()
    };
    if proven {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a2.done", &[]);
    } else if f.is_vm == Tri::Yes {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a2.inVM", &[]);
    } else if f.virtualization == Tri::No {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a2.off", &[]);
        s.action = StepAction {
            kind: ACTION_FIRMWARE.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.a2.action", &[]),
            ..StepAction::default()
        };
        s.help = bios_help(locale);
        s.help_url = VIRTUALIZATION_HELP_URL.to_owned();
    } else if f.virtualization == Tri::Yes && f.hypervisor_present == Tri::No && f.slat == Tri::No {
        s.state = STEP_NEEDS_YOU.to_owned();
        let text = if without_docker {
            "go.winvm.guide.a2.noSLAT"
        } else {
            "go.winvm.guide.a2.noSLAT.dockerOnly"
        };
        s.text = i18n::t(locale, text, &[]);
    } else if f.virtualization == Tri::Yes {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a2.on", &[]);
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a2.unknown", &[]);
    }
    s
}

fn wsl_feature_step(f: &HostFacts, proven: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a3".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a3.title", &[]),
        ..Step::default()
    };
    if proven {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a3.proven", &[]);
    } else if f.wsl == WSL_MISSING {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a3.missing", &[]);
        s.action = StepAction {
            kind: ACTION_ELEVATED.to_owned(),
            op: OP_WSL_INSTALL.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.a3.action", &[]),
            manual: i18n::t(
                locale,
                "go.winvm.guide.a3.manual",
                &[("command", "wsl --install --no-distribution")],
            ),
            ..StepAction::default()
        };
    } else if f.vm_platform_feature == Tri::Yes {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a3.on", &[]);
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a3.unknown", &[]);
    }
    s
}

fn wsl_version_step(f: &HostFacts, proven: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a4".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a4.title", &[]),
        ..Step::default()
    };
    if proven {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a4.proven", &[]);
    } else if f.wsl == WSL_READY {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(
            locale,
            "go.winvm.guide.a4.ready",
            &[("version", &f.wsl_version), ("min", MIN_WSL_VERSION)],
        );
    } else if f.wsl == WSL_OUTDATED {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = if !f.wsl_version.is_empty() {
            i18n::t(
                locale,
                "go.winvm.guide.a4.outdatedVersion",
                &[("version", &f.wsl_version), ("min", MIN_WSL_VERSION)],
            )
        } else {
            i18n::t(
                locale,
                "go.winvm.guide.a4.outdated",
                &[("min", MIN_WSL_VERSION)],
            )
        };
        s.action = StepAction {
            kind: ACTION_ELEVATED.to_owned(),
            op: OP_WSL_UPDATE.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.a4.action", &[]),
            manual: i18n::t(
                locale,
                "go.winvm.guide.a4.manual",
                &[("command", "wsl --update")],
            ),
            ..StepAction::default()
        };
    } else if f.wsl == WSL_MISSING {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a4.missing", &[]);
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a4.unknown", &[]);
    }
    s
}

fn installed_step(f: &HostFacts, proven: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a5".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a5.title", &[]),
        ..Step::default()
    };
    if proven || f.docker_desktop_installed == Tri::Yes {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a5.done", &[]);
    } else if f.docker_desktop_installed == Tri::No {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a5.missing", &[]);
        s.action = StepAction {
            kind: ACTION_RUN.to_owned(),
            op: OP_DOCKER_INSTALL.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.a5.action", &[]),
            url: DOCKER_DOWNLOAD_URL.to_owned(),
            ..StepAction::default()
        };
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a5.unknown", &[]);
    }
    s
}

fn running_step(f: &HostFacts, engine_up: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a6".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a6.title", &[]),
        ..Step::default()
    };
    if engine_up {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a6.done", &[]);
    } else if f.docker_desktop_running == Tri::Yes {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a6.starting", &[]);
        s.action = StepAction {
            kind: ACTION_SHOW_DOCKER.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.action.showDocker", &[]),
            ..StepAction::default()
        };
    } else if f.docker_desktop_running == Tri::No {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a6.stopped", &[]);
        s.action = StepAction {
            kind: ACTION_START_DOCKER.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.action.startDocker", &[]),
            ..StepAction::default()
        };
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a6.unknown", &[]);
    }
    s
}

fn terms_step(f: &HostFacts, reason: &str, engine_up: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a7".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a7.title", &[]),
        ..Step::default()
    };
    let open = if f.docker_desktop_running == Tri::Yes {
        StepAction {
            kind: ACTION_SHOW_DOCKER.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.action.showDocker", &[]),
            ..StepAction::default()
        }
    } else {
        StepAction {
            kind: ACTION_START_DOCKER.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.action.startDocker", &[]),
            ..StepAction::default()
        }
    };
    if engine_up {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a7.done", &[]);
    } else if reason == crate::engine_state::REASON_FIRST_START
        || (f.docker_desktop_installed == Tri::Yes && f.docker_desktop_started == Tri::No)
    {
        let terms = docker_terms_sentence(locale);
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a7.notOpened", &[("terms", &terms)]);
        s.action = open;
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a7.unknown", &[]);
        if f.docker_desktop_running == Tri::Yes {
            s.action = open;
        }
    }
    s
}

fn docker_users_step(f: &HostFacts, locale: &str) -> Step {
    let mut s = Step {
        id: "a8".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a8.title", &[]),
        state: STEP_NEEDS_YOU.to_owned(),
        ..Step::default()
    };
    if f.docker_users_listed == Tri::Yes && f.docker_users_token != Tri::Yes {
        let check = check_again_label(locale);
        s.text = i18n::t(locale, "go.winvm.guide.a8.signIn", &[("check", &check)]);
        return s;
    }
    if f.docker_users_token == Tri::Yes {
        s.text = i18n::t(locale, "go.winvm.guide.a8.refused", &[]);
        return s;
    }
    s.text = i18n::t(locale, "go.winvm.guide.a8.join", &[]);
    s.action = StepAction {
        kind: ACTION_ELEVATED.to_owned(),
        op: OP_DOCKER_USERS.to_owned(),
        label: i18n::t(locale, "go.winvm.guide.a8.action", &[]),
        manual: i18n::t(locale, "go.winvm.guide.a8.manual", &[]),
        ..StepAction::default()
    };
    s
}

fn linux_containers_step(reason: &str, locale: &str) -> Step {
    let mut s = Step {
        id: "a9".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a9.title", &[]),
        ..Step::default()
    };
    match reason {
        REASON_RUNNING => {
            s.state = STEP_DONE.to_owned();
            s.text = i18n::t(locale, "go.winvm.guide.a9.done", &[]);
        }
        REASON_WINDOWS_CONTAINERS => {
            let check = check_again_label(locale);
            s.state = STEP_NEEDS_YOU.to_owned();
            s.text = i18n::t(locale, "go.winvm.guide.a9.windows", &[]);
            s.action = StepAction {
                kind: ACTION_RUN.to_owned(),
                op: OP_LINUX_ENGINE.to_owned(),
                label: i18n::t(locale, "go.winvm.guide.a9.action", &[]),
                manual: i18n::t(
                    locale,
                    "go.winvm.guide.a9.manual",
                    &[("menu", "Switch to Linux containers"), ("check", &check)],
                ),
                ..StepAction::default()
            };
        }
        _ => {
            s.state = STEP_UNKNOWN.to_owned();
            s.text = i18n::t(locale, "go.winvm.guide.a9.unknown", &[]);
        }
    }
    s
}

fn other_hypervisor_step(f: &HostFacts, linux_up: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a10".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a10.title", &[]),
        ..Step::default()
    };
    let names = hypervisor_names(&f.other_hypervisor_names, locale);
    if f.other_hypervisors == Tri::Yes && linux_up {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a10.coexists", &[("names", &names)]);
    } else if f.other_hypervisors == Tri::Yes && hypervisor_off_at_boot(f) {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a10.offAtBoot", &[("names", &names)]);
        s.action = StepAction {
            kind: ACTION_ELEVATED.to_owned(),
            op: OP_HYPERVISOR_LAUNCH.to_owned(),
            label: i18n::t(locale, "go.winvm.guide.a10.action", &[]),
            manual: i18n::t(
                locale,
                "go.winvm.guide.a10.manual",
                &[
                    ("enum", r#"bcdedit /enum "{current}""#),
                    ("setting", "hypervisorlaunchtype"),
                    ("value", "Auto"),
                    ("set", "bcdedit /set hypervisorlaunchtype auto"),
                ],
            ),
            ..StepAction::default()
        };
    } else if f.other_hypervisors == Tri::Yes {
        s.state = STEP_NOTE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a10.note", &[("names", &names)]);
    } else if f.other_hypervisors == Tri::No {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a10.none", &[]);
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a10.unknown", &[]);
    }
    s
}

/// Go `hypervisorOffAtBoot`, `internal/winvm/dockerguide.go:426-429`.
pub fn hypervisor_off_at_boot(f: &HostFacts) -> bool {
    f.hypervisor_present == Tri::No
        && f.firmware == Tri::Yes
        && f.vm_platform_feature == Tri::Yes
        && f.restart_pending == Tri::No
        && f.is_vm != Tri::Yes
}

fn virtual_machine_step(f: &HostFacts, linux_up: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a11".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a11.title", &[]),
        ..Step::default()
    };
    if f.is_vm == Tri::Yes && linux_up {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a11.done", &[]);
    } else if f.is_vm == Tri::Yes {
        s.state = STEP_NEEDS_YOU.to_owned();
        s.text = i18n::t(
            locale,
            "go.winvm.guide.a11.nested",
            &[(
                "command",
                "Set-VMProcessor -VMName <name> -ExposeVirtualizationExtensions $true",
            )],
        );
    } else if f.is_vm == Tri::No {
        s.state = STEP_DONE.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a11.notVM", &[]);
    } else {
        s.state = STEP_UNKNOWN.to_owned();
        s.text = i18n::t(locale, "go.winvm.guide.a11.unknown", &[]);
    }
    s
}

fn lanman_step(f: &HostFacts, linux_up: bool, locale: &str) -> Step {
    let mut s = Step {
        id: "a12".to_owned(),
        title: i18n::t(locale, "go.winvm.guide.a12.title", &[]),
        ..Step::default()
    };
    if linux_up && matches!(f.lanman_server.as_str(), "manual" | "disabled" | "absent") {
        s.state = STEP_NOTE.to_owned();
        s.text = i18n::t(
            locale,
            "go.winvm.guide.a12.runs",
            &[("start", &f.lanman_server)],
        );
        return s;
    }
    match f.lanman_server.as_str() {
        "auto" => {
            s.state = STEP_DONE.to_owned();
            s.text = i18n::t(locale, "go.winvm.guide.a12.auto", &[]);
        }
        "absent" => {
            s.state = STEP_NEEDS_YOU.to_owned();
            s.text = i18n::t(locale, "go.winvm.guide.a12.absent", &[]);
        }
        "manual" | "disabled" => {
            s.state = STEP_NEEDS_YOU.to_owned();
            s.text = i18n::t(
                locale,
                "go.winvm.guide.a12.needsAuto",
                &[("start", &f.lanman_server)],
            );
            s.action = StepAction {
                kind: ACTION_ELEVATED.to_owned(),
                op: OP_LANMAN_SERVER.to_owned(),
                label: i18n::t(locale, "go.winvm.guide.a12.action", &[]),
                manual: i18n::t(
                    locale,
                    "go.winvm.guide.a12.manual",
                    &[("command", "Set-Service LanmanServer -StartupType Automatic")],
                ),
                ..StepAction::default()
            };
        }
        _ => {
            s.state = STEP_UNKNOWN.to_owned();
            s.text = i18n::t(locale, "go.winvm.guide.a12.unknown", &[]);
        }
    }
    s
}

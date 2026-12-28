//! B19g: Windows host setup, Docker checklist, guided setup resume, and NUC-trial
//! carried items E (Credential Manager 1312) and F (WSL2 Docker Engine discovery).
//!
//! Owns ledger rows R22–R34 (`plan/DESKTOP.md`) plus CARRIED E and F (`plan/CARRIED.md`).
//! Every OS call (PowerShell, `wsl.exe`, Windows Registry, Service Control Manager,
//! named-pipe HTTP `/_ping`) sits behind a trait with a cross-OS fake so every test runs on
//! macOS, Linux, and Windows; real Windows implementations are gated with `#[cfg(windows)]`.

#![deny(unsafe_code)]

pub mod bindings;
pub mod cred_session;
pub mod dockerguide;
pub mod elevated;
pub mod engine_local;
pub mod facts;
pub mod guides;
pub mod probe;
pub mod proc_util;
pub mod runner;
pub mod setupresume;
pub mod setupsteps;
pub mod time_util;
pub mod wsl_engine;

pub use bindings::{
    CheckRuntimeResult, ConfigJournalStore, EngineStatusFn, FileExistsFn, FirmwareRestart,
    HostCheckResult, JournalStore, MemoryJournalStore, SetupStepResult, WinSetupService,
};
pub use cashpilot_desktop_app::engine_state;
pub use cred_session::{
    MasterKeySessionView, WIN32_ERROR_NO_SUCH_LOGON_SESSION, WIN32_ERROR_NOT_FOUND,
    resolve_master_key_for_session,
};
pub use dockerguide::{
    ACTION_ELEVATED, ACTION_FIRMWARE, ACTION_NONE, ACTION_RUN, ACTION_SHOW_DOCKER,
    ACTION_START_DOCKER, ACTION_URL, ACTION_WINDOWS_UPDATE, DOCKER_DOWNLOAD_URL,
    MIN_WINDOWS10_BUILD, MIN_WINDOWS11_BUILD, OP_DOCKER_INSTALL, OP_DOCKER_USERS,
    OP_HYPERVISOR_LAUNCH, OP_LANMAN_SERVER, OP_LINUX_ENGINE, OP_WSL_INSTALL, OP_WSL_UPDATE,
    STEP_BLOCKED, STEP_DONE, STEP_NEEDS_YOU, STEP_NOTE, STEP_UNKNOWN, Step, StepAction,
    VIRTUALIZATION_HELP_URL, desktop_reason, docker_setup_task, docker_steps,
    hypervisor_off_at_boot, local_linux_engine,
};
pub use elevated::{
    CommandError, EXIT_CANCELLED, EXIT_REBOOT_INITIATED, EXIT_REBOOT_REQUIRED, EXIT_TIMEOUT,
    ElevatedResult, MAX_COMMAND_LINE, USER_SID_VARIABLE, elevated_args, elevated_launcher,
    elevated_outcome, elevated_script, encode_command, is_valid_sid, windows_powershell_in,
};
#[cfg(windows)]
pub use engine_local::ping_named_pipe;
pub use engine_local::{
    DOCKER_DESKTOP_PIPES, DOCKER_DESKTOP_WINDOWS_PIPE, PingHttpResponse, PipeConnectError,
    PipePingResult, docker_desktop_engine_reason, docker_desktop_engine_reason_by,
    http_ping_stream, local_docker_desktop, parse_ping_http_response, ping_with_connect,
    probe_docker_desktop_pipes,
};
pub use engine_state::{
    DockerEvidence, EndpointState, HINT_NO, HINT_YES, HostHints, REASON_ACCESS_DENIED,
    REASON_FIRST_START, REASON_NOT_INSTALLED, REASON_NOT_RUNNING, REASON_RUNNING,
    REASON_UNREACHABLE, REASON_VIRTUALIZATION_OFF, REASON_WINDOWS_CONTAINERS, REASON_WSL_MISSING,
    REASON_WSL_OUTDATED, access_denied_message, classify, not_installed,
};
pub use facts::{
    BACKEND_HYPERV, BACKEND_UNKNOWN, BACKEND_WSL, CPU_SCRIPT, CimFacts, FEATURE_SCRIPT, HOST_ARM,
    HOST_HOME_EDITION, HOST_NOT_WINDOWS, HOST_UNKNOWN_ARCH, HOST_UNKNOWN_BUILD,
    HOST_UNKNOWN_EDITION, HOST_WINDOWS10, HostFacts, HostVerdict, MIN_WSL_VERSION, Tri,
    WINDOWS11_BUILD, WSL_MISSING, WSL_OUTDATED, WSL_READY, WSL_UNKNOWN, apply_processor_facts,
    arch_name, docker_backend, feature_state, hyper_v_edition, machine_arch, other_hypervisors,
    parse_cim, parse_wsl_version, restart_pending, secure_vm_host, settings_file_found,
    start_type_name, version_less, virtual_machine, virtualization_on, wsl_state,
};
pub use guides::{
    InstallGuide, ManagedRuntimePlan, current_goos, install_guides, install_guides_for_os,
    managed_runtime_roadmap,
};
pub use probe::{
    FactPatch, FakeHostProbes, HOST_FACTS_TTL, HostFactsCache, HostProbes, PROBE_NAMES,
    PROBE_TIMEOUT, PipePingFn, ProbeError, ProbeSlots, UnsupportedHostProbes, snapshot,
    system_host_probes, time_left,
};
pub use proc_util::{BoundedExecError, run_command_bounded};
pub use runner::{
    ERR_DOCKER_CLI_MISSING, ERR_WINDOWS_ONLY, FakeSetupRunner, FakeSetupRunnerState, RunOutcome,
    SetupRunner, UnsupportedSetupRunner, system_setup_runner,
};
pub use setupresume::{
    FINISH_RESTART, FINISH_SIGNOUT, FLAG, FLOW_DOCKER, FakeRunOnceState, FakeRunOnceStore,
    MAX_COMMAND, NoopRunOnceStore, RESTARTED_NO, RESTARTED_UNKNOWN, RESTARTED_YES, RUN_ONCE_KEY,
    RunOnceStore, SetupJournal, SetupResumeView, VALUE_NAME, command, decide, has_flag, next,
    restarted, system_run_once_store,
};
pub use setupsteps::{
    CODE_ACCESS_DISABLED_BY_POLICY, CODE_BAD_SID, CODE_GROUP_MISSING, CODE_LAUNCH_AUTO,
    CODE_NOT_ADDED, CODE_POLICY, CODE_SERVICE, CODE_TOOL_MISSING, CODE_WINGET_GONE,
    HR_ACCESS_DISABLED_BY_POLICY, HR_MEMBER_IN_ALIAS, OUTCOME_CANCELLED, OUTCOME_DONE,
    OUTCOME_FAILED, OUTCOME_FALLBACK, OUTCOME_NOTE, OUTCOME_POLICY, OUTCOME_RESTART,
    OUTCOME_SIGN_OUT, OUTCOME_TIMEOUT, Outcome, RETRY_WEB_DOWNLOAD, WINGET_REBOOT_FOR_INSTALL,
    WINGET_REBOOT_INITIATED, WINGET_REBOOT_TO_FINISH, WSL_DOWNLOAD_CODES, docker_install_script,
    restart_codes, setup_elevated, setup_outcome, setup_script, setup_step_for, setup_timeout,
    tool_limit,
};
pub use time_util::normalize_boot_time;
pub use wsl_engine::{
    FakeWslEngineProbe, KEY_WSL_NO_ENGINE_PREFLIGHT, PROBLEM_WSL_ENGINE, WSL_ENGINE_SCRIPT,
    WslDiscoveryResult, WslDistro, WslDistroEngineInfo, WslDockerEngine, WslEngineProbe,
    discover_wsl_docker_engine, parse_wsl_engine_output, parse_wsl_list_verbose,
    wsl_no_engine_preflight,
};

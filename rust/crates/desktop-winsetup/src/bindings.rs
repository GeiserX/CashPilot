//! Desktop bindings for Windows host setup (R22–R34) plus CARRIED F WSL2 engine offer
//! and preflight line.
//!
//! Ported from Go:
//! - `app.go:1751-1764, 2488-2490` (R22, R23, R24)
//! - `host_check.go:20-105` (R22, R25)
//! - `docker_setup.go:29-211` (R26, R27, R28)
//! - `docker_guide.go:31-199` (R29–R34)

use crate::dockerguide::{
    OP_DOCKER_INSTALL, OP_LINUX_ENGINE, STEP_NEEDS_YOU, Step, docker_setup_task, docker_steps,
    local_linux_engine,
};
use crate::elevated::{CommandError, ElevatedResult};
use crate::engine_local::local_docker_desktop;
use crate::facts::{HostFacts, Tri};
use crate::guides::{
    InstallGuide, ManagedRuntimePlan, install_guides_for_os, managed_runtime_roadmap,
};
use crate::probe::{HostFactsCache, PROBE_TIMEOUT, snapshot, system_host_probes};
use crate::runner::{
    ERR_DOCKER_CLI_MISSING, ERR_WINDOWS_ONLY, RunOutcome, SetupRunner, system_setup_runner,
};
use crate::setupresume::{
    FINISH_RESTART, FINISH_SIGNOUT, FLOW_DOCKER, RunOnceStore, SetupJournal, SetupResumeView,
    decide, next, system_run_once_store,
};
use crate::setupsteps::{
    OUTCOME_FAILED, OUTCOME_FALLBACK, OUTCOME_RESTART, OUTCOME_SIGN_OUT, Outcome, setup_elevated,
    setup_outcome, setup_script, setup_step_for, setup_timeout,
};
use crate::wsl_engine::{PROBLEM_WSL_ENGINE, WslDockerEngine, wsl_no_engine_preflight};
use cashpilot_desktop_app::engine_state::{HostHints, ThisPc};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::{Notification, RuntimeStatus, STAND_IN_REASON, runtime_notification};
use cashpilot_desktop_runtime::config::{load_config, update_config};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Persistence seam for `SetupJournal` (stored in `config.json` under `setupJournal`
/// in production via [`ConfigJournalStore`], or in-memory in tests).
pub trait JournalStore: Send + Sync {
    fn get(&self) -> Option<SetupJournal>;
    fn set(&self, journal: Option<SetupJournal>) -> Result<(), String>;
}

/// Production [`JournalStore`] backed by `<app_dir>/config.json` (`setupJournal`,
/// Go `internal/config/config.go:159`, M6).
#[derive(Debug, Clone)]
pub struct ConfigJournalStore {
    app_dir: PathBuf,
}

impl ConfigJournalStore {
    pub fn new(app_dir: impl AsRef<Path>) -> Self {
        Self {
            app_dir: app_dir.as_ref().to_path_buf(),
        }
    }

    pub fn app_dir(&self) -> &Path {
        &self.app_dir
    }
}

impl JournalStore for ConfigJournalStore {
    fn get(&self) -> Option<SetupJournal> {
        load_config(&self.app_dir)
            .ok()
            .and_then(|(cfg, _)| cfg.setup_journal)
    }

    fn set(&self, journal: Option<SetupJournal>) -> Result<(), String> {
        update_config(
            &self.app_dir,
            &|file| {
                file.lock()
                    .map(|()| true)
                    .map_err(|e| format!("failed to lock config.json.lock: {e}"))
            },
            |cfg, _existed| {
                if cfg.setup_journal == journal {
                    return false;
                }
                cfg.setup_journal = journal;
                true
            },
        )?;
        Ok(())
    }
}

/// In-memory [`JournalStore`] for tests only. Production builds the service with
/// [`WinSetupService::for_app_dir`], which persists the journal in `config.json`.
#[derive(Debug, Default)]
pub struct MemoryJournalStore {
    inner: Mutex<(Option<SetupJournal>, Option<String>)>,
}

impl MemoryJournalStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_journal(journal: SetupJournal) -> Self {
        Self {
            inner: Mutex::new((Some(journal), None)),
        }
    }

    pub fn set_write_error(&self, err: Option<String>) {
        self.inner.lock().unwrap().1 = err;
    }
}

impl JournalStore for MemoryJournalStore {
    fn get(&self) -> Option<SetupJournal> {
        self.inner.lock().unwrap().0.clone()
    }

    fn set(&self, journal: Option<SetupJournal>) -> Result<(), String> {
        let mut guard = self.inner.lock().unwrap();
        if let Some(err) = guard.1.clone() {
            return Err(err);
        }
        guard.0 = journal;
        Ok(())
    }
}

/// Result returned by `HostCheck` (R25, Go `HostCheckResult`, `host_check.go:20-29`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCheckResult {
    pub facts: HostFacts,
    pub runtime: RuntimeStatus,
    /// `None` (JSON `null`) outside Windows, matching Go's nil `[]winvm.Step`
    /// (`dockerguide.go:107-109`, m2).
    pub steps: Option<Vec<Step>>,
    pub runtime_notice: Option<Notification>,
    pub setup_finished: bool,
    /// CARRIED F (C1): Docker Engine found inside a WSL2 distribution, offered
    /// separately without setting `runtime.available = true` while unreachable.
    /// JSON `wslEngine`, the same key [`CheckRuntimeResult`] uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl_engine: Option<WslDockerEngine>,
    /// CARRIED F (M4): localized preflight line when no engine answers on Windows.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wsl_preflight: String,
}

/// JSON the `CheckRuntime` binding returns: Go's `runtime.Status` fields unchanged
/// (`internal/runtime/runtime.go:68-95`), plus `wslEngine` when the last host reading
/// found a Docker Engine in a WSL2 distribution (CARRIED F). With no offer the JSON
/// is byte-identical to Go's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckRuntimeResult {
    #[serde(flatten)]
    pub status: RuntimeStatus,
    #[serde(rename = "wslEngine", default, skip_serializing_if = "Option::is_none")]
    pub wsl_engine: Option<WslDockerEngine>,
}

/// Result returned by `RunSetupStep` (R26, Go `SetupStepResult`, `docker_setup.go:30-44`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStepResult {
    pub step: String,
    pub op: String,
    pub state: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub retry: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    pub reopens: bool,
}

/// Result returned by `RestartToFirmware` (R32, Go `FirmwareRestart`,
/// `docker_guide.go:56-62`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareRestart {
    pub started: bool,
    pub reopens: bool,
}

/// The last reading of this computer (Go `hostCache` and `dockerSteps`, `host_check.go`).
struct KnownPc {
    goos: String,
    docker_host: String,
    facts: Arc<HostFactsCache>,
}

impl ThisPc for KnownPc {
    fn hints(&self) -> HostHints {
        // Nothing to read elsewhere (Go `wireHostFacts`).
        if self.goos != "windows" {
            return HostHints::default();
        }
        self.facts.hints()
    }

    fn setup_task(&self, status: &RuntimeStatus, locale: &str) -> String {
        let steps = docker_steps(
            &self.facts.cached(),
            &status.reason,
            local_docker_desktop(&self.docker_host, &status.context),
            status.native_available,
            locale,
        );
        if self.goos == "windows" && steps.is_empty() && status.available {
            return i18n::t(locale, "go.app.setup.checking", &[]);
        }
        docker_setup_task(&steps)
    }
}

/// Provider of current runtime status (Docker + native availability) for `WinSetupService`.
pub type EngineStatusFn = Arc<dyn Fn() -> RuntimeStatus + Send + Sync>;

/// File-existence predicate for `SetupResume` (`exeMoved` detection).
pub type FileExistsFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Unified service implementing Desktop rows R22–R34 and CARRIED F.
pub struct WinSetupService {
    goos: String,
    locale: Mutex<String>,
    docker_host_env: Mutex<String>,
    current_exe: Mutex<String>,
    /// The data folder chosen for this process, which a RunOnce start must reopen.
    data_dir: Option<PathBuf>,
    host_cache: Arc<HostFactsCache>,
    engine_status: EngineStatusFn,
    runner: Arc<dyn SetupRunner>,
    run_once: Arc<dyn RunOnceStore>,
    journal: Arc<dyn JournalStore>,
    file_exists: FileExistsFn,
    resume_setup: AtomicBool,
    journal_mu: Mutex<()>,
    setup_mu: Mutex<()>,
}

impl WinSetupService {
    pub fn new(
        goos: impl Into<String>,
        locale: impl Into<String>,
        host_cache: Arc<HostFactsCache>,
        engine_status: EngineStatusFn,
        runner: Arc<dyn SetupRunner>,
        run_once: Arc<dyn RunOnceStore>,
        journal: Arc<dyn JournalStore>,
    ) -> Self {
        Self {
            goos: goos.into(),
            locale: Mutex::new(locale.into()),
            docker_host_env: Mutex::new(String::new()),
            current_exe: Mutex::new(String::new()),
            data_dir: None,
            host_cache,
            engine_status,
            runner,
            run_once,
            journal,
            file_exists: Arc::new(|p| std::fs::metadata(p).is_ok()),
            resume_setup: AtomicBool::new(false),
            journal_mu: Mutex::new(()),
            setup_mu: Mutex::new(()),
        }
    }

    /// The service the desktop app runs: this OS's host probes (one long-lived
    /// set, so the one-in-flight rule holds across readings) behind the host-facts
    /// cache, the system setup runner and RunOnce store, and the journal persisted
    /// in `<app_dir>/config.json` under `setupJournal` (Go `config.go:159, 209-224`,
    /// M6). `DOCKER_HOST` and the executable path are read from this process.
    pub fn for_app_dir(
        app_dir: impl AsRef<Path>,
        locale: impl Into<String>,
        engine_status: EngineStatusFn,
    ) -> Self {
        let goos = crate::guides::current_goos();
        let probes = system_host_probes();
        let cache = Arc::new(HostFactsCache::new(Arc::new(move || {
            snapshot(Arc::clone(&probes), goos, PROBE_TIMEOUT)
        })));
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self::new(
            goos,
            locale,
            cache,
            engine_status,
            Arc::from(system_setup_runner()),
            Arc::from(system_run_once_store()),
            Arc::new(ConfigJournalStore::new(app_dir)),
        )
        .with_current_exe(exe)
        .with_docker_host_env(std::env::var("DOCKER_HOST").unwrap_or_default())
    }

    pub fn with_docker_host_env(self, docker_host: impl Into<String>) -> Self {
        *self.docker_host_env.lock().unwrap() = docker_host.into();
        self
    }

    pub fn with_current_exe(self, exe: impl Into<String>) -> Self {
        *self.current_exe.lock().unwrap() = exe.into();
        self
    }

    /// The data folder this process was told to use (`--data-dir` or its environment),
    /// or `None` for the default one. RunOnce passes it on.
    pub fn with_data_dir(mut self, data_dir: Option<PathBuf>) -> Self {
        self.data_dir = data_dir;
        self
    }

    pub fn with_file_exists(mut self, f: FileExistsFn) -> Self {
        self.file_exists = f;
        self
    }

    pub fn with_resume_flag(self, flag: bool) -> Self {
        self.resume_setup.store(flag, Ordering::SeqCst);
        self
    }

    pub fn set_resume_flag(&self, flag: bool) {
        self.resume_setup.store(flag, Ordering::SeqCst);
    }

    pub fn set_locale(&self, locale: impl Into<String>) {
        *self.locale.lock().unwrap() = locale.into();
    }

    fn locale(&self) -> String {
        self.locale.lock().unwrap().clone()
    }

    /// What the state of the app takes from here: the reasons why Docker does not run, and the
    /// next step of its setup.
    pub fn this_pc(&self) -> Arc<dyn ThisPc> {
        Arc::new(KnownPc {
            goos: self.goos.clone(),
            docker_host: self.docker_host_env.lock().unwrap().clone(),
            facts: Arc::clone(&self.host_cache),
        })
    }

    /// `told` runs after each reading of this computer in the background, so that the window can
    /// read its state again (Go `runtime:host-checked`).
    pub fn on_host_read(mut self, told: Arc<dyn Fn() + Send + Sync>) -> Self {
        if let Some(cache) = Arc::get_mut(&mut self.host_cache) {
            cache.set_updated_callback(told);
        }
        self
    }

    fn local_engine(&self, status: &RuntimeStatus) -> bool {
        let host = self.docker_host_env.lock().unwrap().clone();
        local_docker_desktop(&host, &status.context)
    }

    /// Append the CARRIED F localized preflight line when on Windows no runtime
    /// answered and a completed host reading proved that no WSL2 distribution runs a
    /// Docker Engine (M4). Before the first reading, or when the WSL probe or its
    /// engine scan did not finish, "no engine" is not known, so no line appears (Go
    /// keeps the host reading and the cache-only status apart, `host_check.go:35-58,
    /// 90-105`). Works on top of the real non-empty message `classify()` produces.
    fn append_wsl_preflight_if_needed(
        &self,
        status: &mut RuntimeStatus,
        facts: &HostFacts,
        locale: &str,
    ) -> String {
        let scan_known = facts.supported
            && facts.os == "windows"
            && !facts.problems.contains_key("wsl")
            && !facts.problems.contains_key(PROBLEM_WSL_ENGINE);
        if self.goos != "windows"
            || status.available
            || !scan_known
            || facts.wsl_docker_engine.is_some()
        {
            return String::new();
        }
        let line = wsl_no_engine_preflight(locale);
        if !line.is_empty() && !status.message.contains(&line) {
            if !status.message.is_empty() {
                status.message.push(' ');
            }
            status.message.push_str(&line);
        }
        line
    }

    fn runtime_status(&self) -> RuntimeStatus {
        let locale = self.locale();
        let mut status = (self.engine_status)();
        let facts = self.host_cache.cached();
        status.setup_task = self.this_pc().setup_task(&status, &locale);
        self.append_wsl_preflight_if_needed(&mut status, &facts, &locale);
        status
    }

    /// R22: `CheckRuntime` — strictly cache-only runtime status (Go `app.go:1751-1760`,
    /// `host_check.go:90-105`, C1).
    ///
    /// Never runs `wsl.exe` or host probes synchronously, and never sets
    /// `available = true` for an unreachable WSL2 engine.
    pub fn check_runtime(&self) -> RuntimeStatus {
        self.runtime_status()
    }

    /// The `CheckRuntime` binding's JSON: [`Self::check_runtime`] plus the cached
    /// WSL2 engine offer as `wslEngine` (CARRIED F, C1). Cache-only.
    pub fn check_runtime_binding(&self) -> CheckRuntimeResult {
        CheckRuntimeResult {
            status: self.runtime_status(),
            wsl_engine: self.host_cache.cached().wsl_docker_engine,
        }
    }

    /// CARRIED F (C1): return the cached WSL2 Docker Engine offer discovered by
    /// the last host probe, if any. Cache-only (never spawns `wsl.exe`).
    pub fn wsl_engine_offer(&self) -> Option<WslDockerEngine> {
        self.host_cache.cached().wsl_docker_engine
    }

    /// R23: `GetRuntimeGuides` (Go `app.go:1762-1764`).
    pub fn get_runtime_guides(&self) -> Vec<InstallGuide> {
        install_guides_for_os(&self.goos, &self.locale())
    }

    /// R24: `ManagedRuntimePlan` (Go `app.go:2488-2490`).
    pub fn managed_runtime_plan(&self) -> ManagedRuntimePlan {
        managed_runtime_roadmap()
    }

    /// Refuses a change of this PC while Docker's state comes from a stand-in: nothing
    /// could tell whether the change worked, or whether it was needed.
    fn refuse_stand_in(&self) -> Result<(), String> {
        if (self.engine_status)().reason == STAND_IN_REASON {
            return Err(i18n::t(&self.locale(), "notReady.dockerSteps", &[]));
        }
        Ok(())
    }

    /// R25: `HostCheck` — reads the PC afresh (including bounded WSL2 discovery),
    /// derives steps, ends setup if local Docker Desktop is running Linux containers
    /// (Go `host_check.go:35-58`).
    pub fn host_check(&self) -> HostCheckResult {
        let locale = self.locale();
        let facts = self.host_cache.refresh();
        let mut status = (self.engine_status)();
        let local = self.local_engine(&status);
        let steps_vec = docker_steps(
            &facts,
            &status.reason,
            local,
            status.native_available,
            &locale,
        );
        status.setup_task = docker_setup_task(&steps_vec);
        let wsl_preflight = self.append_wsl_preflight_if_needed(&mut status, &facts, &locale);
        // A stand-in for Docker cannot tell that the setup is over.
        let mut finished =
            status.reason != STAND_IN_REASON && local_linux_engine(&facts, &status.reason, local);
        if finished && self.end_setup().is_err() {
            finished = false;
        }
        let notice = runtime_notification(&locale, &status);
        // m2: serialize `steps` as `null` outside Windows (Go returns nil slice).
        let steps = if facts.supported && facts.os == "windows" {
            Some(steps_vec)
        } else {
            None
        };
        let wsl_engine = facts.wsl_docker_engine.clone();
        HostCheckResult {
            facts,
            runtime: status,
            steps,
            runtime_notice: notice,
            setup_finished: finished,
            wsl_engine,
            wsl_preflight,
        }
    }

    /// R26: `RunSetupStep` — re-reads the PC, verifies the step still asks for `op`,
    /// runs it once at a time, classifies outcome, and writes journal + RunOnce when
    /// a restart or sign-out is needed (Go `docker_setup.go:71-126`).
    pub fn run_setup_step(&self, op: &str, web_download: bool) -> Result<SetupStepResult, String> {
        self.refuse_stand_in()?;
        let locale = self.locale();
        let Some(step_id) = setup_step_for(op) else {
            return Err(format!("{op:?} is not a change the checklist makes"));
        };
        let Ok(_guard) = self.setup_mu.try_lock() else {
            return Err(i18n::t(&locale, "go.app.setup.busy", &[]));
        };

        let mut result = SetupStepResult {
            step: step_id.to_owned(),
            op: op.to_owned(),
            ..SetupStepResult::default()
        };

        // The machine is the truth: the row must still ask for this change.
        let facts = self.host_cache.refresh();
        let status = self.runtime_status();
        let local = self.local_engine(&status);
        let steps = docker_steps(
            &facts,
            &status.reason,
            local,
            status.native_available,
            &locale,
        );
        let row = steps.into_iter().find(|s| s.id == step_id);
        let Some(row) = row else {
            result.state = OUTCOME_FAILED.to_owned();
            result.text = i18n::t(&locale, "go.app.setup.stale", &[]);
            return Ok(result);
        };
        if row.state != STEP_NEEDS_YOU || row.action.op != op {
            result.state = OUTCOME_FAILED.to_owned();
            result.text = i18n::t(&locale, "go.app.setup.stale", &[]);
            return Ok(result);
        }

        let timeout = setup_timeout(op);
        let run_out = self.run_setup_change(op, web_download, timeout);
        let (res, err_opt) = match &run_out.result {
            Ok(r) => (*r, None),
            Err(e) => (ElevatedResult::default(), Some(e)),
        };
        let mut out = setup_outcome(op, res, err_opt, run_out.timed_out, web_download, &locale);
        let is_cli_missing = matches!(
            err_opt,
            Some(CommandError::Other(msg)) if msg == ERR_DOCKER_CLI_MISSING
        );
        if op == OP_LINUX_ENGINE && (out.state == OUTCOME_FAILED || is_cli_missing) {
            out = Outcome {
                state: OUTCOME_FALLBACK.to_owned(),
                code: out.code,
                text: i18n::t(
                    &locale,
                    "go.app.setup.switchFallback",
                    &[("manual", &row.action.manual)],
                ),
                ..Outcome::default()
            };
        }

        result.state = out.state;
        result.text = out.text;
        result.code = out.code;
        result.retry = out.retry;
        result.url = out.url;

        let finish = match result.state.as_str() {
            OUTCOME_RESTART => FINISH_RESTART,
            OUTCOME_SIGN_OUT => FINISH_SIGNOUT,
            _ => "",
        };
        if !finish.is_empty() {
            match self.begin_finish(step_id, finish) {
                Ok(reopens) => result.reopens = reopens,
                Err(_) => {
                    result.text.push(' ');
                    result
                        .text
                        .push_str(&i18n::t(&locale, "go.app.setup.journalFailed", &[]));
                    result.reopens = false;
                }
            }
        }
        Ok(result)
    }

    fn run_setup_change(
        &self,
        op: &str,
        web_download: bool,
        timeout: std::time::Duration,
    ) -> RunOutcome {
        if setup_elevated(op) {
            match setup_script(op, web_download) {
                Ok(script) => self.runner.elevated(&script, timeout),
                Err(e) => RunOutcome::err(CommandError::Other(e)),
            }
        } else if op == OP_DOCKER_INSTALL {
            self.runner.install_docker(timeout)
        } else if op == OP_LINUX_ENGINE {
            self.runner.switch_to_linux(timeout)
        } else {
            RunOutcome::err(CommandError::Other(format!("{op:?} has no runner")))
        }
    }

    /// R27: `RestartNow` — refuses when no setup step waits, re-arms RunOnce,
    /// restarts without `/f` (Go `docker_setup.go:173-181`).
    pub fn restart_now(&self) -> Result<(), String> {
        self.refuse_stand_in()?;
        self.arm_for_finish("")?;
        self.runner.restart()
    }

    /// R28: `SignOutNow` — refuses unless a sign-out step waits, re-arms RunOnce,
    /// signs out without `/f` (Go `docker_setup.go:185-193`).
    pub fn sign_out_now(&self) -> Result<(), String> {
        self.refuse_stand_in()?;
        self.arm_for_finish(FINISH_SIGNOUT)?;
        self.runner.sign_out()
    }

    fn arm_for_finish(&self, finish: &str) -> Result<(), String> {
        let locale = self.locale();
        let _guard = self.journal_mu.lock().unwrap();
        let Some(j) = self.journal.get() else {
            return Err(i18n::t(&locale, "go.app.setup.noRestart", &[]));
        };
        if finish == FINISH_SIGNOUT && j.finish != FINISH_SIGNOUT {
            return Err(i18n::t(&locale, "go.app.setup.noSignOut", &[]));
        }
        let _ = self.arm_run_once();
        Ok(())
    }

    /// Point RunOnce at this app, on the data folder it serves.
    fn arm_run_once(&self) -> Result<(), String> {
        let exe = self.current_exe.lock().unwrap().clone();
        self.run_once.arm(&exe, self.data_dir.as_deref())
    }

    /// R29: `StartDockerDesktop` (Go `docker_guide.go:31-36`), using the user's
    /// current locale for error messages (m3).
    pub fn start_docker_desktop(&self) -> Result<(), String> {
        self.refuse_stand_in()?;
        let locale = self.locale();
        self.runner.launch_docker_desktop(&locale)
    }

    /// R30: `DockerDesktopEngineReady` (Go `docker_guide.go:39-44`).
    pub fn docker_desktop_engine_ready(&self) -> bool {
        self.runner.docker_desktop_engine_ready()
    }

    /// R31: `OpenWindowsUpdate` (Go `docker_guide.go:47-52`).
    pub fn open_windows_update(&self) -> Result<(), String> {
        self.runner.open_windows_update()
    }

    /// R32: `RestartToFirmware` (Go `docker_guide.go:70-86`).
    pub fn restart_to_firmware(&self, step: &str) -> Result<FirmwareRestart, String> {
        self.refuse_stand_in()?;
        if !self.runner.firmware_restart_supported() {
            return Err(ERR_WINDOWS_ONLY.to_owned());
        }
        let reopens = self.begin_restart(step)?;
        if self.runner.restart_into_firmware().is_err() {
            return Ok(FirmwareRestart {
                started: false,
                reopens,
            });
        }
        Ok(FirmwareRestart {
            started: true,
            reopens,
        })
    }

    pub fn begin_restart(&self, step: &str) -> Result<bool, String> {
        self.begin_finish(step, FINISH_RESTART)
    }

    pub fn begin_finish(&self, step: &str, finish: &str) -> Result<bool, String> {
        let step = step.trim();
        if step.is_empty() || step.len() > 16 {
            return Err(format!("{step:?} is not a checklist step"));
        }
        let locale = self.locale();
        let exe = self.current_exe.lock().unwrap().clone();
        let mut boot = self.host_cache.cached().last_boot;
        if boot.is_empty() {
            boot = self.host_cache.refresh().last_boot;
        }
        let _guard = self.journal_mu.lock().unwrap();
        let prev = self.journal.get();
        let mut j = next(prev.as_ref(), FLOW_DOCKER, step, &boot, &exe);
        if finish == FINISH_SIGNOUT {
            j.finish = FINISH_SIGNOUT.to_owned();
        }
        if let Err(err) = self.journal.set(Some(j)) {
            return Err(format!(
                "{}: {err}",
                i18n::t(&locale, "go.app.setup.saveBeforeRestart", &[])
            ));
        }
        // The launch that asked for the checklist belongs to the setup before this one.
        self.resume_setup.store(false, Ordering::SeqCst);
        if self.arm_run_once().is_err() {
            return Ok(false);
        }
        Ok(self.runner.firmware_restart_supported())
    }

    /// R33: `SetupResume` (Go `docker_guide.go:135-164`).
    pub fn setup_resume(&self) -> SetupResumeView {
        let mut facts = HostFacts::default();
        if self.journal.get().is_some() {
            facts = self.host_cache.cached();
            if facts.last_boot.is_empty() {
                facts = self.host_cache.refresh();
            }
        }
        let _guard = self.journal_mu.lock().unwrap();
        let j = self.journal.get();
        let exists_fn = Arc::clone(&self.file_exists);
        let view = decide(
            j.as_ref(),
            &facts.last_boot,
            self.resume_setup.load(Ordering::SeqCst),
            facts.docker_users_token == Tri::Yes,
            Some(move |p: &str| exists_fn(p)),
        );
        if j.is_some() {
            if view.rearm {
                let _ = self.arm_run_once();
            } else {
                let _ = self.run_once.disarm();
            }
        }
        view
    }

    /// The persisted journal, read from the store (`config.json` in production).
    pub fn setup_journal(&self) -> Option<SetupJournal> {
        self.journal.get()
    }

    /// R34: `CancelSetup` (Go `docker_guide.go:168-199`).
    pub fn cancel_setup(&self) -> Result<(), String> {
        self.end_setup()
    }

    fn end_setup(&self) -> Result<(), String> {
        let locale = self.locale();
        let _guard = self.journal_mu.lock().unwrap();
        if self.journal.get().is_none() {
            self.resume_setup.store(false, Ordering::SeqCst);
            return Ok(());
        }
        if let Err(err) = self.run_once.disarm() {
            return Err(format!(
                "{}: {err}",
                i18n::t(
                    &locale,
                    "go.app.setup.disarmFailed",
                    &[("value", "RunOnce")]
                )
            ));
        }
        self.journal.set(None)?;
        self.resume_setup.store(false, Ordering::SeqCst);
        Ok(())
    }
}

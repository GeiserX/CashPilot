//! Desktop bindings for Windows host setup (R22–R34) plus CARRIED F WSL2 engine discovery.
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
use crate::engine_state::REASON_RUNNING;
use crate::facts::{HostFacts, Tri};
use crate::guides::{
    InstallGuide, ManagedRuntimePlan, install_guides_for_os, managed_runtime_roadmap,
};
use crate::probe::HostFactsCache;
use crate::runner::{ERR_DOCKER_CLI_MISSING, ERR_WINDOWS_ONLY, RunOutcome, SetupRunner};
use crate::setupresume::{
    FINISH_RESTART, FINISH_SIGNOUT, FLOW_DOCKER, RunOnceStore, SetupJournal, SetupResumeView,
    decide, next,
};
use crate::setupsteps::{
    OUTCOME_FAILED, OUTCOME_FALLBACK, OUTCOME_RESTART, OUTCOME_SIGN_OUT, Outcome, setup_elevated,
    setup_outcome, setup_script, setup_step_for, setup_timeout,
};
use crate::wsl_engine::{WslDiscoveryResult, WslEngineProbe, discover_wsl_docker_engine};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::{Notification, RuntimeStatus, runtime_notification};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Persistence seam for `SetupJournal` (stored in `config.json` in production,
/// or in-memory in tests).
pub trait JournalStore: Send + Sync {
    fn get(&self) -> Option<SetupJournal>;
    fn set(&self, journal: Option<SetupJournal>) -> Result<(), String>;
}

/// In-memory [`JournalStore`] for tests.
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCheckResult {
    pub facts: HostFacts,
    pub runtime: RuntimeStatus,
    pub steps: Vec<Step>,
    pub runtime_notice: Option<Notification>,
    pub setup_finished: bool,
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
    host_cache: Arc<HostFactsCache>,
    engine_status: EngineStatusFn,
    runner: Arc<dyn SetupRunner>,
    run_once: Arc<dyn RunOnceStore>,
    journal: Arc<dyn JournalStore>,
    wsl_probe: Option<Arc<dyn WslEngineProbe>>,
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
            host_cache,
            engine_status,
            runner,
            run_once,
            journal,
            wsl_probe: None,
            file_exists: Arc::new(|p| std::fs::metadata(p).is_ok()),
            resume_setup: AtomicBool::new(false),
            journal_mu: Mutex::new(()),
            setup_mu: Mutex::new(()),
        }
    }

    pub fn with_docker_host_env(self, docker_host: impl Into<String>) -> Self {
        *self.docker_host_env.lock().unwrap() = docker_host.into();
        self
    }

    pub fn with_current_exe(self, exe: impl Into<String>) -> Self {
        *self.current_exe.lock().unwrap() = exe.into();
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

    pub fn with_wsl_probe(mut self, probe: Arc<dyn WslEngineProbe>) -> Self {
        self.wsl_probe = Some(probe);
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

    fn local_engine(&self, status: &RuntimeStatus) -> bool {
        let host = self.docker_host_env.lock().unwrap().clone();
        local_docker_desktop(&host, &status.context)
    }

    fn runtime_status(&self) -> RuntimeStatus {
        let locale = self.locale();
        let mut status = (self.engine_status)();
        let facts = self.host_cache.cached();
        let local = self.local_engine(&status);
        let steps = docker_steps(&facts, &status.reason, local, &locale);
        status.setup_task = docker_setup_task(&steps);
        if self.goos == "windows" && steps.is_empty() && status.available {
            status.setup_task = i18n::t(&locale, "go.app.setup.checking", &[]);
        }
        status
    }

    /// R22: `CheckRuntime` — cache-only runtime status (Go `app.go:1751-1760`,
    /// `host_check.go:90-105`).
    ///
    /// When a CARRIED F [`WslEngineProbe`] is wired and Docker Desktop is not
    /// available, discovers a running Linux Docker Engine inside a WSL2 distro
    /// and offers it as the runtime; when none answers, appends the CARRIED F
    /// preflight line if `status.message` is empty.
    pub fn check_runtime(&self) -> RuntimeStatus {
        let mut status = self.runtime_status();
        if !status.available
            && let Some(ref wsl) = self.wsl_probe
        {
            let disc = discover_wsl_docker_engine(wsl.as_ref());
            if let Some(engine) = disc.engine {
                status.available = true;
                status.kind = "wsl2-docker".to_owned();
                status.reason = REASON_RUNNING.to_owned();
                status.version = engine.version;
                status.context = format!("wsl:{}", engine.distro);
                status.message = if engine.gpu_available {
                    format!(
                        "Connected to Docker Engine in WSL2 distro {} (GPU available).",
                        engine.distro
                    )
                } else {
                    format!(
                        "Connected to Docker Engine in WSL2 distro {}.",
                        engine.distro
                    )
                };
            } else if !disc.preflight_message.is_empty() && status.message.is_empty() {
                status.message = disc.preflight_message;
            }
        }
        status
    }

    /// CARRIED F: explicit WSL2 Docker Engine discovery returning full distro list,
    /// discovered engine (with GPU flag), and preflight message when none answers.
    pub fn discover_wsl_engine(&self) -> Option<WslDiscoveryResult> {
        self.wsl_probe
            .as_ref()
            .map(|probe| discover_wsl_docker_engine(probe.as_ref()))
    }

    /// R23: `GetRuntimeGuides` (Go `app.go:1762-1764`).
    pub fn get_runtime_guides(&self) -> Vec<InstallGuide> {
        install_guides_for_os(&self.goos, &self.locale())
    }

    /// R24: `ManagedRuntimePlan` (Go `app.go:2488-2490`).
    pub fn managed_runtime_plan(&self) -> ManagedRuntimePlan {
        managed_runtime_roadmap()
    }

    /// R25: `HostCheck` — reads the PC afresh, derives steps, ends setup if local
    /// Docker Desktop is running Linux containers (Go `host_check.go:35-58`).
    pub fn host_check(&self) -> HostCheckResult {
        let locale = self.locale();
        let facts = self.host_cache.refresh();
        let mut status = (self.engine_status)();
        let local = self.local_engine(&status);
        let steps = docker_steps(&facts, &status.reason, local, &locale);
        status.setup_task = docker_setup_task(&steps);
        let mut finished = local_linux_engine(&facts, &status.reason, local);
        if finished && self.end_setup().is_err() {
            finished = false;
        }
        let notice = runtime_notification(&status, &locale);
        HostCheckResult {
            facts,
            runtime: status,
            steps,
            runtime_notice: notice,
            setup_finished: finished,
        }
    }

    /// R26: `RunSetupStep` — re-reads the PC, verifies the step still asks for `op`,
    /// runs it once at a time, classifies outcome, and writes journal + RunOnce when
    /// a restart or sign-out is needed (Go `docker_setup.go:71-126`).
    pub fn run_setup_step(&self, op: &str, web_download: bool) -> Result<SetupStepResult, String> {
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
        let steps = docker_steps(&facts, &status.reason, local, &locale);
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
        self.arm_for_finish("")?;
        self.runner.restart()
    }

    /// R28: `SignOutNow` — refuses unless a sign-out step waits, re-arms RunOnce,
    /// signs out without `/f` (Go `docker_setup.go:185-193`).
    pub fn sign_out_now(&self) -> Result<(), String> {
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
        let exe = self.current_exe.lock().unwrap().clone();
        let _ = self.run_once.arm(&exe);
        Ok(())
    }

    /// R29: `StartDockerDesktop` (Go `docker_guide.go:31-36`).
    pub fn start_docker_desktop(&self) -> Result<(), String> {
        self.runner.launch_docker_desktop()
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
        if self.run_once.arm(&exe).is_err() {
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
            let exe = self.current_exe.lock().unwrap().clone();
            if view.rearm {
                let _ = self.run_once.arm(&exe);
            } else {
                let _ = self.run_once.disarm();
            }
        }
        view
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

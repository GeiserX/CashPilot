//! App-side macOS Secure VM engine (`internal/macvm/engine.go`), implementing
//! `cashpilot_desktop_app::securevm::SecureVmEngine` for rows R01–R11 on macOS,
//! preserving the [`InstanceId`] + `vnc_endpoint()` multi-instance seam and
//! Go's `MayStillRun` host-restart safeguard on every error path (including busy).

use crate::names::{INSTALL_FILE, MacNames, STATUS_FILE};
use crate::start::VNC_EXACT;
use crate::status::{Install, Status as DaemonStatus};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    PlaceError, Placement, ProgressFn, SecureVmApp, SecureVmCost, SecureVmEngine, SecureVmStatus,
    Tri, guest_layers, lock_reason,
};
use cashpilot_securevm_core::gojson::read_json;
use cashpilot_securevm_core::types::{FENCE_UNPROVEN, NET_ABSENT, Proof, RemoveResult};
use cashpilot_securevm_core::{Ctx, InstanceId};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// `engine.go:24 AppSpec`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AppSpec {
    pub slug: String,
    pub name: String,
    pub refused: String,
    pub has_macos_guest: bool,
    pub on_host: bool,
}

/// `engine.go:40 withdrawnGuests`: earners earlier versions put in the VM
/// that the catalog now refuses.
pub fn is_withdrawn_guest(slug: &str) -> bool {
    slug == "uprock"
}

/// Measured cost of the macOS Tart VM (`engine.go`).
pub fn macos_cost() -> SecureVmCost {
    SecureVmCost {
        memory_gb: 4.0,
        cores: 2.0,
        disk_gb: 50.0,
        download_gb: 14.0,
    }
}

pub type AppsFn = Box<dyn Fn() -> Vec<AppSpec> + Send + Sync>;
pub type OpenVncFn = Box<dyn Fn(&Ctx, &str, &str) -> Result<(), String> + Send + Sync>;
pub type RequestFn = Box<dyn Fn(&Ctx, &str) -> Result<(), String> + Send + Sync>;
pub type StopVmFn = Box<dyn Fn(&Ctx, &str) -> Result<(), String> + Send + Sync>;
pub type GuestMayRunFn = Box<dyn Fn(&Ctx, &str) -> Result<bool, String> + Send + Sync>;
pub type ActionFn = Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> Result<(), String> + Send + Sync>;
pub type VerifyFn = Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> Result<Proof, String> + Send + Sync>;
pub type UndoFn =
    Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) + Send + Sync>;
pub type PlaceFn =
    Box<dyn Fn(&Ctx, &str, Placement, &ProgressFn<'_>) -> Result<(), PlaceError> + Send + Sync>;

struct EngineState {
    busy: String,
    step: String,
    fraction: f64,
    last_err: String,
}

/// App-side macOS Secure VM engine (`internal/macvm/engine.go`).
pub struct MacVmEngine {
    instance_id: InstanceId,
    names: MacNames,
    tart_home: PathBuf,
    app_version: String,
    locale: String,
    apps: AppsFn,
    open_vnc: OpenVncFn,
    send_request: RequestFn,
    stop_vm: Option<StopVmFn>,
    guest_may_run: Option<GuestMayRunFn>,
    on_install: Option<ActionFn>,
    on_verify: Option<VerifyFn>,
    on_undo: Option<UndoFn>,
    on_place: Option<PlaceFn>,
    state: Mutex<EngineState>,
}

impl MacVmEngine {
    pub fn new(
        instance_id: InstanceId,
        names: MacNames,
        tart_home: PathBuf,
        app_version: impl Into<String>,
        apps: AppsFn,
        open_vnc: OpenVncFn,
        send_request: RequestFn,
    ) -> Self {
        Self {
            instance_id,
            names,
            tart_home,
            app_version: app_version.into(),
            locale: "en".into(),
            apps,
            open_vnc,
            send_request,
            stop_vm: None,
            guest_may_run: None,
            on_install: None,
            on_verify: None,
            on_undo: None,
            on_place: None,
            state: Mutex::new(EngineState {
                busy: String::new(),
                step: String::new(),
                fraction: -1.0,
                last_err: String::new(),
            }),
        }
    }

    pub fn with_locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = locale.into();
        self
    }

    pub fn with_stop_vm(mut self, stop_vm: StopVmFn) -> Self {
        self.stop_vm = Some(stop_vm);
        self
    }

    pub fn with_guest_may_run(mut self, probe: GuestMayRunFn) -> Self {
        self.guest_may_run = Some(probe);
        self
    }

    pub fn with_hooks(
        mut self,
        on_install: ActionFn,
        on_verify: VerifyFn,
        on_undo: UndoFn,
        on_place: PlaceFn,
    ) -> Self {
        self.on_install = Some(on_install);
        self.on_verify = Some(on_verify);
        self.on_undo = Some(on_undo);
        self.on_place = Some(on_place);
        self
    }

    /// Expose busy lock for tests verifying concurrent busy placement behavior.
    pub fn set_busy_for_test(&self, action: &str) {
        if let Ok(mut s) = self.state.lock() {
            s.busy = action.to_owned();
        }
    }

    pub fn names(&self) -> &MacNames {
        &self.names
    }

    /// Read and validate the saved `vnc://` endpoint from `self.names.vnc_endpoint()`.
    pub fn read_vnc_url(&self) -> Result<String, String> {
        let path = self.names.vnc_endpoint();
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("could not read VNC endpoint {}: {e}", path.display()))?;
        let url = raw.trim();
        if !VNC_EXACT.is_match(url) {
            return Err(format!("invalid VNC endpoint in {}", path.display()));
        }
        Ok(url.to_owned())
    }

    /// engine.go:717 `guestMayRun`: false ONLY when there is surely no VM
    /// (both `install.json` and `config.json` do not exist) OR the guest probe
    /// explicitly reports `Ok(false)` (not running). Any unreadable state or
    /// missing probe returns `true` (uncertain -> fail closed as `MayStillRun`).
    fn check_guest_may_run(&self, ctx: &Ctx, slug: &str) -> bool {
        let inst_missing = std::fs::metadata(self.names.paths.state.join(INSTALL_FILE))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        let vm_missing = std::fs::metadata(self.names.vm_dir(&self.tart_home).join("config.json"))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if inst_missing && vm_missing {
            return false;
        }
        let check_ctx = ctx.without_cancel().with_timeout(Duration::from_secs(20));
        match &self.guest_may_run {
            Some(probe) => match probe(&check_ctx, slug) {
                Ok(false) => false,
                Ok(true) | Err(_) => true,
            },
            None => true,
        }
    }

    fn begin(&self, action: &str) -> Result<(), String> {
        let mut s = self.state.lock().map_err(|_| "lock poisoned".to_owned())?;
        if !s.busy.is_empty() {
            return Err(i18n::t(
                &self.locale,
                "go.macvm.busy",
                &[("action", &s.busy)],
            ));
        }
        s.busy = action.to_owned();
        s.step.clear();
        s.fraction = -1.0;
        s.last_err.clear();
        Ok(())
    }

    fn finish(&self, err: Option<&str>) {
        if let Ok(mut s) = self.state.lock() {
            s.busy.clear();
            s.step.clear();
            s.fraction = -1.0;
            if let Some(e) = err {
                s.last_err = e.to_owned();
            }
        }
    }

    fn update_step(&self, step: &str, fraction: f64) {
        if let Ok(mut s) = self.state.lock() {
            s.step = step.to_owned();
            s.fraction = fraction;
        }
    }
}

impl SecureVmEngine for MacVmEngine {
    fn instance_id(&self) -> InstanceId {
        self.instance_id.clone()
    }

    /// engine.go:160 `Status`.
    fn status(&self, _ctx: &Ctx) -> SecureVmStatus {
        let mut st = SecureVmStatus {
            platform: "macos".into(),
            available: cfg!(target_os = "macos"),
            network: NET_ABSENT.into(),
            fence: FENCE_UNPROVEN.into(),
            fraction: -1.0,
            cost: macos_cost(),
            ..SecureVmStatus::default()
        };
        if !st.available {
            st.unavailable = i18n::t(&self.locale, "go.securevm.unavailable", &[]);
        }

        if let Ok(s) = self.state.lock() {
            st.busy = s.busy.clone();
            st.step = s.step.clone();
            st.fraction = s.fraction;
            st.last_error = s.last_err.clone();
        }

        let inst_path = self.names.paths.state.join(INSTALL_FILE);
        let inst: Option<Install> = read_json(&inst_path).ok();
        let vm_exists = self
            .names
            .vm_dir(&self.tart_home)
            .join("config.json")
            .exists();

        if let Some(ref inst) = inst {
            st.installed = true;
            if !self.app_version.is_empty() && inst.app != self.app_version {
                st.update_needed = true;
            }
            if !vm_exists {
                st.unfinished = true;
            }
        } else if vm_exists || self.names.paths.state.join(STATUS_FILE).exists() {
            st.leftovers = true;
        }

        if let Ok(ds) = read_json::<DaemonStatus>(&self.names.paths.state.join(STATUS_FILE)) {
            st.network = ds.network;
            st.fence = ds.fence;
            st.reason = ds.reason;
            st.changes = ds.changes;
            st.proved_at = ds.proved_at;
            st.proving = ds.proving;
            st.start_error = ds.start_error;
            st.guest_limit = ds.guest_limit;
            st.free_disk = ds.free_disk;
            st.blocked = ds.blocked;
            st.blocked_since = ds.blocked_since;
        }

        let specs = (self.apps)();
        if !specs.is_empty() {
            let apps = specs
                .into_iter()
                .map(|sp| {
                    let has_guest = sp.has_macos_guest
                        || (!sp.refused.is_empty() && is_withdrawn_guest(&sp.slug));
                    let (can_vm, locked) = lock_reason(&self.locale, &sp.refused, has_guest);
                    let placement = if sp.on_host {
                        Placement::Host
                    } else {
                        Placement::None
                    };
                    let layers = if placement == Placement::Vm {
                        Some(guest_layers())
                    } else {
                        Some(Vec::new())
                    };
                    SecureVmApp {
                        slug: sp.slug,
                        name: sp.name,
                        placement,
                        can_vm,
                        locked,
                        installed: Tri::Unknown,
                        running: Tri::Unknown,
                        signed_in: Tri::Unknown,
                        detail: String::new(),
                        note: String::new(),
                        layers,
                        record: String::new(),
                    }
                })
                .collect();
            st.apps = Some(apps);
        }

        st
    }

    fn install(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<(), String> {
        self.begin("install")?;
        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let res = match &self.on_install {
            Some(f) => f(ctx, &tee),
            None => Err(i18n::t(&self.locale, "go.securevm.unavailable", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }

    fn verify(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<Proof, String> {
        self.begin("verify")?;
        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let res = match &self.on_verify {
            Some(f) => f(ctx, &tee),
            None => Err(i18n::t(&self.locale, "go.securevm.unavailable", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }

    fn undo(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) {
        if let Err(e) = self.begin("undo") {
            return (RemoveResult::default(), Err(e));
        }
        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let (res, err) = match &self.on_undo {
            Some(f) => f(ctx, &tee),
            None => (
                RemoveResult::default(),
                Err(i18n::t(&self.locale, "go.securevm.unavailable", &[])),
            ),
        };
        self.finish(err.as_ref().err().map(String::as_str));
        (res, err)
    }

    /// engine.go:668-727 `Place`: installs the `MayStillRun` safeguard BEFORE
    /// `begin("place")`, so ANY failure (including `busy`!) on an eligible guest
    /// checks `guest_may_run` and wraps as `PlaceError::MayStillRun` whenever the
    /// guest may still be running or its state is unreadable.
    fn place(
        &self,
        ctx: &Ctx,
        slug: &str,
        where_: Placement,
        progress: &ProgressFn<'_>,
    ) -> Result<(), PlaceError> {
        let specs = (self.apps)();
        let spec = specs
            .iter()
            .find(|s| s.slug == slug)
            .ok_or_else(|| PlaceError::Other(format!("unknown app \"{slug}\"")))?;
        let check_may_run = where_ == Placement::Vm && spec.has_macos_guest;

        let wrap_err = |err: PlaceError| -> PlaceError {
            if check_may_run && !err.is_may_still_run() && self.check_guest_may_run(ctx, slug) {
                PlaceError::MayStillRun(err.to_string())
            } else {
                err
            }
        };

        if let Err(e) = self.begin("place") {
            return Err(wrap_err(PlaceError::Other(e)));
        }

        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let res = match &self.on_place {
            Some(f) => f(ctx, slug, where_, &tee),
            None => Err(PlaceError::Other(i18n::t(
                &self.locale,
                "go.securevm.unavailable",
                &[],
            ))),
        };
        self.finish(res.as_ref().err().map(|e| e.to_string()).as_deref());
        res.map_err(wrap_err)
    }

    /// R09: Open the VM's VNC screen via the instance's `vnc_endpoint()`.
    fn open_screen(&self, ctx: &Ctx, slug: &str) -> Result<(), String> {
        let url = self.read_vnc_url()?;
        (self.open_vnc)(ctx, &url, slug)
    }

    /// R10: Request daemon to start the Secure VM (requires installed + not busy).
    fn start(&self, ctx: &Ctx) -> Result<(), String> {
        if !self.names.paths.state.join(INSTALL_FILE).exists() {
            return Err(i18n::t(&self.locale, "go.securevm.unavailable", &[]));
        }
        self.begin("start")?;
        let res = (self.send_request)(ctx, "start");
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }

    /// R11: Stop Tart directly (`engine.go:762-788`), never sending an
    /// unrecognized `"stop"` request to the daemon.
    fn stop(&self, ctx: &Ctx) -> Result<(), String> {
        if !self.names.paths.state.join(INSTALL_FILE).exists() {
            return Err(i18n::t(&self.locale, "go.securevm.unavailable", &[]));
        }
        self.begin("stop")?;
        let res = match &self.stop_vm {
            Some(f) => f(ctx, &self.names.vm),
            None => Err(i18n::t(&self.locale, "go.securevm.unavailable", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }
}

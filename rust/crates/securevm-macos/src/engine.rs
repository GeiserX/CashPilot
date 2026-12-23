//! App-side macOS Secure VM engine (`internal/macvm/engine.go`), implementing
//! `cashpilot_desktop_app::securevm::SecureVmEngine` for rows R01–R11 on macOS,
//! preserving the [`InstanceId`] + `vnc_endpoint()` multi-instance seam and
//! Go's `MayStillRun` host-restart safeguard on every error path (including busy).

use crate::daemon::GUARD_INTERVAL;
use crate::names::{INSTALL_FILE, MacNames, STATUS_FILE};
use crate::start::VNC_EXACT;
use crate::status::{Install, Status as DaemonStatus};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    PlaceError, Placement, ProgressFn, SecureVmApp, SecureVmCost, SecureVmEngine, SecureVmStatus,
    Tri, guest_layers, lock_reason,
};
use cashpilot_securevm_core::gojson::read_json;
use cashpilot_securevm_core::types::{
    FENCE_HELD, FENCE_UNKNOWN, FENCE_UNPROVEN, NET_ABSENT, NET_CONNECTED, NET_DISCONNECTED,
    NET_OFF, Proof, RemoveResult,
};
use cashpilot_securevm_core::{
    Clock, Ctx, Exec, GoTime, InstanceId, Runner, SystemClock, WallTime,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// engine.go:437 `proofLimit`: how long a proof may take.
pub const PROOF_LIMIT: Duration = Duration::from_secs(30 * 60);
/// engine.go:441 `guardStaleAfter`: how old the guard's status may be before
/// it proves nothing about the fence now.
pub const GUARD_STALE_AFTER: Duration = Duration::from_secs(3 * GUARD_INTERVAL.as_secs());
/// engine.go:263: how long one read of the guest's apps stands.
const GUEST_APPS_FRESH: Duration = Duration::from_secs(30);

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
/// that it no longer takes.
pub fn is_withdrawn_guest(slug: &str) -> bool {
    slug == "uprock"
}

/// Reads a short text file. A link, a pipe or anything else that is not a
/// regular file is refused at once, and so is a file over 4 KiB.
fn read_small_file(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::{Error, Read};
    const MAX: u64 = 4096;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = opts.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(Error::other("not a regular file"));
    }
    let mut text = String::new();
    f.take(MAX + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX {
        return Err(Error::other(format!("over {MAX} bytes")));
    }
    Ok(text)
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
/// One earner inside the guest (`guest.go:211 AppState`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GuestAppState {
    pub installed: Tri,
    pub running: Tri,
    pub signed_in: Tri,
}

/// Reads the state of the named earners inside the guest (`guest.go:219 ReadApps`).
pub type GuestAppsFn =
    Box<dyn Fn(&Ctx, &[String]) -> Result<BTreeMap<String, GuestAppState>, String> + Send + Sync>;
/// When this Mac started, or `None` when that cannot be read.
pub type BootTimeFn = Box<dyn Fn(&Ctx) -> Option<WallTime> + Send + Sync>;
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
    guest_apps: BTreeMap<String, GuestAppState>,
    guest_apps_at: Option<WallTime>,
    /// Each action's end moves it, so a read from before it is dropped.
    guest_apps_gen: u64,
}

/// `kern.boottime`, as gopsutil's `host.BootTime` reads it (whole seconds).
fn system_boot_time(ctx: &Ctx) -> Option<WallTime> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let ctx = ctx.with_timeout(Duration::from_secs(5));
    let out = Exec
        .run(&ctx, "/usr/sbin/sysctl", &["-n", "kern.boottime"])
        .ok()?;
    parse_boot_time(&out)
}

/// Reads `{ sec = 1797596192, usec = 203314 } Fri Dec 18 ...`.
fn parse_boot_time(out: &str) -> Option<WallTime> {
    let (_, rest) = out.split_once("sec = ")?;
    let sec = rest.split(',').next()?.trim().parse().ok()?;
    Some(chrono::DateTime::from_timestamp(sec, 0)?.fixed_offset())
}

/// `age.Round(time.Minute).String()` of Go, for an age of at least a minute.
fn go_minutes(age: chrono::Duration) -> String {
    let minutes = (age.num_seconds() + 30) / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m0s"),
        (h, m) => format!("{h}h{m}m0s"),
    }
}

/// engine.go:248 `fromBeforeBoot`: until the guard's first pass after the
/// boot, the file still says what it saw before the shutdown. However young
/// it is, it proves nothing about the fence of this boot.
fn from_before_boot(locale: &str, st: &mut SecureVmStatus) {
    st.network = NET_OFF.into();
    st.fence = FENCE_UNKNOWN.into();
    st.proving = false;
    st.reason = i18n::t(locale, "go.macvm.guardBooting", &[]);
    st.changes = None;
    st.blocked = None;
    st.blocked_since = GoTime::ZERO;
    st.start_error.clear();
    st.guest_limit = false;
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
    guest_apps: Option<GuestAppsFn>,
    boot_time: BootTimeFn,
    clock: Box<dyn Clock + Send + Sync>,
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
            guest_apps: None,
            boot_time: Box::new(system_boot_time),
            clock: Box::new(SystemClock),
            on_install: None,
            on_verify: None,
            on_undo: None,
            on_place: None,
            state: Mutex::new(EngineState {
                busy: String::new(),
                step: String::new(),
                fraction: -1.0,
                last_err: String::new(),
                guest_apps: BTreeMap::new(),
                guest_apps_at: None,
                guest_apps_gen: 0,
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

    pub fn with_guest_apps(mut self, read: GuestAppsFn) -> Self {
        self.guest_apps = Some(read);
        self
    }

    pub fn with_boot_time(mut self, boot_time: BootTimeFn) -> Self {
        self.boot_time = boot_time;
        self
    }

    pub fn with_clock(mut self, clock: Box<dyn Clock + Send + Sync>) -> Self {
        self.clock = clock;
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

    /// The install record, if it can be read.
    fn installed(&self) -> Option<Install> {
        read_json(&self.names.paths.state.join(INSTALL_FILE)).ok()
    }

    /// Read and validate the saved `vnc://` endpoint from `self.names.vnc_endpoint()`.
    pub fn read_vnc_url(&self) -> Result<String, String> {
        let path = self.names.vnc_endpoint();
        let raw = read_small_file(&path)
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
            s.guest_apps_at = None;
            s.guest_apps_gen += 1;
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

    /// engine.go:194-229: the guard's own reading, only as far as its age
    /// lets it say something about now.
    fn read_guard_status(&self, ctx: &Ctx, st: &mut SecureVmStatus) {
        let Ok(ds) = read_json::<DaemonStatus>(&self.names.paths.state.join(STATUS_FILE)) else {
            st.reason = i18n::t(&self.locale, "go.macvm.guardSilent", &[]);
            return;
        };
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

        // A proof can keep the guard from writing for minutes.
        let limit = if ds.proving {
            PROOF_LIMIT
        } else {
            GUARD_STALE_AFTER
        };
        // No time at all reads as Go's zero time: as old as a duration gets.
        let age = ds
            .written_at
            .0
            .map_or(chrono::Duration::nanoseconds(i64::MAX), |written| {
                self.clock.now() - written
            });
        if age.to_std().is_ok_and(|age| age > limit) {
            // A silent guard proves nothing about the fence now.
            st.fence = FENCE_UNKNOWN.into();
            st.proving = false;
            st.reason = i18n::t(
                &self.locale,
                "go.macvm.guardStale",
                &[("age", &go_minutes(age))],
            );
        }
        if let Some(boot) = (self.boot_time)(ctx)
            && ds.written_at.0.is_none_or(|written| written < boot)
        {
            from_before_boot(&self.locale, st);
        }
    }

    /// engine.go:259-293: the guest's apps, read at most every 30 s and only
    /// while the VM runs and no action does. A failed read confirms nothing.
    fn guest_states(
        &self,
        ctx: &Ctx,
        st: &SecureVmStatus,
        specs: &[AppSpec],
    ) -> BTreeMap<String, GuestAppState> {
        let Some(read) = &self.guest_apps else {
            return BTreeMap::new();
        };
        if st.network != NET_CONNECTED && st.network != NET_DISCONNECTED {
            return BTreeMap::new();
        }
        let now = self.clock.now();
        let Ok((known, at, generation)) = self
            .state
            .lock()
            .map(|s| (s.guest_apps.clone(), s.guest_apps_at, s.guest_apps_gen))
        else {
            return BTreeMap::new();
        };
        let fresh = at.is_some_and(|at| {
            (now - at)
                .to_std()
                .is_ok_and(|since| since < GUEST_APPS_FRESH)
        });
        let slugs: Vec<String> = specs
            .iter()
            .filter(|sp| has_guest(sp))
            .map(|sp| sp.slug.clone())
            .collect();
        if fresh || !st.busy.is_empty() || slugs.is_empty() {
            return known;
        }
        let got = read(&ctx.with_timeout(Duration::from_secs(20)), &slugs).unwrap_or_default();
        if let Ok(mut s) = self.state.lock()
            && s.guest_apps_gen == generation
        {
            s.guest_apps = got.clone();
            s.guest_apps_at = Some(self.clock.now());
        }
        got
    }
}

/// `engine.go:49 guestApp`: whether a copy of the earner can be in the guest,
/// because it has a guest app or once had one. Whether it may be put there now
/// is `has_macos_guest` alone.
fn has_guest(sp: &AppSpec) -> bool {
    sp.has_macos_guest || is_withdrawn_guest(&sp.slug)
}

impl SecureVmEngine for MacVmEngine {
    fn instance_id(&self) -> InstanceId {
        self.instance_id.clone()
    }

    /// engine.go:160 `Status`.
    fn status(&self, ctx: &Ctx) -> SecureVmStatus {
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

        let inst = self.installed();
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
            // engine.go:181: Install writes this file last, so a VM without
            // it was left half prepared.
            st.unfinished =
                vm_exists && std::fs::metadata(self.names.prepared_file(&self.tart_home)).is_err();
            self.read_guard_status(ctx, &mut st);
        } else if vm_exists || self.names.paths.state.join(STATUS_FILE).exists() {
            st.leftovers = true;
        }

        let specs = (self.apps)();
        if !specs.is_empty() {
            let guest = self.guest_states(ctx, &st, &specs);
            let online = st.network == NET_CONNECTED && st.fence == FENCE_HELD;
            let apps = specs
                .into_iter()
                .map(|sp| {
                    let (can_vm, locked) =
                        lock_reason(&self.locale, &sp.refused, sp.has_macos_guest);
                    let app = guest.get(&sp.slug).copied().unwrap_or_default();
                    // An app installed in the guest wins over a host
                    // deployment that is only kept (engine.go:303-316).
                    let placement = if app.installed == Tri::Yes {
                        Placement::Vm
                    } else if sp.on_host {
                        Placement::Host
                    } else {
                        Placement::None
                    };
                    let (layers, detail) = if placement == Placement::Vm {
                        let key = if !online {
                            "go.macvm.appCutOff"
                        } else if app.running == Tri::No {
                            "go.macvm.appNotRunning"
                        } else if app.signed_in == Tri::No {
                            "go.macvm.appSignedOut"
                        } else {
                            ""
                        };
                        let detail = if key.is_empty() {
                            String::new()
                        } else {
                            i18n::t(&self.locale, key, &[])
                        };
                        (Some(guest_layers()), detail)
                    } else {
                        (Some(Vec::new()), String::new())
                    };
                    SecureVmApp {
                        slug: sp.slug,
                        name: sp.name,
                        placement,
                        can_vm,
                        locked,
                        installed: app.installed,
                        running: app.running,
                        signed_in: app.signed_in,
                        detail,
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
    /// `begin("place")`, so ANY failure (including `busy`!) on a known guest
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
        let check_may_run = where_ == Placement::Vm && has_guest(spec);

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
        let (can_vm, locked) = lock_reason(&self.locale, &spec.refused, spec.has_macos_guest);
        let res = match &self.on_place {
            _ if where_ == Placement::Vm && !can_vm => Err(PlaceError::Other(locked)),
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
        self.begin("start")?;
        let res = match self.installed() {
            Some(_) => (self.send_request)(ctx, "start"),
            None => Err(i18n::t(&self.locale, "go.macvm.notInstalled", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }

    /// R11: Stop Tart directly (`engine.go:762-788`), never sending an
    /// unrecognized `"stop"` request to the daemon.
    fn stop(&self, ctx: &Ctx) -> Result<(), String> {
        self.begin("stop")?;
        let res = match &self.stop_vm {
            // Without an install there is nothing to stop.
            _ if self.installed().is_none() => Ok(()),
            Some(f) => f(ctx, &self.names.vm),
            None => Err(i18n::t(&self.locale, "go.securevm.unavailable", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_a_short_regular_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("url"), "text").unwrap();
        assert_eq!(read_small_file(&at("url")).unwrap(), "text");
        std::os::unix::fs::symlink(at("url"), at("link")).unwrap();
        assert!(read_small_file(&at("link")).is_err());
        assert!(read_small_file(dir.path()).is_err());
        std::fs::write(at("long"), "x".repeat(4097)).unwrap();
        assert!(read_small_file(&at("long")).is_err());
        // Nobody writes to this pipe, so a read that waits never ends.
        let made = std::process::Command::new("mkfifo")
            .arg(at("pipe"))
            .status();
        assert!(made.unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let pipe = at("pipe");
        std::thread::spawn(move || tx.send(read_small_file(&pipe).is_err()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
    }

    #[test]
    fn boot_time_and_age_read_as_go_has_them() {
        let boot = parse_boot_time("{ sec = 1797596192, usec = 203314 } Fri Dec 18 13:16:32 2026")
            .unwrap();
        assert_eq!(boot.timestamp(), 1_797_596_192);
        assert_eq!(parse_boot_time("unknown oid"), None);
        #[cfg(target_os = "macos")]
        assert!(system_boot_time(&Ctx::background()).unwrap() < SystemClock.now());
        // Go: (d).Round(time.Minute).String().
        for (secs, want) in [
            (181, "3m0s"),
            (210, "4m0s"),
            (3600, "1h0m0s"),
            (86_460, "24h1m0s"),
        ] {
            assert_eq!(go_minutes(chrono::Duration::seconds(secs)), want);
        }
        assert_eq!(
            go_minutes(chrono::Duration::nanoseconds(i64::MAX)),
            "2562047h47m0s"
        );
    }
}

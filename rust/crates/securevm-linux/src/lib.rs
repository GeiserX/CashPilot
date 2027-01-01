//! Linux Secure VM engine (QEMU/KVM, `internal/linuxvm` + `internal/linuxvm/allow`).
//!
//! Implements `cashpilot_desktop_app::securevm::SecureVmEngine` (rows R01, R04–R12)
//! and preserves the [`InstanceId`] multi-instance seam (`InstanceId::DEFAULT` maps
//! byte for byte to legacy `CashPilot-VM`).
//!
//! [`host::Host`] is what stands behind it on a real computer. Only the parts below `cfg(unix)` can
//! read what root writes, and only Linux has the VM.
#![deny(unsafe_code)]

#[cfg(unix)]
pub mod client;
#[cfg(unix)]
pub mod files;
#[cfg(unix)]
pub mod host;
#[cfg(unix)]
pub mod status;

use cashpilot_desktop_app::i18n::{self, say};
use cashpilot_desktop_app::securevm::{
    LINUX_VM_TAKE_OUT_ONLY, PlaceError, Placement, ProgressFn, SecureVmApp, SecureVmCost,
    SecureVmCut, SecureVmEngine, SecureVmNetCheck, SecureVmStatus, SecureVmTerms, Tri,
    guest_layers, linux_vm_refusal,
};
use cashpilot_desktop_app::securevm_sweep::{HostCopySweeper, HostScan};
use cashpilot_securevm_core::types::{FENCE_UNPROVEN, NET_ABSENT, Proof, RemoveResult, UndoPlan};
use cashpilot_securevm_core::{Ctx, InstanceId};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// `allow.go:22 Slugs`: earners allowed in the Linux Secure VM.
pub use cashpilot_desktop_app::securevm::LINUX_VM_SLUGS as ALLOW_SLUGS;

/// `allow.go:56-61` container labels.
pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const LABEL_MANAGED: &str = "cashpilot.managed";
pub const LABEL_RUNTIME: &str = "cashpilot.runtime";
pub const DESKTOP_RUNTIME: &str = "existing-docker";

/// `allow.go:33 Allowed`.
pub fn is_allowed(slug: &str) -> bool {
    ALLOW_SLUGS.contains(&slug)
}

/// The terms that the page shows before the start.
fn terms_of(apps: &[LinuxAppSpec]) -> Vec<SecureVmTerms> {
    let offered = apps.iter().filter(|app| is_allowed(&app.slug));
    offered.filter_map(|app| app.terms.clone()).collect()
}

/// Whether an earner in the VM shows there and can be taken out.
pub fn can_leave(slug: &str) -> bool {
    is_allowed(slug) || LINUX_VM_TAKE_OUT_ONLY.contains(&slug)
}

/// `allow.go:38 Images`.
pub fn allow_image(slug: &str) -> Option<&'static str> {
    match slug {
        "packetstream" => Some("packetstream/psclient"),
        "proxyrack" => Some("proxyrack/pop"),
        _ => None,
    }
}

/// `allow.go:66 Repository`.
pub fn repository(reference: &str) -> String {
    let mut r = reference.trim().to_ascii_lowercase();
    if let Some(stripped) = r.strip_prefix('/') {
        r = stripped.to_owned();
    }
    if let Some((before, _)) = r.split_once('@') {
        r = before.to_owned();
    }
    if let Some(colon) = r.rfind(':') {
        let slash = r.rfind('/').map(|i| i as isize).unwrap_or(-1);
        if (colon as isize) > slash {
            r.truncate(colon);
        }
    }
    for prefix in ["docker.io/", "index.docker.io/", "registry-1.docker.io/"] {
        if let Some(rest) = r.strip_prefix(prefix) {
            r = rest.to_owned();
            break;
        }
    }
    r
}

/// Instance-keyed paths and names for the Linux Secure VM.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinuxVmNames {
    pub vm: String,
    pub state_dir: PathBuf,
    pub install_file: PathBuf,
}

impl LinuxVmNames {
    pub fn for_instance(id: &InstanceId) -> Self {
        let vm = id.suffixed("CashPilot-VM", "-");
        // allow/gate.go:17-20: default install file is /var/lib/cashpilot-vm-desktop/install.json.
        // Paths of a Linux host, built as text: a join on Windows adds a backslash.
        let state_dir = id.suffixed("/var/lib/cashpilot-vm-desktop", "-");
        let install_file = PathBuf::from(format!("{state_dir}/install.json"));
        Self {
            vm,
            state_dir: state_dir.into(),
            install_file,
        }
    }
}

/// `securevm_linuxdeps.go:59 AppSpec`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LinuxAppSpec {
    pub slug: String,
    pub name: String,
    pub on_host: bool,
    /// The clause and the link to show before the start, when the terms do not mention VMs.
    pub terms: Option<SecureVmTerms>,
    pub placement_record: String,
}

/// The fixed size of the VM in `scripts/cashpilot-vm`. The download is not measured, and the page
/// says so for 0.
pub fn linux_cost() -> SecureVmCost {
    SecureVmCost {
        memory_gb: 2.0,
        cores: 2.0,
        disk_gb: 20.0,
        download_gb: 0.0,
    }
}

pub type HostCopiesFn = Box<dyn Fn(&Ctx) -> Result<HostScan, String> + Send + Sync>;
pub type LinuxAppsFn = Box<dyn Fn() -> Vec<LinuxAppSpec> + Send + Sync>;
pub type UndoPlanFn = Box<dyn Fn(&Ctx) -> Result<UndoPlan, String> + Send + Sync>;
pub type ActionFn = Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> Result<(), String> + Send + Sync>;
pub type VerifyFn = Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> Result<Proof, String> + Send + Sync>;
pub type UndoFn =
    Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) + Send + Sync>;
/// Runs the root wrapper with one verb and reports its failure (`engine.go:705 wrapper`).
pub type PowerFn = Box<dyn Fn(&Ctx, PowerVerb) -> Result<(), String> + Send + Sync>;
pub type PlaceFn =
    Box<dyn Fn(&Ctx, &str, Placement, &ProgressFn<'_>) -> Result<(), PlaceError> + Send + Sync>;

/// The wrapper verbs that switch the VM (`root.go:56-57`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PowerVerb {
    Start,
    Stop,
}

impl PowerVerb {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

struct EngineState {
    busy: String,
    step: String,
    fraction: f64,
    last_err: String,
    installed: bool,
    install_id: String,
    admin_command: String,
    network: String,
    fence: String,
    reason: String,
    guard_words: String,
    cuts: Vec<SecureVmCut>,
    net_checks: Vec<SecureVmNetCheck>,
    placements: BTreeMap<String, String>,
}

/// App-side Linux Secure VM engine (`internal/linuxvm/engine.go`).
pub struct LinuxVmEngine {
    instance_id: InstanceId,
    names: LinuxVmNames,
    host_copies: HostCopiesFn,
    apps: LinuxAppsFn,
    sweeper: Option<Arc<HostCopySweeper>>,
    on_install: Option<ActionFn>,
    on_verify: Option<VerifyFn>,
    on_undo: Option<UndoFn>,
    on_undo_plan: Option<UndoPlanFn>,
    on_place: Option<PlaceFn>,
    on_power: Option<PowerFn>,
    #[cfg(unix)]
    host: Option<Arc<host::Host>>,
    state: Mutex<EngineState>,
}

impl LinuxVmEngine {
    pub fn new(instance_id: InstanceId, host_copies: HostCopiesFn, apps: LinuxAppsFn) -> Self {
        let names = LinuxVmNames::for_instance(&instance_id);
        Self {
            instance_id,
            names,
            host_copies,
            apps,
            sweeper: None,
            on_install: None,
            on_verify: None,
            on_undo: None,
            on_undo_plan: None,
            on_place: None,
            on_power: None,
            #[cfg(unix)]
            host: None,
            state: Mutex::new(EngineState {
                busy: String::new(),
                step: String::new(),
                fraction: -1.0,
                last_err: String::new(),
                installed: false,
                install_id: String::new(),
                admin_command: String::new(),
                network: NET_ABSENT.into(),
                fence: FENCE_UNPROVEN.into(),
                reason: String::new(),
                guard_words: String::new(),
                cuts: Vec::new(),
                net_checks: Vec::new(),
                placements: BTreeMap::new(),
            }),
        }
    }

    pub fn with_sweeper(mut self, sweeper: Arc<HostCopySweeper>) -> Self {
        self.sweeper = Some(sweeper);
        self
    }

    pub fn with_hooks(
        mut self,
        on_install: ActionFn,
        on_verify: VerifyFn,
        on_undo: UndoFn,
        on_undo_plan: UndoPlanFn,
        on_place: PlaceFn,
    ) -> Self {
        self.on_install = Some(on_install);
        self.on_verify = Some(on_verify);
        self.on_undo = Some(on_undo);
        self.on_undo_plan = Some(on_undo_plan);
        self.on_place = Some(on_place);
        self
    }

    pub fn with_power(mut self, on_power: PowerFn) -> Self {
        self.on_power = Some(on_power);
        self
    }

    /// The engine of the app: every step goes to this computer, or to the worker in the VM.
    #[cfg(unix)]
    pub fn with_host(mut self, host: Arc<host::Host>) -> Self {
        let of = || Arc::clone(&host);
        let (install, verify, undo, plan, power) = (of(), of(), of(), of(), of());
        let place = of();
        self.on_install = Some(Box::new(move |ctx, p| install.install(ctx, p)));
        self.on_verify = Some(Box::new(move |ctx, p| verify.verify(ctx, p)));
        self.on_undo = Some(Box::new(move |ctx, p| undo.undo(ctx, p)));
        self.on_undo_plan = Some(Box::new(move |ctx| plan.undo_plan(ctx)));
        self.on_power = Some(Box::new(move |ctx, verb| power.power(ctx, verb)));
        self.on_place = Some(Box::new(move |ctx, slug, at, p| {
            place.place(ctx, slug, at, p)
        }));
        self.host = Some(host);
        self
    }

    pub fn names(&self) -> &LinuxVmNames {
        &self.names
    }

    pub fn set_installed_state(
        &self,
        installed: bool,
        install_id: impl Into<String>,
        network: impl Into<String>,
        fence: impl Into<String>,
    ) {
        if let Ok(mut s) = self.state.lock() {
            s.installed = installed;
            s.install_id = install_id.into();
            s.network = network.into();
            s.fence = fence.into();
        }
    }

    fn begin(&self, action: &str) -> Result<(), String> {
        let mut s = self.state.lock().map_err(|_| "lock poisoned".to_owned())?;
        if !s.busy.is_empty() {
            return Err(i18n::t(
                &i18n::current(),
                "go.macvm.busy",
                &[("action", &s.busy)],
            ));
        }
        s.busy = action.to_owned();
        s.step.clear();
        s.fraction = -1.0;
        s.last_err.clear();
        #[cfg(unix)]
        if let Some(host) = &self.host {
            host.begin();
        }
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

    /// Shows each report in the status and passes it on.
    fn tee<'a>(&'a self, progress: &'a ProgressFn<'a>) -> impl Fn(&str, f64) + Send + Sync + 'a {
        move |step, fraction| {
            if let Ok(mut s) = self.state.lock() {
                s.step = step.to_owned();
                s.fraction = fraction;
            }
            progress(step, fraction);
        }
    }

    /// `engine.go:851 simple`: one wrapper call under the busy guard.
    fn power(&self, ctx: &Ctx, verb: PowerVerb) -> Result<(), String> {
        self.begin(verb.as_str())?;
        let res = match (&self.on_power, ctx.err()) {
            (_, Some(e)) => Err(e.to_string()),
            (Some(f), None) => f(ctx, verb),
            (None, None) => Err(i18n::t(&i18n::current(), "go.securevm.unavailable", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }
}

impl SecureVmEngine for LinuxVmEngine {
    fn instance_id(&self) -> InstanceId {
        self.instance_id.clone()
    }

    fn status(&self, ctx: &Ctx) -> SecureVmStatus {
        #[cfg(unix)]
        if let Some(host) = &self.host {
            let specs = (self.apps)();
            let mut st = host.status(&specs);
            st.terms = terms_of(&specs);
            if let Ok(s) = self.state.lock() {
                if !s.busy.is_empty() {
                    st.busy.clone_from(&s.busy);
                    st.step.clone_from(&s.step);
                    st.fraction = s.fraction;
                }
                // What the user's own run of the shown command did is newer than the last action.
                if st.removal.is_none() {
                    st.last_error.clone_from(&s.last_err);
                }
            }
            return st;
        }
        let mut st = SecureVmStatus {
            platform: "linux".into(),
            no_screen: true,
            available: cfg!(target_os = "linux"),
            network: NET_ABSENT.into(),
            fence: FENCE_UNPROVEN.into(),
            fraction: -1.0,
            cost: linux_cost(),
            ..SecureVmStatus::default()
        };
        if !st.available {
            st.unavailable = i18n::t(&i18n::current(), "go.securevm.unavailable", &[]);
        }

        let install_id = if let Ok(s) = self.state.lock() {
            st.busy = s.busy.clone();
            st.step = s.step.clone();
            st.fraction = s.fraction;
            st.last_error = s.last_err.clone();
            st.installed = s.installed;
            st.admin_command = s.admin_command.clone();
            st.network = s.network.clone();
            st.fence = s.fence.clone();
            st.reason = s.reason.clone();
            st.guard_words = s.guard_words.clone();
            if !s.cuts.is_empty() {
                st.cuts = Some(s.cuts.clone());
            }
            if !s.net_checks.is_empty() {
                st.net_checks = Some(s.net_checks.clone());
            }
            s.install_id.clone()
        } else {
            String::new()
        };

        if let Ok(scan) = (self.host_copies)(ctx) {
            st.remove_host_copies = !st.installed && scan.copies.iter().any(|c| c.managed);
        }

        if let Some(ref sweeper) = self.sweeper
            && !install_id.is_empty()
        {
            let seen = sweeper.seen(&install_id);
            if !seen.is_empty() {
                st.changes = Some(seen);
            }
        }

        let specs = (self.apps)();
        st.terms = terms_of(&specs);
        if !specs.is_empty() {
            let apps = specs
                .into_iter()
                .filter(|sp| is_allowed(&sp.slug))
                .map(|sp| {
                    let in_vm = sp.placement_record == "placed";
                    let placement = if in_vm {
                        Placement::Vm
                    } else if sp.on_host {
                        Placement::Host
                    } else {
                        Placement::None
                    };
                    SecureVmApp {
                        slug: sp.slug,
                        name: sp.name,
                        placement,
                        can_vm: true,
                        locked: String::new(),
                        installed: if in_vm { Tri::Yes } else { Tri::No },
                        running: Tri::Unknown,
                        signed_in: Tri::Unknown,
                        detail: String::new(),
                        note: String::new(),
                        layers: if in_vm {
                            Some(guest_layers())
                        } else {
                            Some(Vec::new())
                        },
                        record: sp.placement_record,
                    }
                })
                .collect();
            st.apps = Some(apps);
        }

        st
    }

    fn install(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<(), String> {
        self.begin("install")?;
        let res = match &self.on_install {
            Some(f) => f(ctx, &self.tee(progress)),
            None => Err(i18n::t(&i18n::current(), "go.securevm.unavailable", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }

    fn verify(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<Proof, String> {
        self.begin("verify")?;
        let res = match &self.on_verify {
            Some(f) => f(ctx, &self.tee(progress)),
            None => Err(i18n::t(&i18n::current(), "go.securevm.unavailable", &[])),
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }

    fn undo(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) {
        if let Err(e) = self.begin("undo") {
            return (RemoveResult::default(), Err(e));
        }
        let (res, err) = match &self.on_undo {
            Some(f) => f(ctx, &self.tee(progress)),
            None => (
                RemoveResult::default(),
                Err(i18n::t(&i18n::current(), "go.securevm.unavailable", &[])),
            ),
        };
        self.finish(err.as_ref().err().map(String::as_str));
        (res, err)
    }

    fn undo_plan(&self, ctx: &Ctx) -> Result<UndoPlan, String> {
        if let Some(ref f) = self.on_undo_plan {
            let mut plan = f(ctx)?;
            // The question names each earner as the page does.
            let apps = (self.apps)();
            for earner in &mut plan.earners {
                if let Some(app) = apps.iter().find(|app| app.slug == *earner) {
                    earner.clone_from(&app.name);
                }
            }
            return Ok(plan);
        }
        let earners: Vec<String> = self
            .state
            .lock()
            .map(|s| s.placements.keys().cloned().collect())
            .unwrap_or_default();
        Ok(UndoPlan {
            earners_unread: false,
            earners,
            kept: Vec::new(),
        })
    }

    fn place(
        &self,
        ctx: &Ctx,
        slug: &str,
        where_: Placement,
        progress: &ProgressFn<'_>,
    ) -> Result<(), PlaceError> {
        let known = match where_ {
            Placement::Vm => is_allowed(slug),
            Placement::Host | Placement::None => can_leave(slug),
        };
        if !known {
            return Err(PlaceError::Other(say(linux_vm_refusal(slug), &[])));
        }
        if where_ == Placement::Vm {
            // Linux refuses placement when a host copy exists (`app_securevm.go:166`).
            let unread = |e: String| say("go.linuxvm.runsHereUnread", &[("error", &e)]);
            let scan = (self.host_copies)(ctx).map_err(|e| PlaceError::Other(unread(e)))?;
            if scan.copies.iter().any(|c| c.slug == slug) {
                return Err(PlaceError::Other(say("go.linuxvm.runsHere", &[])));
            }
        }
        self.begin("place").map_err(PlaceError::Other)?;
        let res = match &self.on_place {
            Some(f) => f(ctx, slug, where_, &self.tee(progress)),
            None => Err(PlaceError::Other(i18n::t(
                &i18n::current(),
                "go.securevm.unavailable",
                &[],
            ))),
        };
        if res.is_ok()
            && let Ok(mut s) = self.state.lock()
        {
            match where_ {
                Placement::Vm => {
                    s.placements.insert(slug.to_owned(), "placed".into());
                }
                Placement::Host | Placement::None => {
                    s.placements.remove(slug);
                }
            }
        }
        self.finish(res.as_ref().err().map(|e| e.to_string()).as_deref());
        res
    }

    fn open_screen(&self, _ctx: &Ctx, _slug: &str) -> Result<(), String> {
        // Linux guest has no screen (`securevm.go:49`).
        Err("the Linux Secure VM has no screen".into())
    }

    /// R10: start the VM through the wrapper (`engine.go:846`).
    fn start(&self, ctx: &Ctx) -> Result<(), String> {
        self.power(ctx, PowerVerb::Start)
    }

    /// R11: stop the VM through the wrapper (`engine.go:849`).
    fn stop(&self, ctx: &Ctx) -> Result<(), String> {
        self.power(ctx, PowerVerb::Stop)
    }

    /// R12: Remove Desktop-managed host copies of allowlisted earners.
    fn remove_host_copies(&self, ctx: &Ctx) -> Result<Vec<String>, String> {
        let Some(ref sweeper) = self.sweeper else {
            return Err(i18n::t(&i18n::current(), "go.securevm.unavailable", &[]));
        };
        sweeper.remove_host_copies_now(ctx)
    }
}

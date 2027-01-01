//! Secure VM app bindings (DESKTOP.md rows R01–R12).
//!
//! Ported from Go `app_securevm.go` and `internal/securevm/securevm.go` at `9aeb83bc`,
//! preserving the [`InstanceId`] multi-instance seam (`InstanceId::DEFAULT` maps
//! byte for byte to legacy `CashPilot-VM`).

use crate::i18n;
use cashpilot_securevm_core::types::{FENCE_UNPROVEN, NET_ABSENT, Proof, RemoveResult, UndoPlan};
use cashpilot_securevm_core::{Ctx, GoTime, InstanceId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Layer names an earner can get (`internal/securevm/securevm.go:227-231`).
pub const LAYER_FENCE: &str = "lan-fence";
pub const LAYER_SECURE_VM: &str = "secure-vm";
pub const LAYER_VM_FENCE: &str = "vm-fence";

/// Event name emitted on Secure VM action progress (`app_securevm.go:76`).
pub const EVENT_SECUREVM_PROGRESS: &str = "securevm:progress";

/// Guest protection layers (`securevm.go:290`).
pub fn guest_layers() -> Vec<String> {
    vec![LAYER_SECURE_VM.into(), LAYER_VM_FENCE.into()]
}

/// `allow.go:22 Slugs`: the earners that can run in the Secure VM on Linux. They keep no data that
/// matters and need no GPU, USB device or large memory, and a person read the terms of the provider.
/// [`linux_vm_terms`] says which terms let one in.
pub const LINUX_VM_SLUGS: &[&str] = &["packetstream", "proxyrack"];

/// No longer on that list. One that is in a VM can still be taken out. It may start on this computer
/// once the VM says that it has no copy. An earner that leaves the list above comes here.
pub const LINUX_VM_TAKE_OUT_ONLY: &[&str] = &[
    "earnfm",
    "proxybase",
    "proxylite",
    "repocket",
    "traffmonetizer",
];

/// The terms of a provider that do not mention virtual machines, and the clause that covers our
/// setup. The page shows both before the start.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureVmTerms {
    pub slug: String,
    pub quote: String,
    pub url: String,
}

/// Whether the `terms` of a catalog entry let it into the Secure VM on Linux. `None`: no.
/// `Some(None)`: the quoted clause names virtual machines. `Some(Some(_))`: the terms do not mention
/// them, and the quoted clause covers our setup, which the user has to know before the start.
pub fn linux_vm_terms(slug: &str, terms: &serde_json::Value) -> Option<Option<SecureVmTerms>> {
    let text = |key: &str| terms[key].as_str().unwrap_or_default().trim().to_owned();
    let (quote, url) = (text("vm_quote"), text("url"));
    if quote.is_empty() || !url.starts_with("https://") {
        return None;
    }
    let slug = slug.to_owned();
    match terms["vm"].as_str() {
        Some("allowed") => Some(None),
        Some("unstated") => Some(Some(SecureVmTerms { slug, quote, url })),
        _ => None,
    }
}

/// The text that says why `slug` cannot go into the Secure VM on Linux.
pub fn linux_vm_refusal(slug: &str) -> &'static str {
    match slug {
        "repocket" => "app.row.discontinued_title",
        _ if LINUX_VM_TAKE_OUT_ONLY.contains(&slug) || LINUX_VM_SLUGS.contains(&slug) => {
            "go.linuxvm.termsUnclear"
        }
        _ => "go.linuxvm.notAllowed",
    }
}

/// Root's record of the Secure VM on Linux, as the start of an earner on this computer reads it.
/// While the VM is this user's, its earners run there or nowhere: that is what keeps one login from
/// running twice, and it needs no note of this app that could be lost or old.
#[derive(Clone, Debug)]
pub struct LinuxVmRecord {
    pub path: PathBuf,
    /// The user who runs this app.
    pub uid: u32,
}

impl LinuxVmRecord {
    /// `None` where this version has no such VM.
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    pub fn of_this_computer() -> Option<Self> {
        Some(Self {
            path: "/var/lib/cashpilot-vm-desktop/install.json".into(),
            // SAFETY: it takes nothing, cannot fail and changes nothing.
            uid: unsafe { libc::getuid() },
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn of_this_computer() -> Option<Self> {
        None
    }

    /// Whether `slug` may run only in the VM now.
    pub fn keeps(&self, slug: &str) -> bool {
        LINUX_VM_SLUGS.contains(&slug) && self.is_ours()
    }

    /// Whether `slug` may have a copy in the VM that an earlier version put there.
    pub fn may_have(&self, slug: &str) -> bool {
        LINUX_VM_TAKE_OUT_ONLY.contains(&slug) && self.is_ours()
    }

    /// Also while an install or a removal is not finished. A record that cannot be read may be
    /// this user's, so it counts. The VM of another user does not.
    fn is_ours(&self) -> bool {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
        };
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return true;
        };
        let owner = record["owner_uid"].as_u64();
        record["phase"] != "removed" && owner.is_none_or(|uid| uid == u64::from(self.uid))
    }
}

/// Says whether a service is in the VM now. `None`: nobody can say.
pub type InVmFn = std::sync::Arc<dyn Fn(&str) -> Option<bool> + Send + Sync>;

/// One deploy for the worker in the VM.
pub struct VmDeploy {
    /// The JSON that the worker gets. It holds the login of the earner.
    pub body: Vec<u8>,
    /// What no text may repeat.
    pub hide: Vec<String>,
    /// The worker answers once the container runs.
    pub timeout: Duration,
}

/// Tri-state value: yes, no, or unknown (`securevm.go:36-42`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tri {
    Yes,
    No,
    #[default]
    Unknown,
}

/// Where an earner runs (`securevm.go:194-199`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Placement {
    #[default]
    #[serde(rename = "")]
    None,
    #[serde(rename = "host")]
    Host,
    #[serde(rename = "vm")]
    Vm,
}

impl Placement {
    pub fn parse_action(s: &str) -> Result<Self, String> {
        match s {
            "vm" => Ok(Self::Vm),
            "host" => Ok(Self::Host),
            _ => Err(r#"where must be "vm" or "host""#.into()),
        }
    }
}

/// Measured cost of the VM (`securevm.go:133-140`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureVmCost {
    pub memory_gb: f64,
    pub cores: f64,
    pub disk_gb: f64,
    pub download_gb: f64,
}

/// One cut of the guest by the guard (`securevm.go:143-146`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureVmCut {
    pub at: GoTime,
    pub reason: String,
}

/// One fact Network rests on (`securevm.go:150-154`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureVmNetCheck {
    pub id: String,
    pub state: Tri,
    pub detail: String,
}

/// One earner as the Security page shows it (`securevm.go:202-224`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureVmApp {
    pub slug: String,
    pub name: String,
    pub placement: Placement,
    pub can_vm: bool,
    pub locked: String,
    pub installed: Tri,
    pub running: Tri,
    pub signed_in: Tri,
    pub detail: String,
    pub note: String,
    pub layers: Option<Vec<String>>,
    pub record: String,
}

/// One reading of the Secure VM (`securevm.go:45-130`).
/// Field order and JSON names match Go `securevm.Status` byte for byte.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecureVmStatus {
    pub platform: String,
    pub no_screen: bool,
    pub admin_command: String,
    pub remove_host_copies: bool,
    pub available: bool,
    pub unavailable: String,
    pub installed: bool,
    pub update_needed: bool,
    pub unfinished: bool,
    pub leftovers: bool,
    pub media_editable: bool,
    pub needs_media: bool,
    pub network: String,
    pub fence: String,
    pub reason: String,
    pub hint: String,
    pub guard_words: String,
    pub checked: String,
    pub cuts: Option<Vec<SecureVmCut>>,
    pub net_checks: Option<Vec<SecureVmNetCheck>>,
    pub changes: Option<Vec<String>>,
    pub proved_at: GoTime,
    pub proving: bool,
    pub blocked: Option<u64>,
    pub blocked_since: GoTime,
    pub busy: String,
    pub step: String,
    pub fraction: f64,
    pub last_error: String,
    pub start_error: String,
    pub guest_limit: bool,
    pub free_disk: i64,
    pub low_disk: bool,
    pub cost: SecureVmCost,
    pub proof: Option<Proof>,
    pub apps: Option<Vec<SecureVmApp>>,
    /// Linux: the earners on offer whose terms do not mention virtual machines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terms: Vec<SecureVmTerms>,
    pub removal: Option<RemoveResult>,
}

impl Default for SecureVmStatus {
    fn default() -> Self {
        Self {
            platform: String::new(),
            no_screen: false,
            admin_command: String::new(),
            remove_host_copies: false,
            available: false,
            unavailable: String::new(),
            installed: false,
            update_needed: false,
            unfinished: false,
            leftovers: false,
            media_editable: false,
            needs_media: false,
            network: NET_ABSENT.into(),
            fence: FENCE_UNPROVEN.into(),
            reason: String::new(),
            hint: String::new(),
            guard_words: String::new(),
            checked: String::new(),
            cuts: None,
            net_checks: None,
            changes: None,
            proved_at: GoTime::default(),
            proving: false,
            blocked: None,
            blocked_since: GoTime::default(),
            busy: String::new(),
            step: String::new(),
            fraction: -1.0,
            last_error: String::new(),
            start_error: String::new(),
            guest_limit: false,
            free_disk: 0,
            low_disk: false,
            cost: SecureVmCost::default(),
            proof: None,
            apps: None,
            terms: Vec::new(),
            removal: None,
        }
    }
}

/// Shared lock rule (`securevm.go:297 Lock`).
pub fn lock_reason(locale: &str, refused: &str, has_guest: bool) -> (bool, String) {
    match refused {
        "terms" => (false, i18n::t(locale, "go.securevm.lockTerms", &[])),
        "unsigned" => (false, i18n::t(locale, "go.securevm.lockUnsigned", &[])),
        _ if !has_guest => (false, i18n::t(locale, "go.securevm.lockNoGuest", &[])),
        _ => (true, String::new()),
    }
}

/// Placement error (`securevm.go:284 MayStillRun`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaceError {
    /// Failed placement after which the earner may still run in the VM, so its
    /// host copy must stay stopped.
    MayStillRun(String),
    /// Regular placement failure where the guest copy surely did not start.
    Other(String),
}

impl PlaceError {
    pub fn is_may_still_run(&self) -> bool {
        matches!(self, Self::MayStillRun(_))
    }
}

impl fmt::Display for PlaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MayStillRun(s) | Self::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for PlaceError {}

/// Progress callback (`securevm.go:257 Progress`).
pub type ProgressFn<'a> = dyn Fn(&str, f64) + Send + Sync + 'a;

/// File dialog options for `SecureVMPickISO` (`app_securevm.go:90-95`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsoDialogOptions {
    pub title: String,
    pub filter_name: String,
    pub filter_pattern: String,
}

/// Platform Secure VM engine trait (`securevm.go:266 Engine` + `MediaSetter` + `UndoPlanner`).
pub trait SecureVmEngine: Send + Sync {
    fn instance_id(&self) -> InstanceId {
        InstanceId::DEFAULT
    }

    fn status(&self, ctx: &Ctx) -> SecureVmStatus;

    fn set_media(&self, _ctx: &Ctx, _iso: &str, _edition: &str, _key: &str) -> Result<(), String> {
        Err(i18n::t("en", "go.securevm.unavailable", &[]))
    }

    fn install(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<(), String>;

    fn verify(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<Proof, String>;

    fn undo(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> (RemoveResult, Result<(), String>);

    fn undo_plan(&self, _ctx: &Ctx) -> Result<UndoPlan, String> {
        Ok(UndoPlan {
            earners_unread: false,
            earners: Vec::new(),
            kept: Vec::new(),
        })
    }

    fn place(
        &self,
        ctx: &Ctx,
        slug: &str,
        where_: Placement,
        progress: &ProgressFn<'_>,
    ) -> Result<(), PlaceError>;

    fn open_screen(&self, ctx: &Ctx, slug: &str) -> Result<(), String>;

    fn start(&self, ctx: &Ctx) -> Result<(), String>;

    fn stop(&self, ctx: &Ctx) -> Result<(), String>;

    /// R12: Remove Desktop-managed host copies of allowlisted earners (Linux).
    fn remove_host_copies(&self, _ctx: &Ctx) -> Result<Vec<String>, String> {
        Err(i18n::t("en", "go.securevm.unavailable", &[]))
    }
}

/// Host service control seam used by `SecureVMPlace` (`app_securevm.go:170-188`).
pub trait HostServiceControl: Send + Sync {
    fn deployed_here(&self, slug: &str) -> bool;
    fn stop_service(&self, slug: &str) -> Result<(), String>;
    fn start_service(&self, slug: &str) -> Result<(), String>;
}

/// No-op host service control when no local container manager is attached.
#[derive(Default)]
pub struct NoopHostServiceControl;

impl HostServiceControl for NoopHostServiceControl {
    fn deployed_here(&self, _slug: &str) -> bool {
        false
    }
    fn stop_service(&self, _slug: &str) -> Result<(), String> {
        Ok(())
    }
    fn start_service(&self, _slug: &str) -> Result<(), String> {
        Ok(())
    }
}

/// ISO picker callback (`app_securevm.go:91 askWhichFile`).
pub type IsoPickerFn = Box<dyn Fn(&IsoDialogOptions) -> Result<String, String> + Send + Sync>;
/// Progress event emitter (`app_securevm.go:75 secureVMProgress`).
pub type ProgressSinkFn = Box<dyn Fn(&str, f64) + Send + Sync>;

/// Current OS platform tag matching Go's `goos()`.
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

/// App-level Secure VM binding surface (rows R01–R12), supporting multiple
/// [`InstanceId`]s with [`InstanceId::DEFAULT`] as the legacy default.
pub struct SecureVmBindings {
    engines: Mutex<BTreeMap<InstanceId, Arc<dyn SecureVmEngine>>>,
    place_mu: Mutex<()>,
    host_control: Arc<dyn HostServiceControl>,
    iso_picker: Option<IsoPickerFn>,
    progress_sink: Option<ProgressSinkFn>,
    locale: String,
    platform: String,
}

impl SecureVmBindings {
    pub fn new(platform: impl Into<String>, locale: impl Into<String>) -> Self {
        Self {
            engines: Mutex::new(BTreeMap::new()),
            place_mu: Mutex::new(()),
            host_control: Arc::new(NoopHostServiceControl),
            iso_picker: None,
            progress_sink: None,
            locale: locale.into(),
            platform: platform.into(),
        }
    }

    pub fn with_default_engine(self, engine: Arc<dyn SecureVmEngine>) -> Self {
        self.register_engine(InstanceId::DEFAULT, engine);
        self
    }

    pub fn with_host_control(mut self, control: Arc<dyn HostServiceControl>) -> Self {
        self.host_control = control;
        self
    }

    pub fn with_iso_picker(mut self, picker: IsoPickerFn) -> Self {
        self.iso_picker = Some(picker);
        self
    }

    pub fn with_progress_sink(mut self, sink: ProgressSinkFn) -> Self {
        self.progress_sink = Some(sink);
        self
    }

    pub fn register_engine(&self, id: InstanceId, engine: Arc<dyn SecureVmEngine>) {
        if let Ok(mut map) = self.engines.lock() {
            map.insert(id, engine);
        }
    }

    fn engine_for(&self, id: &InstanceId) -> Result<Arc<dyn SecureVmEngine>, String> {
        let map = self
            .engines
            .lock()
            .map_err(|_| i18n::t(&self.locale, "go.securevm.unavailable", &[]))?;
        map.get(id)
            .cloned()
            .ok_or_else(|| i18n::t(&self.locale, "go.securevm.unavailable", &[]))
    }

    fn emit_progress(&self, step: &str, fraction: f64) {
        if let Some(ref sink) = self.progress_sink {
            sink(step, fraction);
        }
    }

    /// R01: `SecureVMStatus` (`app_securevm.go:80`).
    pub fn secure_vm_status(&self, ctx: &Ctx) -> SecureVmStatus {
        self.secure_vm_status_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_status_for(&self, ctx: &Ctx, id: &InstanceId) -> SecureVmStatus {
        match self.engine_for(id) {
            Ok(e) => e.status(ctx),
            Err(err) => SecureVmStatus {
                platform: self.platform.clone(),
                unavailable: err,
                network: NET_ABSENT.into(),
                fence: FENCE_UNPROVEN.into(),
                fraction: -1.0,
                ..SecureVmStatus::default()
            },
        }
    }

    /// R02: `SecureVMPickISO` (`app_securevm.go:90`).
    pub fn secure_vm_pick_iso(&self) -> Result<String, String> {
        let opts = IsoDialogOptions {
            title: i18n::t(&self.locale, "securevm.win.pickISO", &[]),
            filter_name: "Windows ISO (*.iso)".into(),
            filter_pattern: "*.iso".into(),
        };
        let Some(ref picker) = self.iso_picker else {
            return Ok(String::new());
        };
        picker(&opts)
    }

    /// R03: `SecureVMSetMedia` (`app_securevm.go:100`).
    pub fn secure_vm_set_media(
        &self,
        ctx: &Ctx,
        iso: &str,
        edition: &str,
        key: &str,
    ) -> Result<(), String> {
        self.secure_vm_set_media_for(ctx, &InstanceId::DEFAULT, iso, edition, key)
    }

    pub fn secure_vm_set_media_for(
        &self,
        ctx: &Ctx,
        id: &InstanceId,
        iso: &str,
        edition: &str,
        key: &str,
    ) -> Result<(), String> {
        self.engine_for(id)?.set_media(ctx, iso, edition, key)
    }

    /// R04: `SecureVMInstall` (`app_securevm.go:113`).
    pub fn secure_vm_install(&self, ctx: &Ctx) -> Result<(), String> {
        self.secure_vm_install_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_install_for(&self, ctx: &Ctx, id: &InstanceId) -> Result<(), String> {
        let e = self.engine_for(id)?;
        let progress = |step: &str, frac: f64| self.emit_progress(step, frac);
        e.install(ctx, &progress)
    }

    /// R05: `SecureVMVerify` (`app_securevm.go:122`).
    pub fn secure_vm_verify(&self, ctx: &Ctx) -> Result<Proof, String> {
        self.secure_vm_verify_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_verify_for(&self, ctx: &Ctx, id: &InstanceId) -> Result<Proof, String> {
        let e = self.engine_for(id)?;
        let progress = |step: &str, frac: f64| self.emit_progress(step, frac);
        e.verify(ctx, &progress)
    }

    /// R06: `SecureVMUndo` (`app_securevm.go:131`).
    /// If `undo` returns an error AND `removed + kept + left > 0`, returns `Ok(res)`
    /// so the UI displays what is left instead of hiding it behind an error.
    pub fn secure_vm_undo(&self, ctx: &Ctx) -> Result<RemoveResult, String> {
        self.secure_vm_undo_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_undo_for(&self, ctx: &Ctx, id: &InstanceId) -> Result<RemoveResult, String> {
        let e = self.engine_for(id)?;
        let progress = |step: &str, frac: f64| self.emit_progress(step, frac);
        let (res, err) = e.undo(ctx, &progress);
        let count = res.removed.as_ref().map_or(0, Vec::len)
            + res.kept.as_ref().map_or(0, Vec::len)
            + res.left.as_ref().map_or(0, Vec::len);
        match err {
            Err(_) if count > 0 => Ok(res),
            Err(e) => Err(e),
            Ok(()) => Ok(res),
        }
    }

    /// R07: `SecureVMPlace` (`app_securevm.go:148-189`).
    pub fn secure_vm_place(&self, ctx: &Ctx, slug: &str, where_: &str) -> Result<(), String> {
        self.secure_vm_place_for(ctx, &InstanceId::DEFAULT, slug, where_)
    }

    pub fn secure_vm_place_for(
        &self,
        ctx: &Ctx,
        id: &InstanceId,
        slug: &str,
        where_: &str,
    ) -> Result<(), String> {
        let e = self.engine_for(id)?;
        let p = Placement::parse_action(where_)?;
        let _guard = self
            .place_mu
            .lock()
            .map_err(|_| "placement lock poisoned".to_owned())?;
        let progress = |step: &str, frac: f64| self.emit_progress(step, frac);

        if self.platform == "linux" {
            // Linux never stops or starts the host copy: a host copy refuses
            // placement, and Host only takes the guest's copy out.
            return e.place(ctx, slug, p, &progress).map_err(|e| e.to_string());
        }

        let here = self.host_control.deployed_here(slug);
        if here && p == Placement::Vm {
            self.host_control.stop_service(slug)?;
        }
        if let Err(err) = e.place(ctx, slug, p, &progress) {
            if here
                && p == Placement::Vm
                && !err.is_may_still_run()
                && let Err(serr) = self.host_control.start_service(slug)
            {
                return Err(format!("{err}\n{serr}"));
            }
            return Err(err.to_string());
        }
        if here && p == Placement::Host {
            self.host_control.start_service(slug)?;
        }
        Ok(())
    }

    /// R08: `SecureVMUndoPlan` (`app_securevm.go:193`).
    pub fn secure_vm_undo_plan(&self, ctx: &Ctx) -> Result<UndoPlan, String> {
        self.secure_vm_undo_plan_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_undo_plan_for(&self, ctx: &Ctx, id: &InstanceId) -> Result<UndoPlan, String> {
        self.engine_for(id)?.undo_plan(ctx)
    }

    /// R09: `SecureVMOpenScreen` (`app_securevm.go:206`).
    pub fn secure_vm_open_screen(&self, ctx: &Ctx, slug: &str) -> Result<(), String> {
        self.secure_vm_open_screen_for(ctx, &InstanceId::DEFAULT, slug)
    }

    pub fn secure_vm_open_screen_for(
        &self,
        ctx: &Ctx,
        id: &InstanceId,
        slug: &str,
    ) -> Result<(), String> {
        self.engine_for(id)?.open_screen(ctx, slug)
    }

    /// R10: `SecureVMStart` (`app_securevm.go:215`).
    pub fn secure_vm_start(&self, ctx: &Ctx) -> Result<(), String> {
        self.secure_vm_start_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_start_for(&self, ctx: &Ctx, id: &InstanceId) -> Result<(), String> {
        self.engine_for(id)?.start(ctx)
    }

    /// R11: `SecureVMStop` (`app_securevm.go:224`).
    pub fn secure_vm_stop(&self, ctx: &Ctx) -> Result<(), String> {
        self.secure_vm_stop_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_stop_for(&self, ctx: &Ctx, id: &InstanceId) -> Result<(), String> {
        self.engine_for(id)?.stop(ctx)
    }

    /// R12: `SecureVMRemoveHostCopies` (`securevm_sweep.go:887`). Once every
    /// copy is gone it runs Install again, so the page shows the next step.
    pub fn secure_vm_remove_host_copies(&self, ctx: &Ctx) -> Result<Vec<String>, String> {
        self.secure_vm_remove_host_copies_for(ctx, &InstanceId::DEFAULT)
    }

    pub fn secure_vm_remove_host_copies_for(
        &self,
        ctx: &Ctx,
        id: &InstanceId,
    ) -> Result<Vec<String>, String> {
        // One engine for both steps, whatever is registered in between.
        let e = self.engine_for(id)?;
        let removed = e.remove_host_copies(ctx)?;
        // The sweep has released its service locks by now.
        let progress = |step: &str, frac: f64| self.emit_progress(step, frac);
        e.install(ctx, &progress)?;
        Ok(removed)
    }
}

//! App-side Windows Secure VM engine (`internal/winvm/engine.go`), implementing
//! `cashpilot_desktop_app::securevm::SecureVmEngine` for rows R01–R11 on Windows,
//! keyed by [`InstanceId`] (`InstanceId::DEFAULT` maps to `CashPilot-VM`).

use crate::build::{INSTALL_HAS_VM, INSTALL_STAGE_FILE, PRODUCT_KEY_RE, PROOF_FILE};
use crate::guard::GUARD_INTERVAL;
use crate::host::{WimImage, is_valid_edition, pick_image};
use crate::names::{Names, instance_names};
use crate::types::{
    DEFAULT_GUEST_MEMORY, FENCE_CUT, FENCE_HELD, FENCE_REPROVE, FENCE_UNPROVEN, GIB, LOCK_FILE,
    NET_ABSENT, PLAN_FILE, STATUS_FILE, WIN_PATH_RE, read_status,
};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    PlaceError, Placement, ProgressFn, SecureVmCost, SecureVmEngine, SecureVmStatus,
};
use cashpilot_securevm_core::types::{Proof, RemoveResult};
use cashpilot_securevm_core::{Clock, Ctx, InstanceId, SystemClock};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// engine.go:115 `statusStale` = 5 * GuardInterval.
pub const STATUS_STALE: Duration = Duration::from_secs(5 * GUARD_INTERVAL.as_secs());

/// engine.go:119 `windowsCost`.
pub fn windows_cost() -> SecureVmCost {
    SecureVmCost {
        memory_gb: (DEFAULT_GUEST_MEMORY as f64) / (GIB as f64),
        cores: 2.0,
        disk_gb: 128.0,
        download_gb: 7.8,
    }
}

/// Host eligibility verdict from `desktop-winsetup` (`host_check.go`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostVerdict {
    pub eligible: bool,
    pub reason: String,
}

/// Validated Windows installation media kept in memory until Install (`engine.go:84`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Media {
    pub iso: String,
    pub edition: String,
    pub product_key: String,
    pub image_index: i32,
}

pub type ImagesFn = Box<dyn Fn(&Ctx, &str) -> Result<Vec<WimImage>, String> + Send + Sync>;
pub type HostCheckFn = Box<dyn Fn() -> HostVerdict + Send + Sync>;
pub type ConsoleFn = Box<dyn Fn(&Ctx, &str) -> Result<(), String> + Send + Sync>;
pub type ActionFn = Box<dyn Fn(&Ctx, &Media, &ProgressFn<'_>) -> Result<(), String> + Send + Sync>;
pub type VerifyFn = Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> Result<Proof, String> + Send + Sync>;
pub type UndoFn =
    Box<dyn Fn(&Ctx, &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) + Send + Sync>;

struct EngineState {
    busy: String,
    step: String,
    fraction: f64,
    last_err: String,
    media: Option<Media>,
}

/// App-side Windows Secure VM engine (`internal/winvm/engine.go`).
pub struct WinVmEngine {
    instance_id: InstanceId,
    names: Names,
    dir: PathBuf,
    locale: String,
    clock: Box<dyn Clock + Send + Sync>,
    images: ImagesFn,
    host_check: HostCheckFn,
    console: ConsoleFn,
    on_install: Option<ActionFn>,
    on_verify: Option<VerifyFn>,
    on_undo: Option<UndoFn>,
    state: Mutex<EngineState>,
}

impl WinVmEngine {
    pub fn new(
        instance_id: InstanceId,
        dir: Option<PathBuf>,
        images: ImagesFn,
        host_check: HostCheckFn,
        console: ConsoleFn,
    ) -> Self {
        let names = instance_names(&instance_id);
        let dir = dir.unwrap_or_else(|| PathBuf::from(&names.data_dir));
        Self {
            instance_id,
            names,
            dir,
            locale: "en".into(),
            clock: Box::new(SystemClock),
            images,
            host_check,
            console,
            on_install: None,
            on_verify: None,
            on_undo: None,
            state: Mutex::new(EngineState {
                busy: String::new(),
                step: String::new(),
                fraction: -1.0,
                last_err: String::new(),
                media: None,
            }),
        }
    }

    pub fn with_clock(mut self, clock: Box<dyn Clock + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = locale.into();
        self
    }

    pub fn with_hooks(
        mut self,
        on_install: ActionFn,
        on_verify: VerifyFn,
        on_undo: UndoFn,
    ) -> Self {
        self.on_install = Some(on_install);
        self.on_verify = Some(on_verify);
        self.on_undo = Some(on_undo);
        self
    }

    pub fn names(&self) -> &Names {
        &self.names
    }

    pub fn media(&self) -> Option<Media> {
        self.state.lock().ok().and_then(|s| s.media.clone())
    }

    fn exists(&self, rel: &str) -> bool {
        std::fs::symlink_metadata(self.dir.join(rel)).is_ok()
    }

    fn read_proof(&self) -> Option<Proof> {
        let raw = std::fs::read(self.dir.join(PROOF_FILE)).ok()?;
        serde_json::from_slice(&raw).ok()
    }

    fn install_media(&self, planned: bool) -> (bool, bool) {
        if !planned {
            return (true, true);
        }
        let stage = std::fs::read_to_string(self.dir.join(INSTALL_STAGE_FILE)).unwrap_or_default();
        if stage == INSTALL_HAS_VM {
            (false, false)
        } else {
            (true, true)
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

impl SecureVmEngine for WinVmEngine {
    fn instance_id(&self) -> InstanceId {
        self.instance_id.clone()
    }

    /// engine.go:186 `Status`.
    fn status(&self, _ctx: &Ctx) -> SecureVmStatus {
        let mut st = SecureVmStatus {
            platform: "windows".into(),
            available: true,
            network: NET_ABSENT.into(),
            fence: FENCE_UNPROVEN.into(),
            fraction: -1.0,
            cost: windows_cost(),
            ..SecureVmStatus::default()
        };

        let media_set = if let Ok(s) = self.state.lock() {
            st.busy = s.busy.clone();
            st.step = s.step.clone();
            st.fraction = s.fraction;
            st.last_error = s.last_err.clone();
            s.media.is_some()
        } else {
            false
        };

        let planned = self.exists(PLAN_FILE);
        let (editable, required) = self.install_media(planned);
        st.media_editable = editable;
        st.needs_media = required && !media_set;

        let proof = self.read_proof();
        if !planned {
            let v = (self.host_check)();
            if !v.eligible {
                st.available = false;
                st.unavailable = v.reason;
            }
            st.leftovers = self.exists("guard/CashPilot-guard.exe");
            return st;
        }

        st.installed = proof.is_some() && !required;
        st.leftovers = !st.installed;
        if st.installed {
            st.proof = proof;
        }
        st.proving = self.exists(LOCK_FILE);

        let status_path = self.dir.join(STATUS_FILE);
        match read_status(&status_path) {
            Err(_) => {
                st.reason = "The guard has not reported status yet.".into();
            }
            Ok(s) => {
                let read_only = s.read_only();
                st.network = s.network;
                st.fence = s.fence;
                st.reason = s.reason;
                st.proved_at = s.proved_at;
                st.blocked = s.blocked;
                st.blocked_since = s.blocked_since;
                if let Some(cs) = s.changes
                    && !cs.is_empty()
                {
                    st.changes = Some(
                        cs.into_iter()
                            .map(|c| format!("{}: want {}, got {}", c.field, c.want, c.got))
                            .collect(),
                    );
                }
                if let Some(written) = s.written_at.0 {
                    let age = (self.clock.now().with_timezone(&chrono::Utc)
                        - written.with_timezone(&chrono::Utc))
                    .to_std()
                    .unwrap_or_default();
                    if age > STATUS_STALE && !st.proving {
                        st.hint = "The Secure VM guard status is stale.".into();
                    }
                }
                if read_only {
                    st.update_needed = true;
                }
            }
        }
        let _ = (FENCE_CUT, FENCE_HELD, FENCE_REPROVE);
        st
    }

    /// engine.go:131 `SetMedia`.
    fn set_media(&self, ctx: &Ctx, iso: &str, edition: &str, key: &str) -> Result<(), String> {
        let key = key.trim().to_ascii_uppercase();
        let iso = iso.trim();
        if !WIN_PATH_RE.is_match(iso)
            || iso.contains("..")
            || !iso.to_ascii_lowercase().ends_with(".iso")
        {
            return Err(i18n::t(&self.locale, "go.winvm.engine.badISO", &[]));
        }
        if !PRODUCT_KEY_RE.is_match(&key) {
            return Err(i18n::t(&self.locale, "go.winvm.engine.badKey", &[]));
        }
        if !is_valid_edition(edition) {
            return Err(i18n::t(&self.locale, "go.winvm.engine.noEdition", &[]));
        }
        let images = (self.images)(ctx, iso)
            .map_err(|e| i18n::t(&self.locale, "go.winvm.engine.readISO", &[("error", &e)]))?;
        let idx = pick_image(&images, edition)
            .map_err(|_| i18n::t(&self.locale, "go.winvm.engine.noEdition", &[]))?;
        let mut s = self.state.lock().map_err(|_| "lock poisoned".to_owned())?;
        s.media = Some(Media {
            iso: iso.to_owned(),
            edition: edition.to_owned(),
            product_key: key,
            image_index: idx,
        });
        Ok(())
    }

    fn install(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<(), String> {
        self.begin("install")?;
        let media = self.media().ok_or_else(|| {
            let e = i18n::t(&self.locale, "go.winvm.engine.badISO", &[]);
            self.finish(Some(&e));
            e
        })?;
        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let res = match &self.on_install {
            Some(f) => f(ctx, &media, &tee),
            None => Err(crate::cli::ERR_UNSUPPORTED.into()),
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
            None => Err(crate::cli::ERR_UNSUPPORTED.into()),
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
                Err(crate::cli::ERR_UNSUPPORTED.into()),
            ),
        };
        self.finish(err.as_ref().err().map(String::as_str));
        (res, err)
    }

    fn place(
        &self,
        _ctx: &Ctx,
        _slug: &str,
        _where_: Placement,
        _progress: &ProgressFn<'_>,
    ) -> Result<(), PlaceError> {
        // engine.go:33: Phase 2a Windows earners are installed by hand in the VM window.
        Err(PlaceError::Other(i18n::t(
            &self.locale,
            "go.securevm.unavailable",
            &[],
        )))
    }

    fn open_screen(&self, ctx: &Ctx, _slug: &str) -> Result<(), String> {
        (self.console)(ctx, &self.names.vm)
    }

    fn start(&self, _ctx: &Ctx) -> Result<(), String> {
        // Guard alone starts the Windows Secure VM (`engine.go:34`).
        let path = self.dir.join(crate::types::PREFS_FILE);
        let mut prefs = crate::types::load_prefs(&self.dir).unwrap_or_default();
        prefs.keep_off = false;
        let mut text = cashpilot_securevm_core::gojson::marshal_indent(&prefs)?;
        text.push('\n');
        cashpilot_securevm_core::gojson::write_atomic(&path, text.as_bytes(), 0o644)
    }

    fn stop(&self, _ctx: &Ctx) -> Result<(), String> {
        let path = self.dir.join(crate::types::PREFS_FILE);
        let mut prefs = crate::types::load_prefs(&self.dir).unwrap_or_default();
        prefs.keep_off = true;
        let mut text = cashpilot_securevm_core::gojson::marshal_indent(&prefs)?;
        text.push('\n');
        cashpilot_securevm_core::gojson::write_atomic(&path, text.as_bytes(), 0o644)
    }
}

/// Ensure a data directory exists (used by tests & callers).
pub fn ensure_dir(p: &Path) -> Result<(), String> {
    std::fs::create_dir_all(p).map_err(|e| e.to_string())
}

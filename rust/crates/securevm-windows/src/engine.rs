//! App-side Windows Secure VM engine (`internal/winvm/engine.go`), implementing
//! `cashpilot_desktop_app::securevm::SecureVmEngine` for rows R01–R11 on Windows,
//! keyed by [`InstanceId`] (`InstanceId::DEFAULT` maps to `CashPilot-VM`).

use crate::build::{
    ERR_PROOF_FAILED, INSTALL_HAS_VM, INSTALL_NEEDS_VM, INSTALL_STAGE_FILE, PRODUCT_KEY_RE,
    SETUP_PARAMS_VERSION, SetupParams, parse_setup_params, random_hex,
};
use crate::cli::{ERR_UNSUPPORTED, VM_EXIT_PROOF_FAILED};
use crate::elevate::{
    AdminPrompt, Bootstrap, EXIT_CANCELLED, RoleError, RoleLauncher, SecureVmStub,
    remove_bootstrap, setup_bootstrap, sha256_hex,
};
use crate::guard::GUARD_INTERVAL;
use crate::host::{WimImage, is_valid_edition, pick_image};
use crate::inspect::{REMOVE_LOG_FILE, SETUP_LOG_FILE};
use crate::names::{Names, instance_names};
use crate::passwords::SecureVmPasswords;
use crate::proof::{PROOF_FILE, ProofDoc, read_proof_doc};
use crate::types::{
    DEFAULT_GUEST_MEMORY, FENCE_HELD, FENCE_UNPROVEN, GIB, LOCK_FILE, MAX_PLAN_BYTES, NET_ABSENT,
    PLAN_FILE, STATUS_FILE, is_win_path, load_plan, read_capped, read_status,
};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    PlaceError, Placement, ProgressFn, SecureVmCost, SecureVmEngine, SecureVmStatus,
};
use cashpilot_desktop_app::traits::keychain::{Keychain, OsKeychainEngine};
use cashpilot_securevm_core::types::{FENCE_UNKNOWN, NET_UNKNOWN, Proof, RemoveResult, push};
use cashpilot_securevm_core::{Clock, Ctx, InstanceId, SystemClock};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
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
#[derive(Clone, Eq, PartialEq)]
pub struct Media {
    pub iso: String,
    pub edition: String,
    pub product_key: String,
    pub image_index: i32,
}
/// Leaves out the product key.
impl std::fmt::Debug for Media {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Media")
            .field("iso", &self.iso)
            .field("edition", &self.edition)
            .field("image_index", &self.image_index)
            .finish_non_exhaustive()
    }
}

pub type ImagesFn = Box<dyn Fn(&Ctx, &str) -> Result<Vec<WimImage>, String> + Send + Sync>;
pub type HostCheckFn = Box<dyn Fn() -> HostVerdict + Send + Sync>;
pub type ConsoleFn = Box<dyn Fn(&Ctx, &str) -> Result<(), String> + Send + Sync>;

/// What Install, Verify and Undo work with (`engine.go` `EngineDeps`).
pub struct Roles {
    /// This app's executable; setup copies it into the guard folder.
    pub exe: PathBuf,
    /// Where the bootstrap and the params file wait for the admin step. Each
    /// action uses a fresh private folder in it and deletes it.
    pub temp_dir: PathBuf,
    /// Keeps the guest accounts' passwords between actions.
    pub keychain: Box<dyn Keychain>,
    /// Runs the elevated role behind one admin prompt.
    pub launcher: Box<dyn RoleLauncher>,
    /// How often a running action reads its role's log.
    pub poll: Duration,
}

impl Roles {
    /// engine_windows.go `NewEngine`: this executable, the OS keychain and the
    /// Windows admin prompt.
    pub fn product() -> Result<Self, String> {
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|e| e.to_string())?;
        // Windows writes a canonical path as `\\?\C:\...`, which the stub refuses.
        let exe = match exe.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
            Some(p) => PathBuf::from(p),
            None => exe,
        };
        Ok(Self {
            exe,
            temp_dir: std::env::temp_dir(),
            keychain: Box::new(OsKeychainEngine),
            launcher: Box::new(AdminPrompt),
            poll: Duration::from_secs(3),
        })
    }
}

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
    roles: Option<Roles>,
    state: Mutex<EngineState>,
}

impl WinVmEngine {
    /// The app's engine: [`Self::new`] with the real admin step.
    pub fn product(
        instance_id: InstanceId,
        images: ImagesFn,
        host_check: HostCheckFn,
        console: ConsoleFn,
    ) -> Result<Self, String> {
        Ok(Self::new(instance_id, None, images, host_check, console).with_roles(Roles::product()?))
    }

    /// An engine that only reads: without [`Self::with_roles`], Install,
    /// Verify and Undo refuse.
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
            roles: None,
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

    pub fn with_roles(mut self, roles: Roles) -> Self {
        self.roles = Some(roles);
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

    /// Reads Go's `proof.json` (`ProofDoc` with `version`/`reason`/`steps`) and maps to UI `Proof`.
    fn read_proof(&self) -> Option<Proof> {
        read_proof_doc(&self.dir.join(PROOF_FILE))
            .ok()
            .map(|d| d.to_ui_proof())
    }

    /// engine.go `installMedia`: whether the user can edit media and whether
    /// setup requires it. The app can read the stage without opening its
    /// private plan.
    fn install_media(&self, planned: bool) -> (bool, bool) {
        if !planned {
            return (true, true);
        }
        let stage = read_capped(&self.dir.join(INSTALL_STAGE_FILE), 16).unwrap_or_default();
        if stage == INSTALL_NEEDS_VM.as_bytes() {
            return (true, true);
        }
        if stage == INSTALL_HAS_VM.as_bytes() {
            return (false, false);
        }
        // Previous installs did not publish a stage. If their plan is private
        // and there is no proof yet, allow media on retry without requiring it.
        let plan = read_capped(&self.dir.join(PLAN_FILE), MAX_PLAN_BYTES)
            .map_err(|e| e.to_string())
            .and_then(|raw| load_plan(&raw));
        match plan {
            Ok(p) => (p.vm_id.is_empty(), p.vm_id.is_empty()),
            Err(_) => (!self.exists(PROOF_FILE), false),
        }
    }

    fn text(&self, key: &str, args: &[(&str, &str)]) -> String {
        i18n::t(&self.locale, key, args)
    }

    /// engine.go `passwords`: the kept guest passwords, or new ones, kept.
    fn passwords(&self, roles: &Roles) -> Result<(String, String), String> {
        let store = SecureVmPasswords::new(&*roles.keychain, &self.instance_id);
        let (admin, earner) = store.get()?;
        if !admin.is_empty() && !earner.is_empty() {
            return Ok((admin, earner));
        }
        let (admin, earner) = (new_password()?, new_password()?);
        store.set(&admin, &earner)?;
        Ok((admin, earner))
    }

    /// engine.go `runSetup`: setup.ps1 behind one admin prompt. `media` is
    /// `None` for a repair. Success is a green proof that this run wrote.
    fn run_setup(
        &self,
        ctx: &Ctx,
        media: Option<&Media>,
        progress: &ProgressFn<'_>,
    ) -> Result<Proof, String> {
        let roles = self.roles.as_ref().ok_or(ERR_UNSUPPORTED)?;
        let (admin_password, earner_password) = self.passwords(roles)?;
        let mut sp = SetupParams {
            version: SETUP_PARAMS_VERSION,
            admin_password,
            earner_password,
            user_sid: roles.launcher.user_sid()?,
            // The install screen says the network this PC is on now becomes the
            // one the VM earns on; a metered one is never approved.
            approve_network: true,
            ..SetupParams::default()
        };
        if let Some(m) = media {
            sp.iso = m.iso.clone();
            sp.image_index = m.image_index;
            sp.product_key = m.product_key.clone();
        }
        let raw = serde_json::to_vec(&sp).map_err(|e| e.to_string())?;
        parse_setup_params(&raw)?;
        let proof = self.dir.join(PROOF_FILE);
        let before = read_proof_doc(&proof).ok();
        self.elevate(ctx, roles, &setup_bootstrap(), Some(&raw), progress)?;
        let after = read_proof_doc(&proof)
            .map_err(|e| format!("setup ended, but its proof cannot be read: {e}"))?;
        self.accept_proof(before.as_ref(), &after)
    }

    /// Setup ends with 0 only after a green proof, so any other file means the
    /// fence is not proven, whatever the exit code said.
    fn accept_proof(&self, before: Option<&ProofDoc>, after: &ProofDoc) -> Result<Proof, String> {
        if before == Some(after) {
            return Err("setup ended, but it wrote no new proof".into());
        }
        if !after.green {
            return Err(self.proof_failed());
        }
        Ok(after.to_ui_proof())
    }

    fn proof_failed(&self) -> String {
        format!(
            "{}: {ERR_PROOF_FAILED}",
            self.text("go.winvm.engine.proofFailed", &[])
        )
    }

    /// engine.go `elevate`: writes the bootstrap (and the params) to a private
    /// temporary folder, runs the stub behind the admin prompt, and shows the
    /// role's log while it runs.
    fn elevate(
        &self,
        ctx: &Ctx,
        roles: &Roles,
        script: &Bootstrap,
        params: Option<&[u8]>,
        progress: &ProgressFn<'_>,
    ) -> Result<(), String> {
        let exe_hash = file_sha256(&roles.exe)?;
        let folder = PrivateFolder::new(&roles.temp_dir)?;
        let (task_path, task_name) = split_task(&self.names.guard_task);
        let mut args = vec![
            ("Exe", path_text(&roles.exe)?),
            ("ExeHash", exe_hash),
            ("DataDir", self.names.data_dir.clone()),
            ("TaskPath", task_path.to_owned()),
            ("TaskName", task_name.to_owned()),
        ];
        let mut log = REMOVE_LOG_FILE;
        if let Some(raw) = params {
            log = SETUP_LOG_FILE;
            args.push(("Params", folder.write("params.json", raw)?));
            args.push(("ParamsHash", sha256_hex(raw)));
        }
        let stub = SecureVmStub {
            data_dir: self.names.data_dir.clone(),
            script: folder.write(script.name, script.text.as_bytes())?,
            script_name: script.name.to_owned(),
            script_sha256: script.sha256.clone(),
            args,
        };
        let path = self.dir.join(log);
        let start = std::fs::metadata(&path).map_or(0, |m| m.len());
        let ended = std::thread::scope(|s| {
            // Dropping `running` ends the reader, also when the launcher panics.
            let (running, stop) = mpsc::channel::<()>();
            let path = &path;
            s.spawn(move || {
                while stop.recv_timeout(roles.poll) == Err(mpsc::RecvTimeoutError::Timeout) {
                    let line = last_line(path, start);
                    if !line.is_empty() {
                        progress(&line, -1.0);
                    }
                }
            });
            let ended = roles.launcher.run(ctx, &stub);
            drop(running);
            ended
        });
        // engine.go `elevatedError`.
        ended.map_err(|e| match e {
            RoleError::Exit(EXIT_CANCELLED) => self.text("go.winvm.outcome.cancelled", &[]),
            RoleError::Exit(c) if c == VM_EXIT_PROOF_FAILED as u32 => self.proof_failed(),
            RoleError::Exit(c) => self.text(
                "go.winvm.engine.failed",
                &[("code", &c.to_string()), ("log", log)],
            ),
            RoleError::Other(e) => e,
        })
    }

    /// engine.go `Undo`, inside its busy guard.
    fn run_remove(
        &self,
        ctx: &Ctx,
        progress: &ProgressFn<'_>,
    ) -> (RemoveResult, Result<(), String>) {
        let Some(roles) = &self.roles else {
            return (RemoveResult::default(), Err(ERR_UNSUPPORTED.into()));
        };
        if let Err(e) = self.elevate(ctx, roles, &remove_bootstrap(), None, progress) {
            // Remove writes remove.log only when it did not finish.
            return (self.remove_report(), Err(e));
        }
        if self.exists(PLAN_FILE) {
            // Remove also ends with 0 when it keeps something on purpose, and
            // then it keeps its plan. The VM may still be there, so its
            // passwords stay too, and the report says what is left.
            let report = self.remove_report();
            let unread = report == RemoveResult::default();
            let end = if unread {
                Err("Remove VM did not finish; run it again".into())
            } else {
                Ok(())
            };
            return (report, end);
        }
        // A Remove that finished writes no report, so the two things it always
        // leaves on purpose are named here.
        let mut res = RemoveResult::default();
        push(
            &mut res.removed,
            self.text("go.winvm.engine.removedAll", &[]),
        );
        push(&mut res.kept, self.text("go.winvm.engine.keptByHand", &[]));
        let store = SecureVmPasswords::new(&*roles.keychain, &self.instance_id);
        (res, store.delete())
    }

    /// engine.go `removeReport`: the last block of remove.log.
    fn remove_report(&self) -> RemoveResult {
        let mut res = RemoveResult::default();
        let raw = read_capped(&self.dir.join(REMOVE_LOG_FILE), 1 << 20).unwrap_or_default();
        let text = String::from_utf8_lossy(&raw);
        let block = text.rfind(" remove:\n").map_or(&*text, |i| &text[i..]);
        for l in block.lines() {
            if let Some(x) = l.strip_prefix("removed: ") {
                push(&mut res.removed, x);
            } else if let Some(x) = l.strip_prefix("kept: ") {
                push(&mut res.kept, x);
            } else if let Some(x) = l.strip_prefix("left: ") {
                push(&mut res.left, x);
            }
        }
        res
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

    /// engine.go:186 `Status`: maps stale or read-only guard status to `unknown`
    /// so stale data is never shown as held.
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
                st.network = NET_UNKNOWN.into();
                st.fence = FENCE_UNKNOWN.into();
                st.reason = "The guard has not reported status yet.".into();
            }
            Ok(s) => {
                let read_only = s.read_only();
                // The proof lock does not make an old reading current. No
                // timestamp, or one from the future, proves nothing either.
                let stale = s.written_at.0.is_none_or(|written| {
                    let age = self.clock.now().signed_duration_since(written);
                    age.abs().to_std().map_or(true, |a| a > STATUS_STALE)
                });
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
                if read_only {
                    st.update_needed = true;
                    st.network = NET_UNKNOWN.into();
                    st.fence = FENCE_UNKNOWN.into();
                    st.reason =
                        "The Secure VM guard uses a newer status format. Run Repair.".into();
                } else if stale {
                    st.network = NET_UNKNOWN.into();
                    st.fence = FENCE_UNKNOWN.into();
                    st.reason = "The Secure VM guard has not reported recently.".into();
                } else {
                    st.network = s.network;
                    st.fence = s.fence;
                    st.reason = s.reason;
                    // A fence nobody proved is never shown as held.
                    if st.fence == FENCE_HELD && !st.proof.as_ref().is_some_and(|p| p.green) {
                        st.fence = FENCE_UNPROVEN.into();
                    }
                }
            }
        }
        st
    }

    /// engine.go:131 `SetMedia`.
    fn set_media(&self, ctx: &Ctx, iso: &str, edition: &str, key: &str) -> Result<(), String> {
        let key = key.trim().to_ascii_uppercase();
        let iso = iso.trim();
        if !is_win_path(iso) || !iso.to_ascii_lowercase().ends_with(".iso") {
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

    /// engine.go:309 `Install`: builds the VM, or finishes or repairs the one
    /// there is, and proves its fence. A recorded VM is repaired without media.
    fn install(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<(), String> {
        self.begin("install")?;
        let (editable, required) = self.install_media(self.exists(PLAN_FILE));
        let media = self.media();
        let res = if required && media.is_none() {
            Err(self.text("go.winvm.engine.needsMedia", &[]))
        } else {
            let tee = |step: &str, frac: f64| {
                self.update_step(step, frac);
                progress(step, frac);
            };
            self.run_setup(ctx, media.as_ref().filter(|_| editable), &tee)
        };
        if res.is_ok()
            && let Ok(mut s) = self.state.lock()
        {
            s.media = None;
        }
        self.finish(res.as_ref().err().map(String::as_str));
        res.map(drop)
    }

    /// engine.go:335 `Verify`: runs setup again on the VM there is, which keeps
    /// every object and proves the fence afresh.
    fn verify(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<Proof, String> {
        self.begin("verify")?;
        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let res = if self.exists(PLAN_FILE) {
            self.run_setup(ctx, None, &tee)
        } else {
            Err(self.text("securevm.network.absent", &[]))
        };
        self.finish(res.as_ref().err().map(String::as_str));
        res
    }

    /// engine.go:500 `Undo`.
    fn undo(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) {
        if let Err(e) = self.begin("undo") {
            return (RemoveResult::default(), Err(e));
        }
        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let (res, err) = self.run_remove(ctx, &tee);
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
        Err(PlaceError::Other(i18n::t(
            &self.locale,
            "go.securevm.unavailable",
            &[],
        )))
    }

    /// engine.go:550 `OpenScreen`: refuses when no plan exists.
    fn open_screen(&self, ctx: &Ctx, _slug: &str) -> Result<(), String> {
        if !self.exists(PLAN_FILE) {
            return Err(i18n::t(&self.locale, "go.securevm.unavailable", &[]));
        }
        (self.console)(ctx, &self.names.vm)
    }

    /// engine.go:560 `Start`: refused on Windows because the SYSTEM guard alone starts the VM.
    fn start(&self, _ctx: &Ctx) -> Result<(), String> {
        Err(i18n::t(&self.locale, "go.securevm.unavailable", &[]))
    }

    /// engine.go:565 `Stop`: refused on Windows because the SYSTEM guard manages power state.
    fn stop(&self, _ctx: &Ctx) -> Result<(), String> {
        Err(i18n::t(&self.locale, "go.securevm.unavailable", &[]))
    }
}

/// A folder in the user's temporary folder for one action. The params in it
/// hold the product key and the guest passwords, so it goes when this does.
struct PrivateFolder(PathBuf);

impl PrivateFolder {
    fn new(parent: &Path) -> Result<Self, String> {
        let dir = parent.join(format!("cashpilot-vm-{}", random_hex(8)?));
        #[cfg(unix)]
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let made = std::fs::create_dir(&dir);
        made.map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Self(dir))
    }

    /// Writes a new file and returns its path.
    fn write(&self, name: &str, body: &[u8]) -> Result<String, String> {
        let path = self.0.join(name);
        std::fs::File::create_new(&path)
            .and_then(|mut f| f.write_all(body))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        path_text(&path)
    }
}

impl Drop for PrivateFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn path_text(p: &Path) -> Result<String, String> {
    p.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{} is not valid Unicode", p.display()))
}

/// engine.go `fileSHA256`.
fn file_sha256(path: &Path) -> Result<String, String> {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    std::fs::File::open(path)
        .and_then(|mut f| std::io::copy(&mut f, &mut h))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(hex::encode_upper(h.finalize()))
}

/// engine.go `splitTask`: `\CashPilot\VMGuard` as its path and name.
fn split_task(task: &str) -> (&str, &str) {
    task.split_at(task.rfind('\\').map_or(0, |i| i + 1))
}

/// engine.go `lastLine`: the last non-empty line written to `path` after
/// `offset`, without the log's timestamp.
fn last_line(path: &Path, offset: u64) -> String {
    let mut raw = Vec::new();
    let read = std::fs::File::open(path).and_then(|mut f| {
        f.seek(SeekFrom::Start(offset))?;
        f.take(1 << 20).read_to_end(&mut raw)
    });
    if read.is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&raw);
    let last = text.lines().map(str::trim).rfind(|l| !l.is_empty());
    let last = last.unwrap_or_default();
    let b = last.as_bytes();
    // "2006/01/02 15:04:05 message".
    if b.len() > 20 && b[4] == b'/' && b[13] == b':' {
        return last.get(20..).unwrap_or(last).to_owned();
    }
    last.to_owned()
}

/// engine.go `newPassword`: 32 random letters and digits, none of which the
/// answer file or PowerShell would treat specially.
fn new_password() -> Result<String, String> {
    const CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    // Bytes past the last whole multiple would favour the first letters.
    let limit = 256 - 256 % CHARS.len();
    let mut out = String::new();
    while out.len() < 32 {
        let mut buf = [0u8; 32];
        getrandom::fill(&mut buf).map_err(|e| format!("randomness: {e}"))?;
        for b in buf {
            if usize::from(b) < limit && out.len() < 32 {
                out.push(char::from(CHARS[usize::from(b) % CHARS.len()]));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{NET_CONNECTED, STATUS_VERSION, Status};
    use cashpilot_desktop_app::traits::FakeKeychain;
    use cashpilot_securevm_core::{FakeClock, GoTime};
    use std::sync::Arc;

    const SID: &str = "S-1-5-21-1000-2000-3000-1001";
    type Act = Box<dyn Fn(&SecureVmStub) -> Result<(), RoleError> + Send + Sync>;

    /// An admin step that checks what it was handed, as the stub does, and
    /// then does what the test says.
    struct FakePrompt {
        sid: String,
        runs: Mutex<Vec<(SecureVmStub, Option<SetupParams>)>>,
        act: Act,
    }

    impl RoleLauncher for Arc<FakePrompt> {
        fn user_sid(&self) -> Result<String, String> {
            Ok(self.sid.clone())
        }
        fn run(&self, _: &Ctx, stub: &SecureVmStub) -> Result<(), RoleError> {
            let hash = |p: &str| file_sha256(Path::new(p)).unwrap();
            assert_eq!(hash(&stub.script), stub.script_sha256);
            assert_eq!(hash(&arg(stub, "Exe")), arg(stub, "ExeHash"));
            let params = (stub.script_name == "setup.ps1").then(|| {
                let path = arg(stub, "Params");
                assert_eq!(hash(&path), arg(stub, "ParamsHash"));
                parse_setup_params(&std::fs::read(path).unwrap()).unwrap()
            });
            self.runs.lock().unwrap().push((stub.clone(), params));
            (self.act)(stub)
        }
    }

    fn arg(stub: &SecureVmStub, name: &str) -> String {
        let found = stub.args.iter().find(|a| a.0 == name);
        found.map(|a| a.1.clone()).unwrap_or_default()
    }

    struct Lab {
        dir: tempfile::TempDir,
        tmp: tempfile::TempDir,
        prompt: Arc<FakePrompt>,
        engine: WinVmEngine,
    }

    fn now() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339("2026-12-04T10:00:00Z").unwrap()
    }

    fn lab_as(
        sid: &str,
        act: impl Fn(&Path) -> Result<(), RoleError> + Send + Sync + 'static,
    ) -> Lab {
        let dir = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let exe = dir.path().join("CashPilot.exe");
        std::fs::write(&exe, b"exe").unwrap();
        let data = dir.path().to_path_buf();
        let prompt = Arc::new(FakePrompt {
            sid: sid.into(),
            runs: Mutex::default(),
            act: Box::new(move |_| act(&data)),
        });
        let engine = WinVmEngine::new(
            InstanceId::DEFAULT,
            Some(dir.path().to_path_buf()),
            Box::new(|_, _| {
                Ok(vec![WimImage {
                    index: 6,
                    name: "Windows 11 Pro".into(),
                    edition_id: "Professional".into(),
                }])
            }),
            Box::new(|| HostVerdict {
                eligible: true,
                reason: String::new(),
            }),
            Box::new(|_, _| Ok(())),
        )
        .with_clock(Box::new(FakeClock::at(now())))
        .with_roles(Roles {
            exe,
            temp_dir: tmp.path().to_path_buf(),
            keychain: Box::new(FakeKeychain::default()),
            launcher: Box::new(prompt.clone()),
            poll: Duration::from_millis(1),
        });
        Lab {
            dir,
            tmp,
            prompt,
            engine,
        }
    }

    fn lab(act: impl Fn(&Path) -> Result<(), RoleError> + Send + Sync + 'static) -> Lab {
        lab_as(SID, act)
    }

    fn proof(dir: &Path, green: bool, minute: i64) {
        let doc = ProofDoc {
            version: 1,
            at: GoTime(Some(now() + chrono::Duration::minutes(minute))),
            green,
            reason: if green { "" } else { "step green: failed" }.into(),
            steps: green.then(crate::proof::all_mandatory_green_steps),
        };
        std::fs::write(dir.join(PROOF_FILE), serde_json::to_vec(&doc).unwrap()).unwrap();
    }

    fn plan(dir: &Path, with_vm: bool) {
        let body = include_bytes!("../tests/fixtures/desired-product.golden.json");
        let mut p = load_plan(body).unwrap();
        assert!(p.vm_id.is_empty());
        if with_vm {
            p.vm_id = "11111111-2222-3333-4444-555555555555".into();
        }
        std::fs::write(dir.join(PLAN_FILE), p.marshal().unwrap()).unwrap();
    }

    fn held(dir: &Path, written_at: GoTime) {
        let s = Status {
            version: STATUS_VERSION,
            written_at,
            vm: "CashPilot-VM".into(),
            network: NET_CONNECTED.into(),
            fence: FENCE_HELD.into(),
            ..Status::default()
        };
        std::fs::write(dir.join(STATUS_FILE), serde_json::to_vec(&s).unwrap()).unwrap();
    }

    impl Lab {
        fn dir(&self) -> &Path {
            self.dir.path()
        }
        fn built(&self) {
            plan(self.dir(), true);
            std::fs::write(self.dir().join(INSTALL_STAGE_FILE), INSTALL_HAS_VM).unwrap();
            proof(self.dir(), true, 0);
            held(self.dir(), GoTime(Some(now())));
        }
        fn store(&self) -> SecureVmPasswords<'_> {
            let roles = self.engine.roles.as_ref().unwrap();
            SecureVmPasswords::new(&*roles.keychain, &InstanceId::DEFAULT)
        }
        fn media(&self) {
            // Built at run time so no key-shaped literal sits in the source.
            let key = ["ABCDE"; 5].join("-");
            self.engine
                .set_media(&Ctx::background(), r"C:\ISO\Win11.iso", "pro", &key)
                .unwrap();
        }
        fn install(&self) -> Result<(), String> {
            self.engine.install(&Ctx::background(), &|_, _| {})
        }
        fn verify(&self) -> Result<Proof, String> {
            self.engine.verify(&Ctx::background(), &|_, _| {})
        }
        fn undo(&self) -> (RemoveResult, Result<(), String>) {
            self.engine.undo(&Ctx::background(), &|_, _| {})
        }
        fn status(&self) -> SecureVmStatus {
            self.engine.status(&Ctx::background())
        }
        fn runs(&self) -> usize {
            self.prompt.runs.lock().unwrap().len()
        }
        fn sent_iso(&self, run: usize) -> String {
            let runs = self.prompt.runs.lock().unwrap();
            runs[run].1.as_ref().unwrap().iso.clone()
        }
    }

    #[test]
    fn install_hands_setup_the_media_and_leaves_no_params_behind() {
        let l = lab(|d| {
            plan(d, true);
            proof(d, true, 1);
            Ok(())
        });
        assert!(l.install().is_err());
        assert_eq!(l.runs(), 0, "no prompt without media");
        l.media();
        l.install().unwrap();
        let (stub, params) = l.prompt.runs.lock().unwrap()[0].clone();
        let sp = params.unwrap();
        assert_eq!((sp.iso.as_str(), sp.image_index), (r"C:\ISO\Win11.iso", 6));
        assert!(!sp.product_key.is_empty() && sp.approve_network && sp.user_sid == SID);
        assert_ne!(sp.admin_password, sp.earner_password);
        assert_eq!(
            l.store().get().unwrap(),
            (sp.admin_password, sp.earner_password)
        );
        assert_eq!(stub.data_dir, r"C:\ProgramData\CashPilot");
        assert_eq!(arg(&stub, "DataDir"), stub.data_dir);
        assert_eq!(arg(&stub, "TaskPath"), r"\CashPilot\");
        assert_eq!(arg(&stub, "TaskName"), "VMGuard");
        assert_eq!(std::fs::read_dir(l.tmp.path()).unwrap().count(), 0);
        assert!(l.engine.media().is_none(), "the key stayed in memory");
    }

    #[test]
    fn verify_repairs_with_the_kept_passwords_and_returns_the_new_proof() {
        let l = lab(|d| {
            proof(d, true, 1);
            Ok(())
        });
        assert!(l.verify().is_err());
        assert_eq!(l.runs(), 0, "no prompt without a VM");
        l.built();
        let (a, e) = ("a".repeat(32), "b".repeat(32));
        l.store().set(&a, &e).unwrap();
        let p = l.verify().unwrap();
        assert!(p.green && p.at == GoTime(Some(now() + chrono::Duration::minutes(1))));
        let sp = l.prompt.runs.lock().unwrap()[0].1.clone().unwrap();
        assert_eq!((sp.admin_password, sp.earner_password), (a, e));
        assert!(sp.iso.is_empty() && sp.product_key.is_empty());
    }

    #[test]
    fn a_role_that_fails_ends_in_words_and_never_in_success() {
        let words = |key, args: &[(&str, &str)]| i18n::t("en", key, args);
        for (end, want) in [
            (
                RoleError::Exit(EXIT_CANCELLED),
                words("go.winvm.outcome.cancelled", &[]),
            ),
            (
                RoleError::Exit(3),
                words("go.winvm.engine.proofFailed", &[]),
            ),
            (
                RoleError::Exit(1),
                words(
                    "go.winvm.engine.failed",
                    &[("code", "1"), ("log", "setup.log")],
                ),
            ),
            (RoleError::Other("no prompt".into()), "no prompt".into()),
        ] {
            let l = lab(move |d| {
                proof(d, false, 1);
                Err(end.clone())
            });
            l.built();
            for e in [l.verify().unwrap_err(), l.install().unwrap_err()] {
                assert!(e.starts_with(&want), "{e}");
                let st = l.status();
                assert!(st.busy.is_empty() && st.last_error == e);
                assert_ne!(st.fence, FENCE_HELD, "a failed proof reads as held");
            }
        }
    }

    #[test]
    fn exit_0_without_a_new_green_proof_is_not_success() {
        // No proof at all, the proof there was before, and a red one.
        let none = lab(|d| {
            let _ = std::fs::remove_file(d.join(PROOF_FILE));
            Ok(())
        });
        let old = lab(|_| Ok(()));
        let red = lab(|d| {
            proof(d, false, 1);
            Ok(())
        });
        for (l, held) in [(&none, false), (&old, true), (&red, false)] {
            l.built();
            assert_eq!(l.status().fence, FENCE_HELD);
            l.verify().unwrap_err();
            assert_eq!(l.status().fence == FENCE_HELD, held);
            l.built();
            l.install().unwrap_err();
        }
        assert!(!none.status().last_error.is_empty());
    }

    #[test]
    fn a_proof_of_another_version_or_without_its_steps_is_not_green() {
        for (key, value) in [
            ("version", serde_json::json!(2)),
            ("steps", serde_json::json!(null)),
        ] {
            let l = lab(|_| Ok(()));
            l.built();
            assert_eq!(l.status().fence, FENCE_HELD);
            let path = l.dir().join(PROOF_FILE);
            let mut doc: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            doc[key] = value;
            std::fs::write(&path, doc.to_string()).unwrap();
            let st = l.status();
            assert_ne!(st.fence, FENCE_HELD, "{key}");
            assert!(!st.proof.is_some_and(|p| p.green), "{key}");
            assert!(!st.needs_media, "{key}: the VM reads as not installed");
        }
    }

    #[test]
    fn debug_text_leaves_out_every_secret() {
        let secret = "never-shown";
        let sp = SetupParams {
            product_key: secret.into(),
            admin_password: secret.into(),
            earner_password: secret.into(),
            user_sid: SID.into(),
            ..SetupParams::default()
        };
        let media = Media {
            iso: "a.iso".into(),
            edition: "pro".into(),
            product_key: secret.into(),
            image_index: 6,
        };
        let cred = crate::host::Cred {
            user: "cpadmin".into(),
            password: secret.into(),
        };
        let text = format!("{sp:?} {media:?} {cred:?}");
        assert!(!text.contains(secret), "{text}");
        assert!(text.contains(SID) && text.contains("a.iso") && text.contains("cpadmin"));
    }

    #[test]
    fn undo_that_finished_forgets_the_passwords() {
        let l = lab(|d| {
            std::fs::remove_file(d.join(PLAN_FILE)).unwrap();
            Ok(())
        });
        l.built();
        l.store().set("x", "y").unwrap();
        let (res, end) = l.undo();
        end.unwrap();
        assert!(res.removed.is_some() && res.kept.is_some() && res.left.is_none());
        assert_eq!(l.store().get().unwrap(), (String::new(), String::new()));
        let (stub, _) = l.prompt.runs.lock().unwrap()[0].clone();
        assert_eq!(
            (stub.script_name.as_str(), stub.args.len()),
            ("remove.ps1", 5)
        );
    }

    #[test]
    fn a_partial_removal_shows_what_is_left_and_keeps_the_passwords() {
        const LOG: &str = "2026/12/03 09:00:00 remove:\nleft: old\n2026/12/04 10:00:00 remove:\n\
            removed: switch\nkept: NAT\nleft: VM CashPilot-VM: in use\n";
        // The role ends with 0 when it keeps something on purpose.
        for code in [0, 1] {
            let l = lab(move |d| {
                std::fs::write(d.join(REMOVE_LOG_FILE), LOG).unwrap();
                if code == 0 {
                    Ok(())
                } else {
                    Err(RoleError::Exit(code))
                }
            });
            l.built();
            l.store().set("x", "y").unwrap();
            let (res, end) = l.undo();
            assert_eq!(end.is_ok(), code == 0);
            assert_eq!(res.removed.unwrap(), ["switch"]);
            assert_eq!(res.kept.unwrap(), ["NAT"]);
            assert_eq!(res.left.unwrap(), ["VM CashPilot-VM: in use"]);
            assert_eq!(l.store().get().unwrap(), ("x".into(), "y".into()));
        }
        // With neither a report nor a finished removal there is nothing to claim.
        let l = lab(|_| Ok(()));
        l.built();
        let (res, end) = l.undo();
        assert!(end.is_err() && res == RemoveResult::default());
    }

    #[test]
    fn nothing_asks_for_approval_when_preparation_fails() {
        let bad_sid = lab_as("invalid", |_| Ok(()));
        let mut no_exe = lab(|_| Ok(()));
        no_exe.engine.roles.as_mut().unwrap().exe = "missing.exe".into();
        let mut no_temp = lab(|_| Ok(()));
        no_temp.engine.roles.as_mut().unwrap().temp_dir = no_temp.dir().join("missing");
        let mut locked = lab(|_| Ok(()));
        let kc = FakeKeychain::default();
        kc.set_get_error(Some(
            cashpilot_desktop_app::traits::keychain::KeychainError::Unavailable("locked".into()),
        ));
        locked.engine.roles.as_mut().unwrap().keychain = Box::new(kc);
        for (l, want) in [
            (bad_sid, "not the SID"),
            (no_exe, "missing.exe"),
            (no_temp, "missing"),
            (locked, "locked"),
        ] {
            l.built();
            let e = l.verify().unwrap_err();
            assert!(e.contains(want), "{e}");
            assert_eq!(l.runs(), 0);
            let st = l.status();
            assert!(st.busy.is_empty() && st.last_error == e);
        }
    }

    #[test]
    fn a_running_action_shows_its_newest_log_line_and_blocks_another() {
        let (seen, wait) = mpsc::channel::<String>();
        let wait = Mutex::new(wait);
        let l = lab(move |d| {
            let log = d.join(SETUP_LOG_FILE);
            let mut f = std::fs::OpenOptions::new().append(true).open(log).unwrap();
            f.write_all("2026/12/04 10:01:00 prove the fence\n\n".as_bytes())
                .unwrap();
            let step = wait.lock().unwrap();
            assert_eq!(
                step.recv_timeout(Duration::from_secs(20)).unwrap(),
                "prove the fence"
            );
            proof(d, true, 1);
            Ok(())
        });
        l.built();
        std::fs::write(
            l.dir().join(SETUP_LOG_FILE),
            "2026/12/03 09:00:00 old run\n",
        )
        .unwrap();
        l.engine
            .verify(&Ctx::background(), &|step, _| {
                assert_eq!(l.status().busy, "verify");
                assert!(l.undo().1.is_err());
                let _ = seen.send(step.to_owned());
            })
            .unwrap();
        assert_eq!(l.runs(), 1);
        assert!(l.status().busy.is_empty());
        // A wide character across the timestamp's end is not a crash.
        let odd = l.dir().join("odd.log");
        std::fs::write(&odd, "2026/12/04 10:01:00\u{e9}x\n").unwrap();
        assert!(last_line(&odd, 0).ends_with("\u{e9}x"));
    }

    #[test]
    fn the_product_engine_has_its_actions() {
        let e = WinVmEngine::product(
            InstanceId::DEFAULT,
            Box::new(|_, _| Ok(Vec::new())),
            Box::new(HostVerdict::default),
            Box::new(|_, _| Ok(())),
        )
        .unwrap();
        let roles = e.roles.as_ref().unwrap();
        assert!(roles.exe.is_absolute() && !roles.exe.starts_with(r"\\?\"));
        assert_eq!(e.dir, PathBuf::from(r"C:\ProgramData\CashPilot"));
    }

    #[test]
    fn an_old_guard_reading_is_never_current() {
        let l = lab(|_| Ok(()));
        l.built();
        assert_eq!(l.status().fence, FENCE_HELD);
        std::fs::write(l.dir().join(LOCK_FILE), b"{}").unwrap();
        assert_eq!(l.status().fence, FENCE_HELD, "a current reading stays");
        let ago = |s| GoTime(Some(now() - chrono::Duration::seconds(s)));
        let limit = STATUS_STALE.as_secs() as i64;
        held(l.dir(), ago(limit));
        assert_eq!(l.status().fence, FENCE_HELD);
        for at in [
            ago(limit + 1),
            ago(24 * 3600),
            ago(-24 * 3600),
            GoTime::default(),
        ] {
            held(l.dir(), at);
            let st = l.status();
            assert!(st.proving);
            assert_eq!(st.fence, FENCE_UNKNOWN, "written at {at:?}");
            assert!(!st.reason.is_empty());
        }
    }

    #[test]
    fn an_older_install_is_repaired_without_media() {
        let l = lab(|d| {
            proof(d, true, 1);
            Ok(())
        });
        // Its plan names a VM, and there is no stage file and no proof.
        plan(l.dir(), true);
        let st = l.status();
        assert!(!st.needs_media && !st.media_editable && st.leftovers);
        l.media();
        l.install().unwrap();
        assert_eq!(l.sent_iso(0), "");
        // The same plan with no VM still has to make one.
        std::fs::remove_file(l.dir().join(PROOF_FILE)).unwrap();
        plan(l.dir(), false);
        assert!(l.status().needs_media);
        assert!(l.install().is_err());
        assert_eq!(l.runs(), 1);
        // A plan the app may not read allows media without requiring it.
        std::fs::write(l.dir().join(PLAN_FILE), "{").unwrap();
        let st = l.status();
        assert!(!st.needs_media && st.media_editable);
        l.install().unwrap();
        assert_eq!(l.runs(), 2);
    }

    #[test]
    fn a_retry_after_the_vm_exists_drops_the_old_media() {
        let l = lab(|d| {
            plan(d, true);
            std::fs::write(d.join(INSTALL_STAGE_FILE), INSTALL_HAS_VM).unwrap();
            proof(d, false, 1);
            Err(RoleError::Exit(3))
        });
        l.media();
        l.install().unwrap_err();
        assert_eq!(l.sent_iso(0), r"C:\ISO\Win11.iso");
        assert!(l.engine.media().is_some() && !l.status().media_editable);
        l.install().unwrap_err();
        assert_eq!(l.sent_iso(1), "");
    }
}

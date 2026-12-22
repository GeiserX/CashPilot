//! App-side Windows Secure VM engine (`internal/winvm/engine.go`), implementing
//! `cashpilot_desktop_app::securevm::SecureVmEngine` for rows R01–R11 on Windows,
//! keyed by [`InstanceId`] (`InstanceId::DEFAULT` maps to `CashPilot-VM`).

use crate::artifacts::artifact_id;
use crate::build::{
    ERR_PROOF_FAILED, INSTALL_HAS_VM, INSTALL_NEEDS_VM, INSTALL_STAGE_FILE, PRODUCT_KEY_RE,
    SETUP_PARAMS_VERSION, SetupParams, parse_setup_params, random_hex,
};
use crate::cli::{
    ERR_UNSUPPORTED, VM_EXIT_NO_REPORT, VM_EXIT_OK, VM_EXIT_PARTIAL, VM_EXIT_PROOF_FAILED,
};
use crate::elevate::{
    AdminPrompt, Bootstrap, EXIT_CANCELLED, RoleError, RoleLauncher, SecureVmStub,
    remove_bootstrap, setup_bootstrap, sha256_hex,
};
use crate::guard::GUARD_INTERVAL;
use crate::host::{WimImage, is_valid_edition, pick_image};
use crate::inspect::{RECEIPT_FILE, REMOVE_LOG_FILE, Receipt, SETUP_LOG_FILE, VM_SETUP_TIMEOUT};
use crate::names::{Names, instance_names};
use crate::passwords::{KEYRING_SERVICE, SecureVmPasswords, keyring_user};
use crate::proof::{PROOF_FILE, checked, read_proof_doc};
use crate::types::{
    DEFAULT_GUEST_MEMORY, FENCE_HELD, FENCE_UNPROVEN, GIB, LOCK_FILE, MAX_PLAN_BYTES, NET_ABSENT,
    PLAN_FILE, PREFS_FILE, STATUS_FILE, is_win_path, load_plan, read_capped, read_status,
};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    PlaceError, Placement, ProgressFn, SecureVmCost, SecureVmEngine, SecureVmStatus,
};
use cashpilot_desktop_app::traits::keychain::{Keychain, OsKeychainEngine};
use cashpilot_securevm_core::types::{FENCE_UNKNOWN, NET_UNKNOWN, Proof, RemoveResult, push};
use cashpilot_securevm_core::{Clock, Ctx, InstanceId, SystemClock};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};

/// engine.go:115 `statusStale` = 5 * GuardInterval.
pub const STATUS_STALE: Duration = Duration::from_secs(5 * GUARD_INTERVAL.as_secs());

/// How long Install and Verify wait for the admin step: the role's own limit,
/// and an hour for the prompt, the bootstrap and the cleanup.
pub const SETUP_WAIT: Duration = Duration::from_secs(VM_SETUP_TIMEOUT.as_secs() + 3600);
/// How long Undo waits for the admin step.
pub const REMOVE_WAIT: Duration = Duration::from_secs(3600);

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
    pub launcher: Arc<dyn RoleLauncher>,
    /// How often a running action reads its role's log.
    pub poll: Duration,
    /// How long Install and Verify, and Undo, wait for the admin step.
    pub setup_wait: Duration,
    pub remove_wait: Duration,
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
            launcher: Arc::new(AdminPrompt),
            poll: Duration::from_secs(3),
            setup_wait: SETUP_WAIT,
            remove_wait: REMOVE_WAIT,
        })
    }

    /// A file of `id` in the folder of this Windows account's keychain lock. The
    /// passwords are the account's, so what guards them does not depend on the
    /// temporary folder, which each session can have its own of.
    fn account_file(&self, id: &InstanceId, ext: &str) -> Result<PathBuf, String> {
        let lock = self.keychain.account_lock_path()?;
        let dir = match lock.as_deref().and_then(Path::parent) {
            Some(dir) => {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                dir
            }
            None => &self.temp_dir,
        };
        Ok(dir.join(format!("{}.{ext}", id.suffixed("cashpilot-vm", "-"))))
    }

    /// Starts an action on `id` that no other process of this Windows account
    /// can start until the returned file is closed everywhere. An admin step has
    /// it open too, so it stays closed to others when the app ends first. Whoever
    /// gets it knows that no earlier step runs, and deletes the files that one
    /// left. The second value says which of them stay.
    fn hold(&self, id: &InstanceId) -> Result<(File, String), String> {
        let base = id.suffixed("cashpilot-vm", "-");
        let path = self.account_file(id, "lock")?;
        let hold = open_alone(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let hold = hold.ok_or(
            "an earlier CashPilotClub action on this Secure VM may still be running; \
             try again when it has ended",
        )?;
        let mut left = Vec::new();
        for entry in std::fs::read_dir(&self.temp_dir).map_err(|e| e.to_string())? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let ours = name
                .to_str()
                .and_then(|n| n.strip_prefix(&base)?.strip_prefix('-'))
                .is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()));
            // Another account can have the same temporary folder, and it has its own lock.
            if ours
                && !PrivateFolder::is_of_another_account(&entry.path())
                && let Err(e) = ManuallyDrop::new(PrivateFolder::at(entry.path())).remove()
            {
                left.push(e);
            }
        }
        Ok((hold, left.join("\n")))
    }
}

/// Opens or makes the file at `path` so that nobody else can do the same until
/// this one and every copy of it that a process has are closed. `None` when
/// somebody has it.
fn open_alone(path: &Path) -> std::io::Result<Option<File>> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut opts, 0);
    // A scanner can hold a new file open for a moment.
    for attempt in 0.. {
        #[cfg(windows)]
        let (file, taken) = (opts.open(path), Some(32)); // ERROR_SHARING_VIOLATION
        #[cfg(unix)]
        let (file, taken) = (
            opts.open(path)
                .and_then(|f| fs2::FileExt::try_lock_exclusive(&f).map(|_| f)),
            fs2::lock_contended_error().raw_os_error(),
        );
        match file {
            Ok(f) => return Ok(Some(f)),
            Err(e) if e.raw_os_error() != taken => return Err(e),
            Err(_) if attempt == 20 => break,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    Ok(None)
}

struct EngineState {
    busy: String,
    step: String,
    fraction: f64,
    last_err: String,
    media: Option<Media>,
    /// Open for as long as `busy` names an action: see [`Roles::hold`].
    hold: Option<File>,
}

/// Why an action did not succeed.
enum Stop {
    /// Nothing of it runs any more.
    Ended(RoleError),
    /// The admin step may still be running. The thread that waits for it
    /// keeps the engine busy and keeps the step's files.
    Running(String),
}

impl From<String> for Stop {
    fn from(e: String) -> Self {
        Self::Ended(RoleError::Other(e))
    }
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
    state: Arc<Mutex<EngineState>>,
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
            state: Arc::new(Mutex::new(EngineState {
                busy: String::new(),
                step: String::new(),
                fraction: -1.0,
                last_err: String::new(),
                media: None,
                hold: None,
            })),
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

    /// Also deletes what an app that ended during an action left in `temp_dir`,
    /// and the passwords of a VM that is gone, unless the admin step still runs.
    /// The next action then does it.
    pub fn with_roles(mut self, roles: Roles) -> Self {
        let left = match roles.hold(&self.instance_id) {
            Err(e) => e,
            Ok((_hold, left)) => match self.finish_removal(&roles) {
                Err(e) => format!("{e}\n{left}").trim_end().to_owned(),
                Ok(()) => left,
            },
        };
        lock(&self.state).last_err = left;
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

    /// engine.go `passwords`: the kept guest passwords, or new ones, kept. Those
    /// of a VM that is gone are replaced.
    fn passwords(&self, roles: &Roles) -> Result<(String, String), String> {
        let store = SecureVmPasswords::new(&*roles.keychain, &self.instance_id);
        let removing = roles.account_file(&self.instance_id, "removing")?;
        let stale = exists(&removing)? && self.plan_is_gone();
        let (mut admin, mut earner) = store.get()?;
        if stale || admin.is_empty() || earner.is_empty() {
            (admin, earner) = (new_password()?, new_password()?);
            store.set(&admin, &earner)?;
        }
        // From here on they are the passwords of the VM that this setup makes.
        delete_file(&removing)?;
        Ok((admin, earner))
    }

    /// Deletes the passwords of a VM that an earlier removal took away without
    /// deleting them: nobody waited for its end, or the keychain refused. That
    /// removal left its note, and its role deletes the plan only after the VM.
    fn finish_removal(&self, roles: &Roles) -> Result<(), String> {
        let removing = roles.account_file(&self.instance_id, "removing")?;
        if exists(&removing)? && self.plan_is_gone() {
            self.forget_passwords(roles)?;
        }
        Ok(())
    }

    fn forget_passwords(&self, roles: &Roles) -> Result<(), String> {
        let store = SecureVmPasswords::new(&*roles.keychain, &self.instance_id);
        store.delete().map_err(|e| {
            let entry = keyring_user(&self.instance_id);
            format!("delete the VM's passwords by hand, \"{KEYRING_SERVICE}\" / \"{entry}\" in the keychain: {e}")
        })?;
        delete_file(&roles.account_file(&self.instance_id, "removing")?)
    }

    /// engine.go `runSetup`: setup.ps1 behind one admin prompt. `media` is
    /// `None` for a repair, and only `approve` approves the network this PC is on
    /// now. Success is the green proof that this run's role
    /// answered with, whatever `proof.json` holds by now.
    fn run_setup(
        &self,
        ctx: &Ctx,
        media: Option<&Media>,
        approve: bool,
        progress: &ProgressFn<'_>,
    ) -> Result<Proof, Stop> {
        let roles = self.roles.as_ref().ok_or(ERR_UNSUPPORTED.to_owned())?;
        let (admin_password, earner_password) = self.passwords(roles)?;
        let mut sp = SetupParams {
            version: SETUP_PARAMS_VERSION,
            admin_password,
            earner_password,
            user_sid: roles.launcher.user_sid()?,
            // The install screen says the network this PC is on now becomes the
            // one the VM earns on; a metered one is never approved.
            approve_network: approve,
            ..SetupParams::default()
        };
        if let Some(m) = media {
            sp.iso = m.iso.clone();
            sp.image_index = m.image_index;
            sp.product_key = m.product_key.clone();
        }
        let raw = serde_json::to_vec(&sp).map_err(|e| e.to_string())?;
        parse_setup_params(&raw)?;
        let action = random_hex(16)?;
        let bootstrap = setup_bootstrap();
        self.elevate(ctx, roles, &bootstrap, &action, Some(&raw), progress)?;
        // Setup ends with 0 only after it saved a green proof and told the app.
        // Without that the fence is not proven, whatever the exit code said.
        let proof = self
            .receipt(&action)
            .and_then(|r| checked(r.proof.ok_or("it names no proof")?))
            .map_err(|e| format!("setup ended, but its result cannot be read: {e}"))?;
        if !proof.green {
            return Err(self.proof_failed().into());
        }
        Ok(proof.to_ui_proof())
    }

    fn proof_failed(&self) -> String {
        format!(
            "{}: {ERR_PROOF_FAILED}",
            self.text("go.winvm.engine.proofFailed", &[])
        )
    }

    /// engine.go `elevate`: writes the bootstrap (and the params) to a private
    /// temporary folder, runs the stub behind the admin prompt, and shows the
    /// role's log while it runs. When `ctx` or the role's limit ends first, only
    /// this wait ends: see [`Stop::Running`].
    fn elevate(
        &self,
        ctx: &Ctx,
        roles: &Roles,
        script: &Bootstrap,
        action: &str,
        params: Option<&[u8]>,
        progress: &ProgressFn<'_>,
    ) -> Result<(), Stop> {
        let exe_hash = file_sha256(&roles.exe)?;
        let folder = PrivateFolder::new(&roles.temp_dir, &self.instance_id)?;
        let hold = lock(&self.state).hold.as_ref().map(File::try_clone);
        let hold = hold
            .ok_or("no action has begun".to_owned())?
            .map_err(|e| e.to_string())?;
        let (task_path, task_name) = split_task(&self.names.guard_task);
        let mut args = vec![
            ("Exe", path_text(&roles.exe)?),
            ("ExeHash", exe_hash),
            ("DataDir", self.names.data_dir.clone()),
            ("TaskPath", task_path.to_owned()),
            ("TaskName", task_name.to_owned()),
            ("Action", action.to_owned()),
        ];
        let (mut log, mut limit) = (REMOVE_LOG_FILE, roles.remove_wait);
        if let Some(raw) = params {
            (log, limit) = (SETUP_LOG_FILE, roles.setup_wait);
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
        let ctx = ctx.with_timeout(limit);
        if let Some(e) = ctx.err() {
            return Err(format!("stopped before the admin step began: {e}").into());
        }
        // Whether this wait ended before the step did. Whoever sees that the
        // other is done frees the engine, so exactly one of them does.
        let left = Arc::new(Mutex::new(false));
        let (done, end) = mpsc::channel();
        let (launcher, state, gone) = (roles.launcher.clone(), self.state.clone(), left.clone());
        let wait = ctx.clone();
        std::thread::Builder::new()
            .name("securevm-admin-step".into())
            .spawn(move || {
                // After a panic nobody knows whether the step still runs. Then
                // its files stay and the engine stays busy.
                let mut folder = ManuallyDrop::new(folder);
                let ended = launcher.run(&stub, hold);
                let cleaned = folder.remove();
                let note = "the admin step ended after CashPilotClub stopped waiting for it, \
                            so its result was not checked";
                let gone = lock(&gone);
                // The wait may have run out while nobody looked at it.
                let ended = match wait.err() {
                    Some(e) => Err(RoleError::Other(format!("{note}: {e}"))),
                    None => ended,
                };
                if *gone || done.send((ended, cleaned.clone())).is_err() {
                    lock(&state).last_err = cleaned.err().unwrap_or_else(|| note.into());
                    release(&state, None);
                }
            })
            .map_err(|e| e.to_string())?;
        let mut next = Instant::now() + roles.poll;
        let (ended, cleaned) = loop {
            match end.recv_timeout(roles.poll.min(Duration::from_millis(50))) {
                Ok(end) => break end,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let e = "the wait for the admin step broke, and the step may still be running";
                    lock(&self.state).last_err = e.into();
                    return Err(Stop::Running(e.into()));
                }
            }
            if let Some(e) = ctx.err() {
                let mut left = lock(&left);
                if let Ok(end) = end.try_recv() {
                    break end;
                }
                *left = true;
                let e =
                    format!("stopped waiting for the admin step, which may still be running: {e}");
                lock(&self.state).last_err = e.clone();
                return Err(Stop::Running(e));
            }
            if Instant::now() >= next {
                next = Instant::now() + roles.poll;
                let line = last_line(&path, start);
                if !line.is_empty() {
                    progress(&line, -1.0);
                }
            }
        };
        if let Err(e) = cleaned {
            lock(&self.state).last_err = e;
        }
        ended.map_err(Stop::Ended)
    }

    /// engine.go `elevatedError`.
    fn role_error(&self, e: RoleError, log: &str) -> String {
        match e {
            RoleError::Exit(EXIT_CANCELLED) => self.text("go.winvm.outcome.cancelled", &[]),
            RoleError::Exit(c) if c == VM_EXIT_PROOF_FAILED as u32 => self.proof_failed(),
            RoleError::Exit(c) => self.text(
                "go.winvm.engine.failed",
                &[("code", &c.to_string()), ("log", log)],
            ),
            RoleError::Other(e) => e,
        }
    }

    /// engine.go `Undo`, inside its busy guard. The result holds only what this
    /// run reported.
    fn run_remove(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> (RemoveResult, Result<(), Stop>) {
        let none = RemoveResult::default;
        let Some(roles) = &self.roles else {
            return (none(), Err(ERR_UNSUPPORTED.to_owned().into()));
        };
        let planned = self.exists(PLAN_FILE);
        let action = match random_hex(16) {
            Ok(id) => id,
            Err(e) => return (none(), Err(e.into())),
        };
        // Noted before anything can go, so that whoever comes next can finish this.
        if planned {
            let note = roles.account_file(&self.instance_id, "removing");
            let noted = note.and_then(|p| {
                let made = File::create(&p).and_then(|f| f.sync_all());
                made.map_err(|e| format!("{}: {e}", p.display()))
            });
            if let Err(e) = noted {
                return (none(), Err(e.into()));
            }
        }
        let ended = self.elevate(ctx, roles, &remove_bootstrap(), &action, None, progress);
        if self.exists(PLAN_FILE) && !matches!(ended, Err(Stop::Running(_))) {
            // The VM may still be there. A note that stays says nothing before the
            // plan goes, and the next setup deletes it.
            let note = roles.account_file(&self.instance_id, "removing");
            let _ = note.and_then(|p| delete_file(&p));
        }
        match ended {
            // Exit code 0 is the role's word that everything is gone. The plan
            // it had must be gone too, and not just unreadable.
            Ok(()) if planned && self.plan_is_gone() => {}
            Ok(()) => return self.unfinished(&action, VM_EXIT_OK),
            // Nothing ran, or it still runs.
            Err(
                e @ (Stop::Running(_)
                | Stop::Ended(RoleError::Exit(EXIT_CANCELLED) | RoleError::Other(_))),
            ) => return (none(), Err(e)),
            Err(Stop::Ended(RoleError::Exit(c))) => return self.unfinished(&action, c as i32),
        }
        // A Remove that finished writes no report, so the two things it always
        // leaves on purpose are named here.
        let mut res = none();
        push(
            &mut res.removed,
            self.text("go.winvm.engine.removedAll", &[]),
        );
        push(&mut res.kept, self.text("go.winvm.engine.keptByHand", &[]));
        (res, self.forget_passwords(roles).map_err(Stop::from))
    }

    /// What the role reported for `action`, and how the removal ended. Something
    /// may still be there, so the VM's passwords stay.
    fn unfinished(&self, action: &str, code: i32) -> (RemoveResult, Result<(), Stop>) {
        let receipt = self.receipt(action);
        let error = receipt.as_ref().map_or("", |r| r.error.as_str());
        let end = if !error.is_empty() {
            Err(error.to_owned().into())
        } else if code == VM_EXIT_NO_REPORT {
            let e = "Remove VM ended, but it could not save its report, so what is left is not known; run it again";
            Err(e.to_owned().into())
        } else if code != VM_EXIT_OK && code != VM_EXIT_PARTIAL {
            Err(Stop::Ended(RoleError::Exit(code as u32)))
        } else if receipt.is_err() {
            Err("Remove VM did not finish; run it again".to_owned().into())
        } else {
            Ok(())
        };
        let report = receipt.ok().and_then(|r| r.report);
        (report.unwrap_or_default(), end)
    }

    /// What the role wrote for `action`, and for no other one.
    fn receipt(&self, action: &str) -> Result<Receipt, String> {
        let raw = read_capped(&self.dir.join(RECEIPT_FILE), 1 << 20).map_err(|e| e.to_string())?;
        let r: Receipt = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        if r.action != action {
            return Err("the last result is of another action".into());
        }
        Ok(r)
    }

    fn plan_is_gone(&self) -> bool {
        std::fs::symlink_metadata(self.dir.join(PLAN_FILE))
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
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
        drop(s);
        // Without roles nothing starts, so there is nothing to hold.
        let Some(roles) = &self.roles else {
            return Ok(());
        };
        match roles.hold(&self.instance_id) {
            Ok((hold, left)) => {
                let mut s = lock(&self.state);
                (s.hold, s.last_err) = (Some(hold), left);
                Ok(())
            }
            Err(e) => {
                release(&self.state, Some(&e));
                Err(e)
            }
        }
    }

    /// Ends an action and frees the engine, unless the admin step may still be
    /// running.
    fn finish<T>(&self, res: Result<T, Stop>, log: &str) -> Result<T, String> {
        let res = match res {
            Err(Stop::Running(e)) => return Err(e),
            Err(Stop::Ended(e)) => Err(self.role_error(e, log)),
            Ok(v) => Ok(v),
        };
        release(&self.state, res.as_ref().err().map(String::as_str));
        res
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

        // Install writes the preferences before the proof. Without them it has to
        // run again, because Verify approves no network.
        st.installed = proof.is_some() && !required && self.exists(PREFS_FILE);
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
                    // A negative age has no `std` duration.
                    age.to_std().map_or(true, |a| a > STATUS_STALE)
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
            Err(self.text("go.winvm.engine.needsMedia", &[]).into())
        } else {
            let tee = |step: &str, frac: f64| {
                self.update_step(step, frac);
                progress(step, frac);
            };
            self.run_setup(ctx, media.as_ref().filter(|_| editable), true, &tee)
        };
        if res.is_ok()
            && let Ok(mut s) = self.state.lock()
        {
            s.media = None;
        }
        self.finish(res.map(drop), SETUP_LOG_FILE)
    }

    /// engine.go:335 `Verify`: runs setup again on the VM there is, which keeps
    /// every object and proves the fence afresh. It never approves a network, so
    /// it does not finish an install that stopped before that.
    fn verify(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<Proof, String> {
        self.begin("verify")?;
        let tee = |step: &str, frac: f64| {
            self.update_step(step, frac);
            progress(step, frac);
        };
        let res = if !self.exists(PLAN_FILE) {
            Err(self.text("securevm.network.absent", &[]).into())
        } else if !self.exists(PREFS_FILE) {
            let e = "Install did not finish, so no network is approved for this VM yet; run Install again";
            Err(e.to_owned().into())
        } else {
            self.run_setup(ctx, None, false, &tee)
        };
        self.finish(res, SETUP_LOG_FILE)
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
        let earlier = self
            .roles
            .as_ref()
            .map_or(Ok(()), |r| self.finish_removal(r));
        let (mut res, end) = self.run_remove(ctx, &tee);
        let end = match (end, earlier) {
            (Ok(()), earlier) => earlier.map_err(Stop::from),
            (Err(Stop::Ended(e)), Err(earlier)) => {
                let e = self.role_error(e, REMOVE_LOG_FILE);
                Err(format!("{e}\n{earlier}").into())
            }
            (end, _) => end,
        };
        let end = self.finish(end, REMOVE_LOG_FILE);
        // The page shows a result instead of the error next to it, so the result
        // names what failed too.
        if let Err(e) = &end
            && res != RemoveResult::default()
        {
            for line in e.lines() {
                push(&mut res.left, line);
            }
        }
        (res, end)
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

/// An unreadable folder is an error, not a file that is absent.
fn exists(path: &Path) -> Result<bool, String> {
    path.try_exists()
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn delete_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lets the next action begin. `err` goes before what the action already noted.
fn release(state: &Mutex<EngineState>, err: Option<&str>) {
    let mut s = lock(state);
    s.busy.clear();
    s.hold = None;
    s.step.clear();
    s.fraction = -1.0;
    if let Some(e) = err {
        s.last_err = format!("{e}\n{}", s.last_err).trim_end().to_owned();
    }
}

/// Which file a path names, and when it was last written. A role replaces its
/// files, so a result written since then has another mark, whatever it says
/// and whatever the clock did.
pub(crate) type FileMark = (String, SystemTime, u64);

/// `None` only when there is no file.
pub(crate) fn file_mark(path: &Path) -> Result<Option<FileMark>, String> {
    let read = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        read => read.and_then(|m| Ok((m.modified()?, m.len()))),
    };
    let (modified, len) = read.map_err(|e| e.to_string())?;
    Ok(Some((artifact_id(path)?, modified, len)))
}

/// A folder in the user's temporary folder for one action. The params in it
/// hold the product key and the guest passwords, so it goes when this does.
///
/// Windows makes the usual temporary folder, in the user's profile, for that user,
/// SYSTEM and Administrators. It checks nothing about a folder that TEMP names
/// instead: one made under `C:\` lets every account read what is new in it. So this
/// folder has its own access list from the moment it exists. An administrator's
/// account is on it because the admin prompt can be answered with another account.
pub(crate) struct PrivateFolder {
    path: PathBuf,
    /// Keeps others from putting another folder in its place.
    #[cfg(windows)]
    lease: Option<File>,
}

impl PrivateFolder {
    /// [`Roles::hold`] finds it by its name when this app ends first.
    pub(crate) fn new(parent: &Path, id: &InstanceId) -> Result<Self, String> {
        let base = id.suffixed("cashpilot-vm", "-");
        let dir = parent.join(format!("{base}-{}", random_hex(8)?));
        #[cfg(unix)]
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(windows)]
        let made = crate::elevate::token::user_sid().and_then(|user| {
            use crate::artifacts::win::{private_dir, private_to};
            let lease = private_dir(&dir, &user)?;
            // Dropped on an error, the folder goes too.
            let mut folder = Self::at(dir.clone());
            let private = private_to(&lease, &user);
            folder.lease = Some(lease);
            private.map(|()| folder)
        });
        #[cfg(unix)]
        let made = made.map(|()| Self::at(dir.clone()));
        made.map_err(|e| format!("{}: {e}", dir.display()))
    }

    fn at(path: PathBuf) -> Self {
        Self {
            path,
            #[cfg(windows)]
            lease: None,
        }
    }

    /// The access list names the account that made the folder. One that lets others
    /// in, or keeps this account out, is not from here.
    #[cfg(windows)]
    fn is_of_another_account(path: &Path) -> bool {
        use crate::artifacts::win::{open, private_to};
        let read = windows_sys::Win32::Foundation::GENERIC_READ;
        let private = crate::elevate::token::user_sid()
            .and_then(|user| open(path, read).and_then(|f| private_to(&f, &user)));
        private.is_err_and(|e| e.kind() == ErrorKind::PermissionDenied)
    }
    #[cfg(unix)]
    fn is_of_another_account(_: &Path) -> bool {
        false
    }

    /// Writes a new file and returns its path.
    pub(crate) fn write(&self, name: &str, body: &[u8]) -> Result<String, String> {
        let path = self.path.join(name);
        std::fs::File::create_new(&path)
            .and_then(|mut f| f.write_all(body))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        path_text(&path)
    }
}

impl PrivateFolder {
    /// Deletes the folder and checks that it is gone. A scanner can hold a new
    /// file open for a moment.
    pub(crate) fn remove(&mut self) -> Result<(), String> {
        #[cfg(windows)]
        drop(self.lease.take());
        for attempt in 0.. {
            let gone = std::fs::remove_dir_all(&self.path);
            match std::fs::symlink_metadata(&self.path) {
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                _ if attempt < 20 => std::thread::sleep(Duration::from_millis(100)),
                _ => {
                    let why = gone.err().map(|e| format!(": {e}")).unwrap_or_default();
                    return Err(format!(
                        "delete {} by hand: it can hold the product key and the VM's passwords{why}",
                        self.path.display()
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Drop for PrivateFolder {
    fn drop(&mut self) {
        let _ = self.remove();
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
    use crate::proof::ProofDoc;
    use crate::types::{NET_CONNECTED, STATUS_VERSION, Status};
    use cashpilot_desktop_app::securevm::SecureVmBindings;
    use cashpilot_desktop_app::traits::FakeKeychain;
    use cashpilot_desktop_app::traits::keychain::KeychainError;
    use cashpilot_desktop_runtime::keychain::Secret;
    use cashpilot_securevm_core::{FakeClock, GoTime};

    const SID: &str = "S-1-5-21-1000-2000-3000-1001";
    type Act = Box<dyn Fn(&SecureVmStub) -> Result<(), RoleError> + Send + Sync>;

    /// An admin step that checks what it was handed, as the stub does, and
    /// then does what the test says.
    struct FakePrompt {
        sid: String,
        runs: Mutex<Vec<(SecureVmStub, Option<SetupParams>)>>,
        act: Act,
        data: PathBuf,
    }

    impl RoleLauncher for FakePrompt {
        fn user_sid(&self) -> Result<String, String> {
            Ok(self.sid.clone())
        }
        fn run(&self, stub: &SecureVmStub, _: File) -> Result<(), RoleError> {
            let hash = |p: &str| file_sha256(Path::new(p)).unwrap();
            assert_eq!(hash(&stub.script), stub.script_sha256);
            assert_eq!(hash(&arg(stub, "Exe")), arg(stub, "ExeHash"));
            let params = (stub.script_name == "setup.ps1").then(|| {
                let path = arg(stub, "Params");
                assert_eq!(hash(&path), arg(stub, "ParamsHash"));
                parse_setup_params(&std::fs::read(path).unwrap()).unwrap()
            });
            let setup = params.is_some();
            self.runs.lock().unwrap().push((stub.clone(), params));
            let mark = |file| file_mark(&self.data.join(file)).unwrap();
            let before = (mark(PROOF_FILE), mark(RECEIPT_FILE));
            (self.act)(stub)?;
            // Setup answers with the proof it wrote, unless the test did that.
            if setup && mark(PROOF_FILE) != before.0 && mark(RECEIPT_FILE) == before.1 {
                let doc = read_proof_doc(&self.data.join(PROOF_FILE)).ok();
                answer(&self.data, stub, doc);
            }
            Ok(())
        }
    }

    fn receipt(dir: &Path, r: &Receipt) {
        let new = dir.join("receipt.new");
        std::fs::write(&new, serde_json::to_vec(r).unwrap()).unwrap();
        std::fs::rename(new, dir.join(RECEIPT_FILE)).unwrap();
    }

    /// The answer of the setup role to the action it was started for.
    fn answer(dir: &Path, stub: &SecureVmStub, proof: Option<ProofDoc>) {
        let r = Receipt {
            action: arg(stub, "Action"),
            proof,
            ..Receipt::default()
        };
        receipt(dir, &r);
    }

    fn arg(stub: &SecureVmStub, name: &str) -> String {
        let found = stub.args.iter().find(|a| a.0 == name);
        found.map(|a| a.1.clone()).unwrap_or_default()
    }

    struct Lab {
        dir: tempfile::TempDir,
        tmp: tempfile::TempDir,
        prompt: Arc<FakePrompt>,
        engine: Arc<WinVmEngine>,
    }

    fn now() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339("2026-12-04T10:00:00Z").unwrap()
    }

    fn lab_as(
        sid: &str,
        act: impl Fn(&Path) -> Result<(), RoleError> + Send + Sync + 'static,
    ) -> Lab {
        lab_with(sid, |_| {}, move |d, _| act(d))
    }

    fn lab_with(
        sid: &str,
        change: impl FnOnce(&mut Roles),
        act: impl Fn(&Path, &SecureVmStub) -> Result<(), RoleError> + Send + Sync + 'static,
    ) -> Lab {
        let dir = crate::artifacts::test_dir();
        let tmp = crate::artifacts::test_dir();
        let exe = dir.path().join("CashPilot.exe");
        std::fs::write(&exe, b"exe").unwrap();
        let data = dir.path().to_path_buf();
        let prompt = Arc::new(FakePrompt {
            sid: sid.into(),
            runs: Mutex::default(),
            act: Box::new(move |stub| act(&data, stub)),
            data: dir.path().to_path_buf(),
        });
        let mut roles = Roles {
            exe,
            temp_dir: tmp.path().to_path_buf(),
            keychain: Box::new(FakeKeychain::default()),
            launcher: prompt.clone(),
            poll: Duration::from_millis(1),
            setup_wait: SETUP_WAIT,
            remove_wait: REMOVE_WAIT,
        };
        change(&mut roles);
        let engine = engine_on(dir.path(), roles);
        Lab {
            dir,
            tmp,
            prompt,
            engine: Arc::new(engine),
        }
    }

    fn engine_on(dir: &Path, roles: Roles) -> WinVmEngine {
        WinVmEngine::new(
            InstanceId::DEFAULT,
            Some(dir.to_path_buf()),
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
        .with_roles(roles)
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
        // A new file, as the role writes it.
        let new = dir.join("proof.new");
        std::fs::write(&new, serde_json::to_vec(&doc).unwrap()).unwrap();
        std::fs::rename(new, dir.join(PROOF_FILE)).unwrap();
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
            std::fs::write(self.dir().join(PREFS_FILE), "{}").unwrap();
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
        assert_eq!(folders(&l), 0);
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
            ("remove.ps1", 6)
        );
    }

    /// What the remove role answers for the action it was started for.
    fn report(stub: &SecureVmStub, left: &[&str], error: &str) -> Receipt {
        let list = |lines: &[&str]| Some(lines.iter().map(|l| (*l).to_owned()).collect());
        Receipt {
            action: arg(stub, "Action"),
            report: Some(RemoveResult {
                removed: list(&["switch"]),
                kept: list(&["NAT"]),
                left: list(left),
            }),
            error: error.into(),
            ..Receipt::default()
        }
    }

    /// Undo as the page asks for it.
    fn undo_on_page(l: &Lab) -> Result<RemoveResult, String> {
        SecureVmBindings::new("windows", "en")
            .with_default_engine(l.engine.clone())
            .secure_vm_undo(&Ctx::background())
    }

    #[test]
    fn a_partial_removal_shows_what_is_left_and_each_failure() {
        let (a, b) = ("the VM: in use", "clean up proof: PktMon does not answer");
        for (code, error) in [
            (4, ""),
            (1, a),
            (1, "the VM: in use\nclean up proof: PktMon does not answer"),
        ] {
            let l = lab_with(
                SID,
                |_| {},
                move |d, stub| {
                    receipt(d, &report(stub, &["switch CashPilot"], error));
                    Err(RoleError::Exit(code))
                },
            );
            l.built();
            l.store().set("x", "y").unwrap();
            let res = undo_on_page(&l).unwrap();
            assert_eq!(res.removed.unwrap(), ["switch"]);
            assert_eq!(res.kept.unwrap(), ["NAT"]);
            let want: Vec<_> = ["switch CashPilot", a, b]
                .into_iter()
                .filter(|line| *line == "switch CashPilot" || error.contains(line))
                .collect();
            assert_eq!(res.left.unwrap(), want);
            assert_eq!(l.status().last_error, error);
            assert_eq!(l.store().get().unwrap(), ("x".into(), "y".into()));
        }
    }

    #[test]
    fn undo_never_shows_a_report_of_another_action() {
        for (end, want) in [
            (Err(RoleError::Exit(EXIT_CANCELLED)), ""),
            (Err(RoleError::Other("no prompt".into())), "no prompt"),
            (Err(RoleError::Exit(1)), "code 1"),
            (Err(RoleError::Exit(4)), "did not finish"),
            (
                Err(RoleError::Exit(VM_EXIT_NO_REPORT as u32)),
                "could not save its report",
            ),
            (Ok(()), "did not finish"),
        ] {
            // The answer to an earlier action, one that another window's step
            // wrote while this one ran, a cut one, and none.
            for other in ["earlier", "during", "cut", "none"] {
                let result = end.clone();
                let l = lab_with(
                    SID,
                    |_| {},
                    move |d, stub| {
                        let mut r = report(stub, &["old"], "old");
                        r.action = "0".repeat(32);
                        match other {
                            "during" => receipt(d, &r),
                            "cut" => std::fs::write(d.join(RECEIPT_FILE), "{").unwrap(),
                            _ => {}
                        }
                        result.clone()
                    },
                );
                l.built();
                if other == "earlier" {
                    let stub = SecureVmStub::default();
                    receipt(l.dir(), &report(&stub, &["old"], "old"));
                }
                l.store().set("x", "y").unwrap();
                let e = undo_on_page(&l).unwrap_err();
                assert!(
                    e.contains(want) && !e.contains("old"),
                    "{end:?} {other}: {e}"
                );
                assert_eq!(l.status().last_error, e);
                assert_eq!(l.store().get().unwrap(), ("x".into(), "y".into()));
            }
        }
    }

    /// A keychain that keeps what it has.
    struct Undeletable;

    impl Keychain for Undeletable {
        fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
            Err(KeychainError::NotFound)
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            Ok(())
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            Err(KeychainError::Unavailable("locked".into()))
        }
        fn is_always_present(&self) -> bool {
            true
        }
        fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
            Ok(None)
        }
    }

    #[test]
    fn undo_names_the_passwords_that_it_could_not_delete() {
        let l = lab_with(
            SID,
            |r| r.keychain = Box::new(Undeletable),
            |d, _| {
                std::fs::remove_file(d.join(PLAN_FILE)).unwrap();
                Ok(())
            },
        );
        l.built();
        let res = undo_on_page(&l).unwrap();
        assert!(res.removed.is_some());
        let left = res.left.unwrap().join(" ");
        for part in [KEYRING_SERVICE, "securevm-guest-passwords", "locked"] {
            assert!(left.contains(part), "{left}");
        }
        assert!(l.status().last_error.contains("locked"));
    }

    #[test]
    fn exit_0_deletes_the_passwords_only_when_the_plan_was_there_and_is_gone() {
        for planned in [false, true] {
            let l = lab(|_| Ok(()));
            if planned {
                l.built();
            }
            l.store().set("x", "y").unwrap();
            let (res, end) = l.undo();
            assert!(end.is_err() && res == RemoveResult::default());
            assert_eq!(l.store().get().unwrap(), ("x".into(), "y".into()));
        }
        // A plan that cannot be looked at is not a plan that is gone.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode;
            let l = lab(move |d| {
                std::fs::set_permissions(d, mode(0)).unwrap();
                Ok(())
            });
            l.built();
            l.store().set("x", "y").unwrap();
            let (res, end) = l.undo();
            std::fs::set_permissions(l.dir(), mode(0o700)).unwrap();
            assert!(end.is_err() && res == RemoveResult::default());
            assert_eq!(l.store().get().unwrap(), ("x".into(), "y".into()));
        }
    }

    #[test]
    fn setup_succeeds_only_with_its_own_green_proof() {
        // Another action puts its own proof in place before this app looks.
        let l = lab_with(
            SID,
            |_| {},
            |d, stub| {
                proof(d, true, 5);
                let doc = read_proof_doc(&d.join(PROOF_FILE)).unwrap();
                answer(d, stub, Some(doc));
                proof(d, false, 9);
                Ok(())
            },
        );
        l.built();
        let own = GoTime(Some(now() + chrono::Duration::minutes(5)));
        assert_eq!(l.verify().unwrap().at, own);
        // The proof in the folder is green and new, and it is not this action's.
        for other in ["another action", "cut", "no proof", "red", "version"] {
            let l = lab_with(
                SID,
                |_| {},
                move |d, stub| {
                    proof(d, other != "red", 5);
                    let mut doc = read_proof_doc(&d.join(PROOF_FILE)).unwrap();
                    let mut stub = stub.clone();
                    match other {
                        "another action" => stub.args.retain(|a| a.0 != "Action"),
                        "version" => doc.version = 2,
                        _ => {}
                    }
                    answer(d, &stub, (other != "no proof").then_some(doc));
                    if other == "cut" {
                        std::fs::write(d.join(RECEIPT_FILE), "{").unwrap();
                    }
                    Ok(())
                },
            );
            l.built();
            for e in [l.verify().unwrap_err(), l.install().unwrap_err()] {
                assert!(!e.is_empty() && l.status().last_error == e, "{other}: {e}");
            }
        }
    }

    #[test]
    fn only_install_approves_a_network() {
        let l = lab(|d| {
            std::fs::write(d.join(PREFS_FILE), "{}").unwrap();
            proof(d, true, 1);
            Ok(())
        });
        l.built();
        l.verify().unwrap();
        l.install().unwrap();
        // An install that stopped before it approved one. Only Install goes on.
        std::fs::remove_file(l.dir().join(PREFS_FILE)).unwrap();
        let st = l.status();
        assert!(!st.installed && st.leftovers && !st.needs_media);
        assert!(l.verify().unwrap_err().contains("run Install again"));
        assert_eq!(l.runs(), 2);
        l.install().unwrap();
        assert!(l.status().installed);
        let runs = l.prompt.runs.lock().unwrap();
        let approved = runs.iter().map(|r| r.1.as_ref().unwrap().approve_network);
        assert_eq!(approved.collect::<Vec<_>>(), [false, true, true]);
    }

    /// The keychain of one Windows account, which every session of it uses.
    #[derive(Clone)]
    struct Shared {
        kc: Arc<FakeKeychain>,
        refuses: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Shared {
        /// `account` is the folder of the account's keychain lock.
        fn new(account: &Path) -> Self {
            let kc = FakeKeychain::default();
            kc.set_account_lock_path(Some(account.join("app").join("keychain.lock")));
            Self {
                kc: Arc::new(kc),
                refuses: Arc::default(),
            }
        }
        fn refuse(&self, refuses: bool) {
            let order = std::sync::atomic::Ordering::SeqCst;
            self.refuses.store(refuses, order);
        }
        fn kept(&self) -> (String, String) {
            let store = SecureVmPasswords::new(&*self.kc, &InstanceId::DEFAULT);
            store.get().unwrap()
        }
    }

    impl Keychain for Shared {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            self.kc.get(service, account)
        }
        fn set(&self, service: &str, account: &str, v: &Secret) -> Result<(), KeychainError> {
            self.kc.set(service, account, v)
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            if self.refuses.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(KeychainError::Unavailable("locked".into()));
            }
            self.kc.delete(service, account)
        }
        fn is_always_present(&self) -> bool {
            true
        }
        fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
            self.kc.account_lock_path()
        }
    }

    /// Another start of the app on the same PC, with its own temporary folder.
    fn another(l: &Lab, kc: &Shared, tmp: &Path) -> WinVmEngine {
        let roles = Roles {
            exe: l.dir().join("CashPilot.exe"),
            temp_dir: tmp.to_path_buf(),
            keychain: Box::new(kc.clone()),
            launcher: l.prompt.clone(),
            poll: Duration::from_millis(1),
            setup_wait: SETUP_WAIT,
            remove_wait: REMOVE_WAIT,
        };
        engine_on(l.dir(), roles)
    }

    /// A removal whose passwords stayed: the wait for it ended first.
    fn unfinished_removal(kc: &Shared) -> Lab {
        let (l, gate) = gated(|r| r.keychain = Box::new(kc.clone()));
        l.store().set(&"x".repeat(32), &"y".repeat(32)).unwrap();
        let ctx = Ctx::background();
        std::thread::scope(|s| {
            let undo = s.spawn(|| l.engine.undo(&ctx, &|_, _| {}).1);
            gate.reached("copy");
            ctx.cancel();
            undo.join().unwrap().unwrap_err();
        });
        gate.go.send(()).unwrap();
        gate.go.send(()).unwrap();
        until_idle(&l);
        assert!(!l.dir().join(PLAN_FILE).exists() && !kc.kept().0.is_empty());
        l
    }

    #[test]
    fn a_removal_that_nobody_waited_for_still_loses_its_passwords() {
        let account = crate::artifacts::test_dir();
        let none = (String::new(), String::new());
        for next in ["start", "undo", "install", "refused"] {
            let kc = Shared::new(&account.path().join(next));
            let l = unfinished_removal(&kc);
            let old = kc.kept();
            let tmp = crate::artifacts::test_dir();
            match next {
                "start" => {
                    another(&l, &kc, tmp.path());
                    assert_eq!(kc.kept(), none);
                }
                "undo" => {
                    let e = l.engine.finish_removal(l.engine.roles.as_ref().unwrap());
                    assert_eq!((e, kc.kept()), (Ok(()), none.clone()));
                }
                "install" => {
                    let roles = l.engine.roles.as_ref().unwrap();
                    let new = l.engine.passwords(roles).unwrap();
                    assert!(new != old && !new.0.is_empty() && kc.kept() == new);
                    // They belong to the next VM now, so no start deletes them.
                    another(&l, &kc, tmp.path());
                    assert_eq!(kc.kept(), new);
                }
                _ => {
                    kc.refuse(true);
                    let app = another(&l, &kc, tmp.path());
                    let e = app.status(&Ctx::background()).last_error;
                    assert!(e.contains("by hand") && e.contains("locked"), "{e}");
                    assert_eq!(kc.kept(), old);
                    kc.refuse(false);
                    another(&l, &kc, tmp.path());
                    assert_eq!(kc.kept(), none);
                }
            }
        }
    }

    #[test]
    fn a_second_undo_finishes_or_names_the_passwords_that_stayed() {
        let account = crate::artifacts::test_dir();
        let kc = Shared::new(account.path());
        kc.refuse(true);
        // The second step finds no plan, so it cannot say that all is gone.
        let l = lab_with(
            SID,
            |r| r.keychain = Box::new(kc.clone()),
            |d, stub| match std::fs::remove_file(d.join(PLAN_FILE)) {
                Ok(()) => Ok(()),
                Err(_) => {
                    receipt(d, &report(stub, &["no desired.json"], ""));
                    Err(RoleError::Exit(4))
                }
            },
        );
        l.built();
        l.store().set("x", "y").unwrap();
        for _ in 0..2 {
            let left = undo_on_page(&l).unwrap().left.unwrap().join(" ");
            assert!(left.contains("securevm-guest-passwords"), "{left}");
            assert!(l.status().last_error.contains("locked"));
            assert_eq!(kc.kept(), ("x".into(), "y".into()));
        }
        kc.refuse(false);
        let left = undo_on_page(&l).unwrap().left.unwrap();
        assert_eq!(left, ["no desired.json"]);
        assert_eq!(kc.kept(), Default::default());
    }

    #[test]
    fn a_removal_that_failed_keeps_the_passwords_for_later_too() {
        let account = crate::artifacts::test_dir();
        let kc = Shared::new(account.path());
        let l = lab_with(
            SID,
            |r| r.keychain = Box::new(kc.clone()),
            |_, _| Err(RoleError::Exit(EXIT_CANCELLED)),
        );
        l.built();
        l.store().set("x", "y").unwrap();
        l.undo().1.unwrap_err();
        // Its files go some other way, and nobody said that the VM did.
        std::fs::remove_file(l.dir().join(PLAN_FILE)).unwrap();
        let tmp = crate::artifacts::test_dir();
        another(&l, &kc, tmp.path());
        assert_eq!(kc.kept(), ("x".into(), "y".into()));
    }

    /// Two sessions of one account can each have a temporary folder of their own,
    /// and they share its keychain.
    #[test]
    fn a_removal_never_deletes_the_passwords_of_a_newer_setup() {
        let account = crate::artifacts::test_dir();
        let kc = Shared::new(account.path());
        let (l, gate) = gated(|r| r.keychain = Box::new(kc.clone()));
        l.store().set(&"x".repeat(32), &"y".repeat(32)).unwrap();
        let old = kc.kept();
        let tmp = crate::artifacts::test_dir();
        let newer = another(&l, &kc, tmp.path());
        let ctx = Ctx::background();
        std::thread::scope(|s| {
            let undo = s.spawn(|| l.undo().1);
            gate.reached("copy");
            // The removal still has to delete them, so no setup can take them up.
            let early = newer.verify(&ctx, &|_, _| {});
            assert!(
                early
                    .as_ref()
                    .is_err_and(|e| e.contains("may still be running")),
                "{early:?}"
            );
            assert_eq!((l.runs(), kc.kept()), (1, old.clone()));
            gate.go.send(()).unwrap();
            gate.reached("role");
            gate.go.send(()).unwrap();
            undo.join().unwrap().unwrap();
        });
        assert_eq!(kc.kept(), Default::default());
        let new = newer.passwords(newer.roles.as_ref().unwrap()).unwrap();
        assert_ne!(new, old);
        assert_eq!(kc.kept(), new);
    }

    /// Two accounts can have one temporary folder, for example `C:\Temp`. Each has its
    /// own lock, so this one cannot tell whether the other's admin step still runs.
    #[cfg(windows)]
    #[test]
    fn a_folder_of_another_account_is_left_alone() {
        let tmp = crate::artifacts::test_dir();
        let other = tmp.path().join("cashpilot-vm-0123456789abcdef");
        drop(crate::artifacts::win::private_dir(&other, SID).unwrap());
        std::fs::write(other.join("params.json"), "{}").unwrap();
        let ours = PrivateFolder::new(tmp.path(), &InstanceId::DEFAULT).unwrap();
        let (ours, lease) = {
            let mut ours = ManuallyDrop::new(ours);
            (ours.path.clone(), ours.lease.take())
        };
        drop(lease);
        let l = lab_with(SID, |r| r.temp_dir = tmp.path().into(), |_, _| Ok(()));
        assert!(!ours.exists(), "the folder of an ended app stayed");
        assert!(other.join("params.json").exists(), "it was deleted");
        assert_eq!(l.status().last_error, "");
    }

    /// The parent gives every account full access, as a folder can that TEMP names.
    #[cfg(windows)]
    #[test]
    fn the_private_folder_takes_no_access_from_its_parent() {
        use crate::artifacts::win::{open, private_to, protect};
        use windows_sys::Win32::Foundation::GENERIC_READ;
        let parent = crate::artifacts::test_dir();
        protect(parent.path(), "D:P(A;OICI;FA;;;WD)").unwrap();
        let user = crate::elevate::token::user_sid().unwrap();
        let check = |p: &Path| private_to(&open(p, GENERIC_READ).unwrap(), &user);
        // An ordinary folder there is open to all, and the check sees it.
        let plain = parent.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert!(check(&plain).is_err());
        let mut folder = PrivateFolder::new(parent.path(), &InstanceId::DEFAULT).unwrap();
        let file = folder.write("params.json", b"{}").unwrap();
        check(&folder.path).unwrap();
        check(Path::new(&file)).unwrap();
        let moved = parent.path().join("moved");
        assert!(std::fs::rename(&folder.path, &moved).is_err());
        folder.remove().unwrap();
        assert!(!folder.path.exists());
    }

    /// An admin step in two parts: it copies its params, then the role runs.
    /// Each part tells `at`, and waits for the test.
    struct Gate {
        at: mpsc::Receiver<&'static str>,
        go: mpsc::Sender<()>,
    }

    fn gated(change: impl FnOnce(&mut Roles)) -> (Lab, Gate) {
        let (tell, at) = mpsc::channel();
        let (go, wait) = mpsc::channel::<()>();
        let (tell, wait) = (Mutex::new(tell), Mutex::new(wait));
        let l = lab_with(SID, change, move |d, stub| {
            let pause = |part| {
                tell.lock().unwrap().send(part).unwrap();
                let end = wait.lock().unwrap().recv_timeout(Duration::from_secs(60));
                end.expect("the test let the step go on");
            };
            let source = arg(stub, if stub.args.len() > 6 { "Params" } else { "Exe" });
            let mut from = std::fs::File::open(&source).unwrap();
            let mut copy = vec![0; 2];
            from.read_exact(&mut copy).unwrap();
            pause("copy");
            from.read_to_end(&mut copy).unwrap();
            assert_eq!(copy, std::fs::read(&source).unwrap());
            assert!(Path::new(&stub.script).exists());
            pause("role");
            if stub.script_name == "remove.ps1" {
                std::fs::remove_file(d.join(PLAN_FILE)).unwrap();
            }
            proof(d, true, 1);
            Ok(())
        });
        l.built();
        (l, Gate { at, go })
    }

    impl Gate {
        fn reached(&self, part: &str) {
            let at = self.at.recv_timeout(Duration::from_secs(60)).unwrap();
            assert_eq!(at, part);
        }
    }

    /// The private folders, without the file that says an action runs.
    fn private(l: &Lab) -> Vec<PathBuf> {
        let all = std::fs::read_dir(l.tmp.path()).unwrap();
        let all = all.map(|e| e.unwrap().path());
        all.filter(|p| p.is_dir()).collect()
    }

    fn folders(l: &Lab) -> usize {
        private(l).len()
    }

    fn until_idle(l: &Lab) {
        let end = Instant::now() + Duration::from_secs(60);
        while !l.status().busy.is_empty() {
            assert!(Instant::now() < end, "the engine stayed busy");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_wait_that_ends_early_keeps_the_step_its_files_and_the_engine() {
        type Action = fn(&Lab, &Ctx) -> Result<(), String>;
        let actions: [(&str, Action); 3] = [
            ("install", |l, c| l.engine.install(c, &|_, _| {})),
            ("verify", |l, c| l.engine.verify(c, &|_, _| {}).map(drop)),
            ("undo", |l, c| {
                let app =
                    SecureVmBindings::new("windows", "en").with_default_engine(l.engine.clone());
                app.secure_vm_undo(c).map(drop)
            }),
        ];
        for (name, action) in actions {
            for part in ["copy", "role"] {
                let (l, gate) = gated(|_| {});
                l.store()
                    .set("x".repeat(32).as_str(), &"y".repeat(32))
                    .unwrap();
                let ctx = Ctx::background();
                let e = std::thread::scope(|s| {
                    let wait = s.spawn(|| action(&l, &ctx));
                    gate.reached("copy");
                    if part == "role" {
                        gate.go.send(()).unwrap();
                        gate.reached("role");
                    }
                    ctx.cancel();
                    wait.join().unwrap().unwrap_err()
                });
                assert!(e.contains("may still be running"), "{name} {part}: {e}");
                let st = l.status();
                assert_eq!((st.busy.as_str(), &st.last_error), (name, &e));
                assert_eq!(folders(&l), 1, "{name} {part}");
                assert!(l.verify().is_err() && l.install().is_err() && l.undo().1.is_err());
                assert_eq!(l.runs(), 1, "a second step started");
                // The step ends well, long after the wait for it.
                if part == "copy" {
                    gate.go.send(()).unwrap();
                    gate.reached("role");
                    assert_eq!(l.status().busy, name);
                }
                gate.go.send(()).unwrap();
                until_idle(&l);
                assert_eq!(folders(&l), 0, "{name} {part}");
                let note = l.status().last_error;
                assert!(note.contains("was not checked"), "{note}");
                assert!(!l.store().get().unwrap().0.is_empty());
            }
        }
    }

    #[test]
    fn each_role_has_a_limit_and_a_step_past_it_keeps_the_engine() {
        assert!(SETUP_WAIT > VM_SETUP_TIMEOUT && REMOVE_WAIT < SETUP_WAIT);
        let short = Duration::from_millis(20);
        let (l, gate) = gated(|r| r.setup_wait = short);
        let e = l.verify().unwrap_err();
        assert!(e.contains("may still be running") && e.contains("deadline"));
        assert_eq!((l.status().busy.as_str(), folders(&l)), ("verify", 1));
        gate.go.send(()).unwrap();
        gate.go.send(()).unwrap();
        until_idle(&l);
        let (l, gate) = gated(|r| r.remove_wait = short);
        let (res, end) = l.undo();
        assert!(res == RemoveResult::default() && end.unwrap_err().contains("deadline"));
        assert_eq!((l.status().busy.as_str(), folders(&l)), ("undo", 1));
        gate.go.send(()).unwrap();
        gate.go.send(()).unwrap();
        until_idle(&l);
    }

    #[test]
    fn a_step_that_ends_after_its_wait_is_not_a_result() {
        // The wait is over before the step ends, and nobody looked at it yet.
        let over = Ctx::background();
        let cancel = over.clone();
        let l = lab_with(
            SID,
            |r| r.poll = Duration::from_secs(60),
            move |d, _| {
                cancel.cancel();
                std::fs::remove_file(d.join(PLAN_FILE)).unwrap();
                Ok(())
            },
        );
        l.built();
        l.store().set("x", "y").unwrap();
        let (res, end) = l.engine.undo(&over, &|_, _| {});
        let e = end.unwrap_err();
        assert!(e.contains("stopped waiting"), "{e}");
        assert_eq!(res, RemoveResult::default());
        until_idle(&l);
        assert_eq!(l.store().get().unwrap(), ("x".into(), "y".into()));
        // The same when the role's limit is what ran out.
        let l = lab_with(
            SID,
            |r| r.setup_wait = Duration::from_millis(20),
            |d, _| {
                std::thread::sleep(Duration::from_millis(30));
                proof(d, true, 1);
                Ok(())
            },
        );
        l.built();
        assert!(l.verify().unwrap_err().contains("stopped waiting"));
        until_idle(&l);
    }

    const APP: &str = "CPD_TEST_APP";
    const STEP: &str = "CPD_TEST_STEP";

    /// This test program again, as the test `name` with `var` set.
    fn again(name: &str, var: &str, value: &Path) -> std::process::Command {
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", &format!("engine::tests::{name}"), "--nocapture"]);
        c.env(var, value);
        c
    }

    fn wait_for(path: &Path) {
        let end = Instant::now() + Duration::from_secs(60);
        while !path.exists() {
            assert!(Instant::now() < end, "{} did not come", path.display());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Not a test of its own: the admin step that [`an_app_ends_here`] starts.
    /// It ends when the test says so, or by itself.
    #[test]
    fn a_step_runs_here() {
        let Some(dir) = std::env::var_os(STEP) else {
            return;
        };
        let dir = PathBuf::from(dir);
        std::fs::write(dir.join("running"), "").unwrap();
        wait_for(&dir.join("end"));
        std::fs::write(dir.join("ended"), "").unwrap();
    }

    /// Not a test of its own: an app that ends while its admin step runs.
    #[test]
    fn an_app_ends_here() {
        let Some(dir) = std::env::var_os(APP) else {
            return;
        };
        let dir = PathBuf::from(dir);
        struct Real(PathBuf);
        impl RoleLauncher for Real {
            fn user_sid(&self) -> Result<String, String> {
                Ok(SID.into())
            }
            fn run(&self, _: &SecureVmStub, hold: File) -> Result<(), RoleError> {
                let mut step = again("a_step_runs_here", STEP, &self.0);
                crate::elevate::run_held(step.env_remove(APP), hold)
            }
        }
        let l = lab_with(
            SID,
            |r| {
                r.temp_dir = dir.join("tmp");
                r.launcher = Arc::new(Real(dir.clone()));
            },
            |_, _| Ok(()),
        );
        l.built();
        std::thread::spawn(move || l.verify());
        wait_for(&dir.join("running"));
        std::process::exit(0);
    }

    #[test]
    fn a_new_app_waits_for_the_step_of_the_last_one_and_cleans_up_after_it() {
        let shared = crate::artifacts::test_dir();
        let dir = shared.path();
        let tmp = dir.join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        // Not from an action of this VM.
        let others = ["cashpilot-vm-two-0123456789abcdef", "cashpilot-vm-notes"];
        for n in others {
            std::fs::create_dir(tmp.join(n)).unwrap();
        }
        let end = again("an_app_ends_here", APP, dir)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(end.success());
        let params = || {
            let dirs = std::fs::read_dir(&tmp).unwrap();
            dirs.filter(|e| e.as_ref().unwrap().path().join("params.json").exists())
                .count()
        };
        assert_eq!(params(), 1, "the app cleaned up, so this proves nothing");
        let start = || {
            let l = lab_with(
                SID,
                |r| r.temp_dir = tmp.clone(),
                |d, _| {
                    proof(d, true, 1);
                    Ok(())
                },
            );
            l.built();
            l
        };
        let l = start();
        assert!(l.status().last_error.contains("may still be running"));
        assert!(l.verify().unwrap_err().contains("may still be running"));
        assert!(l.undo().1.is_err() && l.status().busy.is_empty());
        assert_eq!((l.runs(), params()), (0, 1));
        std::fs::write(dir.join("end"), "").unwrap();
        wait_for(&dir.join("ended"));
        // The step's process ends right after that.
        let limit = Instant::now() + Duration::from_secs(60);
        while l.verify().is_err() {
            assert!(Instant::now() < limit, "{}", l.status().last_error);
        }
        assert_eq!((l.runs(), params()), (1, 0));
        // A start alone cleans up too.
        let old = tmp.join("cashpilot-vm-0123456789abcdef");
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("params.json"), "{}").unwrap();
        let l = start();
        assert!(!old.exists() && l.status().last_error.is_empty());
        assert!(others.iter().all(|n| tmp.join(n).is_dir()));
    }

    #[test]
    fn a_wait_cancelled_before_the_prompt_starts_nothing() {
        let l = lab(|_| Ok(()));
        l.built();
        let ctx = Ctx::background();
        ctx.cancel();
        assert!(l.engine.verify(&ctx, &|_, _| {}).is_err());
        assert_eq!((l.runs(), folders(&l)), (0, 0));
        assert!(l.status().busy.is_empty());
    }

    #[test]
    fn a_launcher_that_breaks_leaves_the_engine_busy() {
        let l = lab(|_| panic!("expected by this test"));
        l.built();
        assert!(l.verify().unwrap_err().contains("may still be running"));
        assert_eq!((l.status().busy.as_str(), folders(&l)), ("verify", 1));
        assert!(l.undo().1.is_err());
        assert_eq!(l.runs(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_private_folder_that_stays_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        for ok in [true, false] {
            let l = lab_with(
                SID,
                |_| {},
                move |d, stub| {
                    let folder = Path::new(&stub.script).parent().unwrap();
                    mode(folder, 0o500);
                    proof(d, true, 1);
                    if ok { Ok(()) } else { Err(RoleError::Exit(1)) }
                },
            );
            l.built();
            assert_eq!(l.verify().is_ok(), ok);
            let Some(folder) = private(&l).pop() else {
                return; // root deletes it anyway
            };
            mode(&folder, 0o700);
            let st = l.status();
            assert!(st.busy.is_empty());
            let want = format!("delete {} by hand", folder.display());
            assert!(st.last_error.contains(&want), "{}", st.last_error);
            assert_eq!(st.last_error.contains("code 1"), !ok);
        }
    }

    #[test]
    fn nothing_asks_for_approval_when_preparation_fails() {
        let bad_sid = lab_as("invalid", |_| Ok(()));
        let with = |change: fn(&mut Roles)| lab_with(SID, change, |_, _| Ok(()));
        let no_exe = with(|r| r.exe = "missing.exe".into());
        let no_temp = with(|r| r.temp_dir = r.temp_dir.join("missing"));
        let locked = with(|r| {
            let kc = FakeKeychain::default();
            kc.set_get_error(Some(
                cashpilot_desktop_app::traits::keychain::KeychainError::Unavailable(
                    "locked".into(),
                ),
            ));
            r.keychain = Box::new(kc);
        });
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
            ago(-1),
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

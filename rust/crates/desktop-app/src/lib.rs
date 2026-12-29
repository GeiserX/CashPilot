//! Wave 0 shared Desktop application core (`cashpilot-desktop-app`).
//!
//! Owns B19a rows: L01–L03, L08–L12, E01, E14, D12, D15, and K06, plus the five
//! engine traits (container runtime, LAN fence, firewall, OS service registrar,
//! keychain) with honest unavailable production stubs and feature-gated fakes
//! (`feature = "fakes"` / `cfg(test)`) for Wave 1 crates (B19b–B19j).

#![deny(unsafe_code)]

mod activity_notices;
pub mod app;
pub mod credentials;
pub mod engine_state;
pub mod events;
pub mod i18n;
mod image_notices;
pub mod language;
pub mod links;
pub mod logs;
pub mod not_ready;
pub mod notifications;
pub mod running;
pub mod secret_copy;
pub mod securevm;
pub mod securevm_sweep;
pub mod settings;
pub mod state;
pub mod traits;
pub mod window_fit;

use crate::i18n::{join, say};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::Path;

pub use activity_notices::activity_notifications;
pub use app::{
    CatalogEntryMeta, DesktopApp, DeviceLinkMeta, Engines, HiddenTexts, PairingSlotClearStatus,
    StartupOptions, clear_pairing_credential, device_hostname, image_outdated,
    pairing_slot_owner_id, publish_pairing_credential, read_pairing_owned, split_image,
};
pub use credentials::{
    CredentialError, credentials_on, decode_credentials_blob, decrypt_field, delete_credentials,
    delete_credentials_with_key, encode_credentials_blob, encrypt_field, get_credentials,
    list_credential_slugs, save_credentials, save_credentials_keeping,
};
#[cfg(any(test, feature = "fakes"))]
pub use events::RecordingEventSink;
pub use events::{
    AppEvent, ERR_SETTINGS_LOCKED, ERR_STILL_STARTING, EVENT_APP_CHANGED, EVENT_APP_ERROR,
    EVENT_APP_NOTICE, EventSink, NoopEventSink,
};
pub use language::{LanguageOption, LanguageState, shipped_languages, tray_labels_for};
pub use links::{address_without_login, check_link, server_link, shown_address};
pub use logs::{
    DEFAULT_LOG_CAP_BYTES, LOGS_SUBDIR, RotatingLogWriter, ensure_logs_dir, logs_dir,
    read_log_tail, rotated_path,
};
pub use not_ready::{Engine, NOT_READY, NotReady, not_ready};
pub use notifications::{
    Notification, NotificationInputs, build_notifications, deadline_notifications,
    runtime_notification,
};
pub use running::{Due, RunningWork, SHUTDOWN_WAIT, Work};
pub use secret_copy::{
    CLEAR_AFTER, ClipboardFailed, Copied, KEY_MASK, LastCopy, NotCopied, SecretClipboard,
    SecretCopier, SecretName, fleet_snippets,
};
pub use settings::{
    CollectorSetting, DesktopConfigView, EnvSetting, IP_QUALITY_LISTS, IpChecksView, IpGeoStatus,
    IpQualityListStatus, MAX_MINER_DEVICES, SUPPORTED_CURRENCIES, SaveSettingsOutcome,
    SettingsState, bare_host, clean_ip_checks_mode, cleartext_allowed, first_lan_address,
    fleet_url_for, is_metadata_ip, is_supported_currency, join_host_port, proxied_only,
    supported_currencies, validate_miners_list, validate_new_server_url, validate_server_url,
};
pub use state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, NotOffered, PendingDeviceLink,
    ReminderItem, RemindersView, RouteState, ServiceCopy,
};
pub use traits::{
    BoundContainerSession, BoxFuture, CatalogProvider, ContainerDetails, ContainerError,
    ContainerEvent, ContainerInfo, ContainerRuntime, ContainerShape, ContainerStats, DataMount,
    DeploySpec, DirectHold, DirectServices, DirectSettled, DirectStart, EmptyCatalogProvider,
    FenceNetwork, FenceStatus, FilteredNetwork, Firewall, FirewallError, FirewallRuleGuard,
    FirewallRuleSpec, FirewallRuleState, HeldSlug, HoldStep, JoinRequest, JoinResult, Keychain,
    KeychainBackendAdapter, KeychainError, LanFence, LocalImage, MarkStopped, MountSpec,
    NOT_ON_NETWORK, NoopSchedulerProvider, NoopUpstreamProvider, OsKeychainEngine, PairingEnroller,
    PairingError, PortMapping, RegistrarError, RemovalPlan, RemovalResult, RemoveOptions,
    RouteError, RuntimeStatus, STAND_IN_REASON, SchedulerProvider, ServiceDefinition,
    ServiceRegistrar, ServiceScope, ServiceStatus, ServiceTrigger, SlugLocker, SlugReleaseGuard,
    StartGate, StopNote, TakenContainer, TakenMount, TakenRole, UnavailableContainerRuntime,
    UnavailableFirewall, UnavailableLanFence, UnavailablePairingEnroller,
    UnavailableServiceRegistrar, UpstreamProvider, WalletFile, WalletReport, WalletWords,
    add_stats, stopped_by_user, wait_for_lock,
};
#[cfg(any(test, feature = "fakes"))]
pub use traits::{
    FakeCatalogProvider, FakeContainerRuntime, FakeDirectStart, FakeFirewall, FakeKeychain,
    FakeLanFence, FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar,
    FakeUpstreamProvider, open_gate,
};
pub use window_fit::{
    DomReadyPlan, WINDOW_HEIGHT, WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH, WINDOW_WIDTH, WindowFit,
    fit_window, logical_pixels,
};

/// Write the note `name` in `dir`, for this user only: whole or not at all, because a part of it,
/// or none, says something else. When this returns, a power cut does not lose it either, so a
/// step that needs the note can follow. `name` has no `+`.
pub fn write_note(dir: &Path, name: &str, content: &str) -> std::io::Result<()> {
    let missing: Vec<&Path> = dir
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty() && !d.is_dir())
        .collect();
    if !missing.is_empty() {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for folder in missing.into_iter().rev() {
            match builder.create(folder) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && folder.is_dir() => {}
                made => made?,
            }
            // It is a name in the one above it. When that is not safe, the folder goes again: a
            // later try would take one that is there for safe.
            let above = folder.parent().filter(|p| !p.as_os_str().is_empty());
            sync_dir(above.unwrap_or(Path::new("."))).inspect_err(|_| {
                let _ = std::fs::remove_dir(folder);
            })?;
        }
    }
    let new = dir.join(format!("{name}+new"));
    // What is left of an earlier try can be anything, so nothing is written into it.
    if_there(&new, std::fs::remove_file(&new))?;
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&new)?;
    let written = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| std::fs::rename(&new, dir.join(name)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&new);
        })?;
    sync_dir(dir)
}

/// Remove the note `name` from `dir`, so that a power cut does not bring it back. No note is no
/// error, and the folder is made safe all the same: an earlier try can have failed right there. Something that is not a folder in the place of `dir` is one, as for a read.
pub fn remove_note(dir: &Path, name: &str) -> std::io::Result<()> {
    let note = dir.join(name);
    if_there(&note, std::fs::remove_file(&note))?;
    if_there(dir, sync_dir(dir)).map(drop)
}

/// `answer` is what the system said about the note or folder `path`. `None`: it is certain that
/// nothing is there. Everything that reads or removes notes asks this, because a note that is
/// taken for none lets a start go out.
pub fn if_there<T>(path: &Path, answer: std::io::Result<T>) -> std::io::Result<Option<T>> {
    if_there_as(path, answer, |at| match std::fs::metadata(at) {
        // A link that leads nowhere is something all the same.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::symlink_metadata(at).map(|_| false)
        }
        found => found.map(|m| m.is_dir()),
    })
}

/// The rule of [`if_there`]. `is_folder` looks at one path, and fails with `NotFound` when nothing
/// has that name.
///
/// "Not found" alone is no proof: when a file is in the place of a folder above `path`, Windows
/// says the same, where other systems say "not a directory". So the nearest thing above `path`
/// that exists has to be a folder.
fn if_there_as<T>(
    path: &Path,
    answer: std::io::Result<T>,
    is_folder: impl Fn(&Path) -> std::io::Result<bool>,
) -> std::io::Result<Option<T>> {
    use std::io::{Error, ErrorKind::NotADirectory, ErrorKind::NotFound};
    let missing = match answer {
        Err(e) if e.kind() == NotFound => e,
        answer => return answer.map(Some),
    };
    for at in path.ancestors().filter(|at| !at.as_os_str().is_empty()) {
        match is_folder(at) {
            Err(e) if e.kind() == NotFound => {}
            Err(e) => return Err(Error::new(e.kind(), format!("{}: {e}", at.display()))),
            // It is there, and still it could not be read.
            Ok(_) if at == path => return Err(missing),
            Ok(true) => return Ok(None),
            Ok(false) => {
                let why = say(
                    "go.runtime.recover.notFolder",
                    &[("path", &at.display().to_string())],
                );
                return Err(Error::new(NotADirectory, why));
            }
        }
    }
    // Nothing above it exists, not even its drive. Without a root it is below the current folder.
    if path.has_root() {
        Err(missing)
    } else {
        Ok(None)
    }
}

/// Make the names in `dir` survive a power cut. Windows has no such call for a folder.
pub fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Label on each container that a deploy makes: which attempt made it. No two attempts have the
/// same value, and it is in the [`OpenDeploy`] before the container can exist.
pub const LABEL_ATTEMPT: &str = "cashpilot.attempt";

/// The note of a deploy, written before it touches a container: which containers it is about, and
/// how far it is. While it is there, a recovery either undoes the deploy or finishes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenDeploy {
    pub service: String,
    /// The ID of the container that it replaces. Empty when there is none.
    pub old: String,
    /// The value of [`LABEL_ATTEMPT`] on the old one: what is made again from it has it too.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old_attempt: String,
    /// The last start of the old one, when an undo has to start it again. Empty when it did not
    /// run, or when the user stopped the service since.
    pub started_at: String,
    /// The value of [`LABEL_ATTEMPT`] on the new one. Empty when that is not known, and then
    /// nothing proves which container the deploy made.
    pub attempt: String,
    /// The new one is the one to keep, and only the old one still has to go. Until then no
    /// success was reported, and the deploy is undone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    /// It comes from a note without an endpoint, which is over together with it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared: bool,
}

impl OpenDeploy {
    /// Whether this deploy, of the container `copy`, made or replaced the listed one, or that was
    /// made again from the replaced one. Labels can be copied to another engine, and there the
    /// one with the label of the old container is the service itself. So that label counts only
    /// for the one that is still set aside.
    fn names(&self, copy: &str, (id, name, labels): Listed<'_>) -> bool {
        if !self.old.is_empty() && self.old == id {
            return true;
        }
        let label = |key: &str| labels.get(key).map_or("", String::as_str);
        let made_in = label(LABEL_ATTEMPT);
        if made_in.is_empty()
            || label("cashpilot.managed") != "true"
            || label("cashpilot.runtime") != "existing-docker"
            || label("cashpilot.service") != self.service
        {
            return false;
        }
        let aside = || name.trim_start_matches('/').strip_suffix(SET_ASIDE_SUFFIX) == Some(copy);
        made_in == self.attempt || made_in == self.old_attempt && aside()
    }

    /// Whether the old container, which has its name back, has to be started: it ran before the
    /// deploy and nobody has started it since. `up` and `started_at` are what Docker says of it
    /// now. An error: what Docker did not say.
    pub fn starts_old(&self, up: Option<bool>, started_at: &str) -> Result<bool, &'static str> {
        if up.ok_or("state")? || self.started_at.is_empty() {
            return Ok(false);
        }
        if started_at.is_empty() {
            return Err("last start");
        }
        // Docker never started it, so it did not run before the deploy either.
        if started_at.starts_with("0001-01-01") {
            return Ok(false);
        }
        Ok(started_at == self.started_at)
    }
}

/// What the notes say about the last deploy of a container name. `shared`: the note names no
/// endpoint, so it can be about another Docker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unfinished {
    No,
    /// It is not finished, and nothing says which containers it is about. The one that it
    /// replaces was running.
    Empty {
        shared: bool,
    },
    /// There is a note that says nothing: its file, and why.
    Unreadable {
        why: String,
        shared: bool,
    },
    /// It has to be undone.
    Open(OpenDeploy),
    /// It succeeded, and has to be finished.
    Done(OpenDeploy),
}

/// What a recovery did with the last deploy of a container name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// Nothing that the user has to know.
    Nothing,
    /// The deploy is undone.
    Undone(Back),
    /// A container that an earlier deploy had replaced is removed. Its volumes stay.
    RemovedLeft,
    /// A container that an earlier deploy had set aside has its name back, and is not started.
    PutBack,
    /// It is over, and the user has to know this.
    Told(String),
    /// Nothing more can be done without the user, and why. `each_time`: it is said at every
    /// pass, because two copies run.
    Stays { why: String, each_time: bool },
}

impl Recovery {
    /// What it did with the last deploy of `name`, for the user. Empty when there is nothing to
    /// say.
    pub fn text(&self, name: &str) -> String {
        let aside = format!("{name}{SET_ASIDE_SUFFIX}");
        match self {
            Self::Nothing => String::new(),
            Self::Undone(Back::None) => join(
                &say("go.runtime.recover.firstUndone", &[("name", name)]),
                &say("go.runtime.recover.hintDeploy", &[("name", name)]),
            ),
            Self::Undone(back) => join(
                &say("go.runtime.recover.undone", &[("name", name)]),
                &back.text(),
            ),
            Self::RemovedLeft => say("go.runtime.aside.removedLeft", &[("name", &aside)]),
            Self::PutBack => say(
                "go.runtime.aside.putBack",
                &[("name", name), ("aside", &aside)],
            ),
            Self::Told(why) | Self::Stays { why, .. } => why.clone(),
        }
    }
}

/// What became of the container that an undone deploy was to replace. It has its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Back {
    /// There was none: the only container was the new one, and that one is removed.
    None,
    /// It runs, and the undo did not start it.
    Runs,
    Started,
    /// It is stopped, as it was, or as the user wanted since.
    Stopped,
    /// It runs only behind the LAN fence, whose guard starts it.
    Guard,
    /// Somebody made it again since, and it is down although it ran before.
    Down,
    /// It may not run from this computer's own IP now.
    Refused(String),
    /// Its start failed. The note stays, and a later pass tries again.
    NotStarted(String),
}

impl Back {
    /// What became of it, for the user.
    pub fn text(&self) -> String {
        let key = match self {
            Self::None => return String::new(),
            Self::Runs => "go.runtime.recover.backRuns",
            Self::Started => "go.runtime.aside.previousRunning",
            Self::Stopped => "go.runtime.aside.previousStopped",
            Self::Guard => "go.runtime.recover.backGuard",
            Self::Down => "go.runtime.recover.backAgain",
            Self::Refused(why) => {
                return say("go.runtime.recover.backRefused", &[("why", why)]);
            }
            Self::NotStarted(why) => {
                return say("go.runtime.aside.previousNotStarted", &[("error", why)]);
            }
        };
        say(key, &[])
    }

    /// Whether it is down although it ran before, and nobody starts it soon.
    pub fn stays_down(&self) -> bool {
        matches!(self, Self::Down | Self::Refused(_) | Self::NotStarted(_))
    }
}

/// Which engine the notes and marks of a session are about: the name of its folder. Without a
/// session it is the engine that was asked last, which only says where to look first.
#[derive(Debug, Clone, Default)]
pub struct EngineOf {
    session: Option<String>,
    last: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl EngineOf {
    /// For a session with `engine`. It stays that one, whatever is asked later.
    pub fn on(&self, engine: &str) -> Self {
        self.asked(engine);
        Self {
            session: Some(engine.to_owned()),
            last: std::sync::Arc::clone(&self.last),
        }
    }

    pub fn asked(&self, engine: &str) {
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(engine.to_owned());
    }

    pub fn name(&self) -> Option<String> {
        self.session.clone().or_else(|| {
            let last = self.last.lock();
            last.unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        })
    }
}

/// The folders in `root` that hold what is noted about one engine each, by name. Their names begin
/// with `id-` or `addr-`: a folder for notes can have other things in it.
pub fn engine_folders(root: &Path) -> Result<Vec<String>, String> {
    let mut all = noted_in(root)?;
    all.retain(|name| name.starts_with("id-") || name.starts_with("addr-"));
    Ok(all)
}

/// The names of the notes in `dir`, sorted.
pub fn noted_in(dir: &Path) -> Result<Vec<String>, String> {
    let failed = |e: std::io::Error| format!("read {}: {e}", dir.display());
    let entries = if_there(dir, std::fs::read_dir(dir)).map_err(failed)?;
    let entries = entries.into_iter().flatten().collect::<Result<Vec<_>, _>>();
    let names = entries.map_err(failed)?.into_iter();
    Ok(note_names(
        names.map(|e| e.file_name().to_string_lossy().into_owned()),
    ))
}

/// One note, as [`OpenDeploys::all`] finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Noted {
    /// The container name.
    pub name: String,
    pub note: Unfinished,
    /// It is in the folder of the engine that was asked. Before one was asked, none is.
    pub own: bool,
    folder: std::path::PathBuf,
}

impl Noted {
    /// Whether it says something about the engine that has the containers `all`. The ID of an
    /// engine can change, and then its notes are in the folder of the old one. What proves that
    /// they are its own is a container that one names (see [`OpenDeploy::names`]).
    pub fn is_about<'a>(&self, mut all: impl Iterator<Item = Listed<'a>>) -> bool {
        self.own
            || match &self.note {
                Unfinished::Open(note) | Unfinished::Done(note) => {
                    all.any(|c| note.names(&self.name, c))
                }
                Unfinished::Empty { .. } | Unfinished::Unreadable { .. } => {
                    let aside = format!("{}{SET_ASIDE_SUFFIX}", self.name);
                    all.any(|(_, name, _)| {
                        let name = name.trim_start_matches('/');
                        name == self.name || name == aside
                    })
                }
                Unfinished::No => false,
            }
    }
}

/// The notes of every engine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllDeploys {
    pub notes: Vec<Noted>,
    /// The folders that cannot be read, and why. They can have a note about any container.
    pub unread: Vec<String>,
}

/// The [`OpenDeploy`]s by container name. With a folder they outlive the app; without one they
/// are in memory only. Each engine has a folder of its own: a container that one Docker does not
/// have can exist on another. A note in `root` itself is for an engine that is not known.
///
/// Who changes something in Docker takes the notes [`OpenDeploys::on`] the engine of its session.
#[derive(Debug, Clone, Default)]
pub struct OpenDeploys {
    kept: std::sync::Arc<Kept>,
    engine: EngineOf,
    /// The notes of this engine that are in the folder of another one: where each is.
    found: BTreeMap<String, std::path::PathBuf>,
    /// By name, the ones elsewhere that can be about this engine, and why nobody knows.
    unclear: BTreeMap<String, String>,
    /// The folders elsewhere that cannot be read.
    unread: Vec<String>,
}

#[derive(Debug, Default)]
struct Kept {
    root: std::sync::OnceLock<std::path::PathBuf>,
    mem: std::sync::Mutex<BTreeMap<String, OpenDeploy>>,
    /// The deploys whose service the user stopped, when that could not be saved in the note.
    stopped: std::sync::Mutex<UnsavedStops>,
}

/// By the folder of the note and the container name: two engines can have one of the same name.
type UnsavedStops = BTreeMap<(std::path::PathBuf, String), UnsavedStop>;

/// What [`OpenDeploys::stop_wanted`] could not write.
#[derive(Debug, Clone)]
struct UnsavedStop {
    open: OpenDeploy,
}

impl UnsavedStop {
    /// Whether it is about the deploy of `note`.
    fn is_of(&self, note: &Unfinished) -> bool {
        match note {
            Unfinished::Open(open) => {
                open.old == self.open.old && open.attempt == self.open.attempt
            }
            // The app of 2.x wrote no more than that a deploy was open.
            Unfinished::Empty { shared: true } => self.open.shared && self.open.attempt.is_empty(),
            _ => false,
        }
    }
}

impl OpenDeploys {
    /// Keep them in `root`. Only the first call counts.
    pub fn set_root(&self, root: std::path::PathBuf) {
        let _ = self.kept.root.set(root);
    }

    pub fn engine(&self) -> &EngineOf {
        &self.engine
    }

    /// The notes for a session with `engine`. They stay with it: another engine at the same address
    /// changes nothing for a deploy that is under way.
    pub fn on(&self, engine: &str) -> Self {
        Self {
            kept: std::sync::Arc::clone(&self.kept),
            engine: self.engine.on(engine),
            ..Self::default()
        }
    }

    /// Whether something is noted for another engine, so that [`OpenDeploys::find`] needs the
    /// containers of this one.
    pub fn others(&self) -> bool {
        self.all().notes.iter().any(|n| !n.own)
    }

    /// Look for the notes of this engine in the folders of other ones. `all`: every container that
    /// it has.
    pub fn find<'a>(&mut self, all: impl Iterator<Item = Listed<'a>> + Clone) {
        let AllDeploys { notes, unread } = self.all();
        self.unread = unread;
        for n in notes.into_iter().filter(|n| !n.own) {
            if !n.is_about(all.clone()) {
                continue;
            }
            let unclear = match n.note {
                Unfinished::Unreadable { why, .. } => why,
                Unfinished::Empty { .. } => damaged(&n.folder.join(&n.name)),
                _ => {
                    self.found.entry(n.name).or_insert(n.folder);
                    continue;
                }
            };
            self.unclear.entry(n.name).or_insert(unclear);
        }
    }

    /// Nobody can look for the notes of this engine in the folders of other ones, and why. Each
    /// one there can be about it.
    pub fn not_found(&mut self, why: &str) {
        let AllDeploys { notes, unread } = self.all();
        self.unread = unread;
        let others = notes.into_iter().filter(|n| !n.own);
        self.unclear = others.map(|n| (n.name, why.to_owned())).collect();
    }

    /// Why nobody knows whether the folder of another engine has a note about `name` here.
    pub fn elsewhere(&self, name: &str) -> Option<&String> {
        self.unclear.get(name).or_else(|| self.unread.first())
    }

    /// The notes about containers of the engine of this session, wherever they are.
    pub fn here(&self) -> Vec<Noted> {
        let mut notes = self.all().notes;
        notes.retain(|n| n.own || self.found.get(&n.name) == Some(&n.folder));
        notes
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, OpenDeploy>> {
        let mem = self.kept.mem.lock();
        mem.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The folder of the note about `name`: where it is, or where a new one goes.
    fn place(&self, root: &Path, name: &str) -> Result<std::path::PathBuf, String> {
        let there = |dir: &Path| {
            let file = dir.join(name);
            !matches!(if_there(&file, file.symlink_metadata()), Ok(None))
        };
        let own = self.engine.name().map(|engine| root.join(engine));
        let own = own.ok_or_else(|| say("go.runtime.lock.starting", &[]))?;
        Ok(match self.found.get(name) {
            Some(found) if !there(&own) && there(found) => found.clone(),
            _ => own,
        })
    }

    fn stopped(&self) -> std::sync::MutexGuard<'_, UnsavedStops> {
        let stopped = self.kept.stopped.lock();
        stopped.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The user stops the service of the deploy `open` of `name`, so an undo must not start the
    /// old container. When that cannot be saved, it counts all the same while the app runs, and
    /// [`OpenDeploys::save_stop`] tries again.
    pub fn stop_wanted(&self, name: &str, mut open: OpenDeploy) -> Result<(), String> {
        open.started_at.clear();
        let saved = self.write(name, &open);
        if saved.is_err()
            && let Some(root) = self.kept.root.get()
            && let Ok(folder) = self.place(root, name)
        {
            let unsaved = UnsavedStop { open };
            self.stopped().insert((folder, name.to_owned()), unsaved);
        }
        saved
    }

    /// The service and the container of each stop that is not in its note yet, on every engine.
    pub fn unsaved_stops(&self) -> Vec<(String, String)> {
        let stopped = self.stopped();
        let named = stopped
            .iter()
            .map(|((_, name), stop)| (stop.open.service.clone(), name.clone()));
        let each_once: BTreeSet<_> = named.collect();
        each_once.into_iter().collect()
    }

    /// Try once more to save the stops of `name`, so that they still count after the next start of
    /// the app. The caller has the lock of the service: no process writes a newer note meanwhile.
    pub fn save_stop(&self, name: &str) {
        let _one_at_a_time = self.lock();
        let Some(root) = self.kept.root.get() else {
            return;
        };
        let mut stops = self.stopped().clone();
        stops.retain(|(_, of), _| of == name);
        for (at, stop) in stops {
            let folder = &at.0;
            let note = match read_open(&folder.join(name), false) {
                Unfinished::No => read_open(&root.join(name), true),
                note => note,
            };
            let saved = match note {
                Unfinished::Unreadable { .. } => false,
                // The deploy is over, or a newer one took its place.
                note if !stop.is_of(&note) => true,
                _ => serde_json::to_string(&stop.open)
                    .map_err(std::io::Error::from)
                    .and_then(|text| write_note(folder, name, &text))
                    .is_ok(),
            };
            if saved {
                self.stopped().remove(&at);
            }
        }
    }

    /// `note` about `name`, which is in `folder`, with a stop since then that could not be saved
    /// in it. For a note that says nothing about its engine, `folder` is the one of this engine.
    fn with_stop(&self, folder: &Path, name: &str, mut note: Unfinished) -> Unfinished {
        let stopped = self.stopped();
        let stop = stopped.get(&(folder.to_owned(), name.to_owned()));
        let Some(stop) = stop.filter(|stop| stop.is_of(&note)) else {
            return note;
        };
        match &mut note {
            Unfinished::Open(open) => open.started_at.clear(),
            _ => return Unfinished::Open(stop.open.clone()),
        }
        note
    }

    /// Record `open` as the deploy of `name`, in place of an earlier one.
    pub fn write(&self, name: &str, open: &OpenDeploy) -> Result<(), String> {
        let mut mem = self.lock();
        let Some(root) = self.kept.root.get() else {
            mem.insert(name.to_owned(), open.clone());
            return Ok(());
        };
        let dir = self.place(root, name).map_err(|e| {
            say(
                "go.runtime.recover.noteNotSaved",
                &[
                    ("name", name),
                    ("path", &root.display().to_string()),
                    ("error", &e),
                ],
            )
        })?;
        serde_json::to_string(open)
            .map_err(std::io::Error::from)
            .and_then(|text| write_note(&dir, name, &text))
            .map_err(|e| {
                say(
                    "go.runtime.recover.noteNotSaved",
                    &[
                        ("name", name),
                        ("path", &dir.display().to_string()),
                        ("error", &e.to_string()),
                    ],
                )
            })?;
        // What this one says is newer.
        self.stopped().remove(&(dir, name.to_owned()));
        Ok(())
    }

    /// What the notes say about `name`. One in the folder of this engine wins over one of it
    /// elsewhere, and that one over one without an engine.
    pub fn unfinished(&self, name: &str) -> Unfinished {
        let mem = self.lock();
        let Some(root) = self.kept.root.get() else {
            let open = mem.get(name).cloned();
            return open.map_or(Unfinished::No, how_far);
        };
        let unclear = |why: &String, shared| Unfinished::Unreadable {
            why: why.clone(),
            shared,
        };
        let own = self.engine.name();
        let mut dirs: Vec<_> = own.iter().map(|engine| root.join(engine)).collect();
        if self.engine.session.is_some() {
            dirs.extend(self.found.get(name).cloned());
        } else {
            match engine_folders(root) {
                Ok(all) => dirs.extend(all.iter().map(|engine| root.join(engine))),
                Err(why) => return unclear(&why, false),
            }
        }
        for dir in dirs {
            let note = read_open(&dir.join(name), false);
            if note != Unfinished::No {
                return self.with_stop(&dir, name, note);
            }
        }
        // It can say something else than one without an engine.
        if let Some(why) = self.elsewhere(name) {
            return unclear(why, true);
        }
        let note = read_open(&root.join(name), true);
        match own {
            Some(engine) => self.with_stop(&root.join(engine), name, note),
            None => note,
        }
    }

    /// Whether this engine has a note about `name`. One that can be about another Docker does not
    /// count, and blocks nothing here.
    pub fn pending(&self, name: &str) -> bool {
        !matches!(
            self.unfinished(name),
            Unfinished::No
                | Unfinished::Empty { shared: true }
                | Unfinished::Unreadable { shared: true, .. }
        )
    }

    /// Why the container `name`, one of `all`, waits for the end of a deploy. When the app itself
    /// wants to start it, a note elsewhere that cannot be read is a reason too.
    fn waits<'a>(
        &self,
        name: &str,
        all: impl Iterator<Item = Listed<'a>> + Clone,
        by: StartedBy,
    ) -> Option<String> {
        let (open, unread) = if self.engine.session.is_some() || self.kept.root.get().is_none() {
            (self.pending(name), self.elsewhere(name).cloned())
        } else {
            let AllDeploys { notes, unread } = self.all();
            let mut of_name = notes.iter().filter(|n| n.name == name);
            let open = of_name.any(|n| n.is_about(all.clone()));
            (open, unread.into_iter().next())
        };
        if open {
            return Some(say("go.runtime.recover.open", &[("name", name)]));
        }
        let why = &unread.filter(|_| by == StartedBy::App)?;
        Some(say("go.runtime.recover.notesUnread", &[("why", why)]))
    }

    /// The deploy of `name` is over. `shared`: its note came from one without an engine, which
    /// goes first, because only the other one says so. Any other note without an engine stays:
    /// it can be about another Docker.
    pub fn over(&self, name: &str, shared: bool) -> Result<(), String> {
        let mut mem = self.lock();
        let done = match self.kept.root.get() {
            None => Ok(()),
            Some(root) => (if shared {
                remove_note(root, name)
            } else {
                Ok(())
            })
            .map_err(|e| e.to_string())
            .and_then(|()| self.place(root, name))
            .and_then(|dir| remove_note(&dir, name).map_err(|e| e.to_string())),
        };
        if done.is_ok() {
            mem.remove(name);
        }
        done.map_err(|e| {
            say(
                "go.runtime.recover.noteNotRemoved",
                &[("name", name), ("error", &e)],
            )
        })
    }

    /// Every note of every engine, by container name. Those without an engine are not among them.
    pub fn all(&self) -> AllDeploys {
        let Some(root) = self.kept.root.get() else {
            let noted = |(name, open): (&String, &OpenDeploy)| Noted {
                name: name.clone(),
                note: how_far(open.clone()),
                own: true,
                folder: std::path::PathBuf::new(),
            };
            let notes = self.lock().iter().map(noted).collect();
            let unread = Vec::new();
            return AllDeploys { notes, unread };
        };
        let mut all = AllDeploys::default();
        let last = self.engine.name();
        let folders = engine_folders(root).unwrap_or_else(|why| {
            all.unread.push(why);
            Vec::new()
        });
        for engine in folders {
            let folder = root.join(&engine);
            let own = last.as_ref().is_some_and(|last| *last == engine);
            match noted_in(&folder) {
                Err(why) => all.unread.push(why),
                Ok(names) => all.notes.extend(names.into_iter().filter_map(|name| {
                    let note = read_open(&folder.join(&name), false);
                    let folder = folder.clone();
                    (note != Unfinished::No).then_some(Noted {
                        name,
                        note,
                        own,
                        folder,
                    })
                })),
            }
        }
        all.notes.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }
}

fn how_far(open: OpenDeploy) -> Unfinished {
    if open.done {
        Unfinished::Done(open)
    } else {
        Unfinished::Open(open)
    }
}

fn damaged(file: &Path) -> String {
    let path = file.display().to_string();
    say("go.runtime.recover.noteDamaged", &[("path", &path)])
}

/// What the note `file` says. `shared`: it is without an engine, and says only that a deploy was
/// open.
fn read_open(file: &Path, shared: bool) -> Unfinished {
    let unreadable = |why: &str| Unfinished::Unreadable {
        why: format!("{}: {why}", file.display()),
        shared,
    };
    let broken = || Unfinished::Unreadable {
        why: damaged(file),
        shared,
    };
    match if_there(file, std::fs::read_to_string(file)) {
        Ok(None) => Unfinished::No,
        Err(e) => unreadable(&e.to_string()),
        Ok(Some(text)) if text.is_empty() => Unfinished::Empty { shared },
        Ok(Some(_)) if shared => broken(),
        Ok(Some(text)) => match serde_json::from_str::<OpenDeploy>(&text) {
            // It has to name a container.
            Ok(open)
                if !open.service.is_empty()
                    && !(open.old.is_empty() && open.attempt.is_empty()) =>
            {
                how_far(open)
            }
            Ok(_) => broken(),
            Err(e) => unreadable(&e.to_string()),
        },
    }
}

/// The notes among the names in their folder, sorted: a file system lists them in any order. One
/// that was never finished is no note.
fn note_names(files: impl Iterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = files.filter(|name| !name.contains('+')).collect();
    names.sort_unstable();
    names
}

/// What a deploy adds to the name of the container that it replaces (Go
/// `internal/runtime/setaside.go:25`).
pub const SET_ASIDE_SUFFIX: &str = "-replaced";

/// The name that CashPilot Desktop gave to a container, from the labels it was made with: a direct
/// copy, a proxied one or its tunnel. A name can be changed later and labels cannot, so this says
/// which copy it is. `None`: they do not say it, or it is not ours.
pub fn own_name(labels: &BTreeMap<String, String>) -> Option<String> {
    let label = |key: &str| labels.get(key).map_or("", String::as_str);
    let slug = label("cashpilot.service");
    if slug.is_empty()
        || label("cashpilot.managed") != "true"
        || label("cashpilot.runtime") != "existing-docker"
    {
        return None;
    }
    let number = |key: &str| label(key).parse::<i64>().ok().filter(|n| *n >= 0);
    match (label("cashpilot.role"), label("cashpilot.proxy")) {
        ("", "") => Some(match label("cashpilot.instance") {
            "" => format!("cashpilot-{slug}"),
            _ => match number("cashpilot.instance")? {
                0 | 1 => format!("cashpilot-{slug}"),
                n => format!("cashpilot-{slug}-{n}"),
            },
        }),
        ("", _) => Some(format!("cashpilot-{slug}-p{}", number("cashpilot.proxy")?)),
        ("tunnel", _) => {
            let proxy = number("cashpilot.proxy")?;
            Some(format!("cashpilot-tunnel-{slug}-p{proxy}"))
        }
        _ => None,
    }
}

/// The name of a container in a list. Docker also lists the names that other containers have for
/// it (`/other/alias`), in no useful order. Empty when it has none.
pub fn listed_name(names: &[String]) -> &str {
    let mut all = names.iter().map(|n| n.trim_start_matches('/'));
    let own = all.clone().find(|n| !n.contains('/'));
    own.or_else(|| all.next()).unwrap_or_default()
}

/// The name of the copy that a container set aside by a deploy had, when it is one: a container of
/// CashPilot Desktop, not proxied, with a service, named that copy's name plus
/// [`SET_ASIDE_SUFFIX`] (Go `setAsideBase`, `internal/runtime/setaside.go:30-36`).
pub fn set_aside_base(name: &str, labels: &BTreeMap<String, String>) -> Option<String> {
    let label = |key: &str| labels.get(key).map_or("", String::as_str);
    let base = name
        .trim_start_matches('/')
        .strip_suffix(SET_ASIDE_SUFFIX)?;
    let slug = label("cashpilot.service");
    let ours = label("cashpilot.managed") == "true"
        && label("cashpilot.runtime") == "existing-docker"
        && label("cashpilot.proxy").is_empty()
        && label("cashpilot.role").is_empty();
    if slug.is_empty() || !ours {
        return None;
    }
    let copy = match label("cashpilot.instance").parse::<i64>() {
        Ok(n) if n > 1 => format!("cashpilot-{slug}-{n}"),
        _ => format!("cashpilot-{slug}"),
    };
    (base == copy).then_some(copy)
}

/// A container as a list of all of them has it: its ID, its name and its labels.
pub type Listed<'a> = (&'a str, &'a str, &'a BTreeMap<String, String>);

/// Who wants to start a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartedBy {
    /// The user asked for this one, now.
    User,
    /// The app does it by itself: the guard of the LAN fence, a retry, the health check, the move
    /// to another network. It starts nothing that it is not sure about.
    App,
}

/// Why the container `id` may not be started: the last deploy of its copy is not over, it does not
/// have the name of its copy any more, or that cannot be told. `all`: every container that the
/// engine has.
pub fn unsettled<'a>(
    id: &str,
    all: impl Iterator<Item = Listed<'a>> + Clone,
    notes: &OpenDeploys,
    by: StartedBy,
) -> Option<String> {
    let Some((_, name, labels)) = all.clone().find(|(listed, ..)| *listed == id) else {
        return Some(say("go.runtime.recover.notListed", &[]));
    };
    let name = name.trim_start_matches('/');
    if name.is_empty() {
        return Some(say("go.runtime.recover.noName", &[]));
    }
    if let Some(base) = set_aside_base(name, labels) {
        return Some(say(
            "go.runtime.recover.isPrevious",
            &[("name", name), ("base", &base)],
        ));
    }
    // Everything that is known about a deploy goes by this name. One that got another name can be
    // the previous container of the copy, and then it would run beside the new one.
    match own_name(labels) {
        Some(own) if own == name => {}
        Some(own) => {
            return Some(say(
                "go.runtime.recover.otherName",
                &[("name", name), ("own", &own)],
            ));
        }
        None => {
            return Some(say("go.runtime.recover.noCopy", &[("name", name)]));
        }
    }
    if let Some(why) = notes.waits(name, all.clone(), by) {
        return Some(why);
    }
    let mut asides = all.filter(|(_, other, labels)| {
        set_aside_base(other, labels).is_some_and(|base| base == name)
    });
    asides.next().map(|(_, aside, _)| {
        let aside = aside.trim_start_matches('/');
        say(
            "go.runtime.recover.previousThere",
            &[("aside", aside), ("name", name)],
        )
    })
}

/// The proof that one container may be started: the last deploy of its name is over, and the
/// caller has the lock of its service. Every start and restart of a container takes one and uses
/// it up. Only a deploy, and the undo of one, start a container without it: they have the note.
///
/// ```
/// use std::collections::BTreeMap;
/// use cashpilot_desktop_app::{OpenDeploys, Settled, SlugLocker, StartedBy};
///
/// let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
/// let labels = BTreeMap::from([
///     ("cashpilot.managed".to_owned(), "true".to_owned()),
///     ("cashpilot.runtime".to_owned(), "existing-docker".to_owned()),
///     ("cashpilot.service".to_owned(), "pawns".to_owned()),
/// ]);
/// let all = [("id-1", "/cashpilot-pawns", &labels)];
/// let notes = OpenDeploys::default();
/// let settled = Settled::of(&held, "id-1", all.into_iter(), &notes, StartedBy::User).unwrap();
/// assert_eq!(settled.spend().unwrap(), "id-1");
/// ```
///
/// It is for one start:
///
/// ```compile_fail,E0382
/// use std::collections::BTreeMap;
/// use cashpilot_desktop_app::{OpenDeploys, Settled, SlugLocker, StartedBy};
///
/// let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
/// let labels = BTreeMap::new();
/// let all = [("id-1", "/cashpilot-pawns", &labels)];
/// let notes = OpenDeploys::default();
/// let settled = Settled::of(&held, "id-1", all.into_iter(), &notes, StartedBy::User).unwrap();
/// settled.spend().unwrap();
/// settled.spend().unwrap();
/// ```
///
/// It cannot be copied:
///
/// ```compile_fail,E0277
/// fn copied<T: Clone>() {}
/// copied::<cashpilot_desktop_app::Settled<'static>>();
/// ```
///
/// Nobody else can make one:
///
/// ```compile_fail,E0451
/// use cashpilot_desktop_app::{Settled, SlugLocker};
///
/// let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
/// let _forged = Settled { held: &held, id: "id-1".to_owned() };
/// ```
///
/// And it does not outlive the proof of the lock:
///
/// ```compile_fail,E0597
/// use std::collections::BTreeMap;
/// use cashpilot_desktop_app::{OpenDeploys, Settled, SlugLocker, StartedBy};
///
/// let labels = BTreeMap::new();
/// let all = [("id-1", "/cashpilot-pawns", &labels)];
/// let notes = OpenDeploys::default();
/// let settled = {
///     let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
///     Settled::of(&held, "id-1", all.into_iter(), &notes, StartedBy::User).unwrap()
/// };
/// settled.spend().unwrap();
/// ```
#[must_use]
#[derive(Debug)]
pub struct Settled<'h> {
    held: &'h HeldSlug,
    id: String,
}

impl<'h> Settled<'h> {
    /// For the container `id` of the service that `held` has the lock of. An error: why it may
    /// not be started (see [`unsettled`]).
    pub fn of<'a>(
        held: &'h HeldSlug,
        id: &str,
        all: impl Iterator<Item = Listed<'a>> + Clone,
        notes: &OpenDeploys,
        by: StartedBy,
    ) -> Result<Self, String> {
        held.verify(held.slug()).map_err(|e| e.to_string())?;
        if let Some(why) = unsettled(id, all.clone(), notes, by) {
            return Err(why);
        }
        let mut same = all.filter(|(listed, ..)| *listed == id);
        let service = same.next().and_then(|(.., l)| l.get("cashpilot.service"));
        if service.is_none_or(|s| s != held.slug()) {
            return Err(say("go.runtime.recover.otherService", &[]));
        }
        let id = id.to_owned();
        Ok(Self { held, id })
    }

    /// The ID of the container, to look at it before the start.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The service of the container.
    pub fn slug(&self) -> &'h str {
        self.held.slug()
    }

    /// Use it for the start that follows at once: the ID of the container. An error when the lock
    /// was released since.
    pub fn spend(self) -> Result<String, ContainerError> {
        self.held.verify(self.held.slug())?;
        Ok(self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A note that cannot be put in place leaves nothing beside it, and a note in folders that
    /// are not there yet makes them.
    #[test]
    fn a_failed_note_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("one/two/three");
        write_note(&dir, "first", "text").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("first")).unwrap(), "text");

        std::fs::create_dir(dir.join("second")).unwrap();
        write_note(&dir, "second", "text").unwrap_err();
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["first", "second"]);
    }

    /// The names in a folder cannot be made safe while it cannot be opened. A later try does not
    /// take what the first one left for safe: neither a new folder, nor a note that is gone.
    #[cfg(unix)]
    #[test]
    fn a_later_try_makes_safe_what_the_first_one_could_not() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let may = |mode| {
            let to = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(tmp.path(), to).unwrap();
        };
        let dir = tmp.path().join("one/two");
        std::fs::write(tmp.path().join("old"), "text").unwrap();
        // Names can be added and removed, and the folder cannot be opened.
        may(0o300);
        for _ in 0..2 {
            write_note(&dir, "new", "text").unwrap_err();
            remove_note(tmp.path(), "old").unwrap_err();
        }
        may(0o700);
        assert!(!tmp.path().join("old").exists());
        remove_note(tmp.path(), "old").unwrap();
        write_note(&dir, "new", "text").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("new")).unwrap(), "text");
        remove_note(&tmp.path().join("no folder"), "old").unwrap();
    }

    /// What is in the place of an unfinished note is not written into: a link leads elsewhere.
    #[cfg(unix)]
    #[test]
    fn a_note_is_not_written_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let other = tmp.path().join("other");
        std::fs::write(&other, "mine").unwrap();
        std::os::unix::fs::symlink(&other, tmp.path().join("c+new")).unwrap();
        write_note(tmp.path(), "c", "text").unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "mine");
        let note = tmp.path().join("c");
        assert!(note.symlink_metadata().unwrap().is_file());
        assert_eq!(std::fs::read_to_string(note).unwrap(), "text");
    }

    /// Notes in a folder, for the endpoint `here`.
    fn notes() -> (OpenDeploys, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let notes = OpenDeploys::default();
        notes.set_root(tmp.path().to_owned());
        (notes.on("id-here"), tmp)
    }

    fn open() -> OpenDeploy {
        OpenDeploy {
            service: "svc".into(),
            old: "old-1".into(),
            attempt: "attempt-1".into(),
            ..OpenDeploy::default()
        }
    }

    /// Two engines have a container of the same name. A stop that could not be saved belongs to one
    /// of them, and it is kept until something newer about that one is saved.
    #[test]
    fn a_stop_that_was_not_saved_is_kept_for_its_engine() {
        let (here, tmp) = notes();
        let there = here.on("id-there");
        let ran = OpenDeploy {
            started_at: "then".into(),
            ..open()
        };
        here.write("svc", &ran).unwrap();
        let in_the_way = tmp.path().join("id-here/svc+new");
        std::fs::create_dir(&in_the_way).unwrap();
        here.stop_wanted("svc", ran.clone()).unwrap_err();
        let stopped = |notes: &OpenDeploys| match notes.unfinished("svc") {
            Unfinished::Open(open) => open.started_at.is_empty(),
            other => panic!("{other:?}"),
        };
        assert!(stopped(&here));

        there.write("svc", &ran).unwrap();
        assert!(stopped(&here), "another engine took it away");
        assert!(!stopped(&there), "it is about another engine");

        let newer = OpenDeploy {
            attempt: "attempt-2".into(),
            ..ran.clone()
        };
        here.write("svc", &newer).unwrap_err();
        assert!(stopped(&here), "a note that was not saved took it away");
        let unsaved = [("svc".to_owned(), "svc".to_owned())];
        assert_eq!(here.unsaved_stops(), unsaved);

        std::fs::remove_dir(&in_the_way).unwrap();
        // The view of another engine saves it as well: the guard has any of them.
        there.save_stop("svc");
        assert!(here.unsaved_stops().is_empty());
        assert!(stopped(&here) && !stopped(&there));

        // Both have one, and a note that is saved ends only its own.
        for (notes, engine) in [(&here, "id-here"), (&there, "id-there")] {
            notes.write("svc", &ran).unwrap();
            let in_the_way = tmp.path().join(engine).join("svc+new");
            std::fs::create_dir(&in_the_way).unwrap();
            notes.stop_wanted("svc", ran.clone()).unwrap_err();
            std::fs::remove_dir(&in_the_way).unwrap();
        }
        assert_eq!(here.unsaved_stops(), unsaved, "each service once");
        here.write("svc", &newer).unwrap();
        assert!(!stopped(&here) && stopped(&there));
    }

    /// Everything that keeps a container from its start, and that the proof ends with the lock.
    #[test]
    fn a_container_is_settled_only_when_nothing_is_left_of_its_last_deploy() {
        let labels = |service: &str| {
            let of = [
                ("cashpilot.managed", "true"),
                ("cashpilot.runtime", "existing-docker"),
                ("cashpilot.service", service),
            ];
            BTreeMap::from(of.map(|(k, v)| (k.to_owned(), v.to_owned())))
        };
        let (pawns, other, foreign) = (labels("pawns"), labels("other"), BTreeMap::new());
        let (name, aside) = ("/cashpilot-pawns", "/cashpilot-pawns-replaced");
        let locker = SlugLocker::new();
        let (held, guard) = locker.try_lock("pawns").unwrap();
        let notes = OpenDeploys::default();
        let why = |id: &str, all: &[Listed]| {
            Settled::of(&held, id, all.iter().copied(), &notes, StartedBy::App)
        };
        let one = ("id-1", name, &pawns);
        for (id, all, says) in [
            ("id-2", vec![one], "Docker does not list this container"),
            ("id-1", vec![], "Docker does not list this container"),
            ("id-1", vec![("id-1", "/", &pawns)], "did not say its name"),
            (
                "id-1",
                vec![("id-1", "/cashpilot-other", &other)],
                "of another service",
            ),
            ("id-1", vec![("id-1", aside, &pawns)], "is the previous"),
            ("id-1", vec![one, ("id-0", aside, &pawns)], "still there"),
        ] {
            let refused = why(id, &all).unwrap_err();
            assert!(refused.contains(says), "{id}, {all:?}: {refused}");
        }
        // Another service's container, or one of somebody else, under that name is nothing of it.
        for beside in [&other, &foreign] {
            assert!(why("id-1", &[one, ("id-0", aside, beside)]).is_ok());
        }
        notes.write("cashpilot-pawns", &open()).unwrap();
        assert!(why("id-1", &[one]).unwrap_err().contains("not finished"));
        notes.over("cashpilot-pawns", false).unwrap();

        let settled = why("id-1", &[one]).unwrap();
        drop(guard);
        settled.spend().unwrap_err();
        why("id-1", &[one]).unwrap_err();
    }

    /// Before an engine was asked, a note in a folder counts only for the containers that it is
    /// about: another engine can have a container of the same name.
    #[test]
    fn at_a_cold_start_the_containers_say_whose_a_note_is() {
        let (first, tmp) = notes();
        let mut note = open();
        note.service = "pawns".into();
        first.write("cashpilot-pawns", &note).unwrap();
        let cold = OpenDeploys::default();
        cold.set_root(tmp.path().to_owned());
        let of = [
            ("cashpilot.managed", "true"),
            ("cashpilot.runtime", "existing-docker"),
            ("cashpilot.service", "pawns"),
        ];
        let labels = BTreeMap::from(of.map(|(k, v)| (k.to_owned(), v.to_owned())));
        for (id, waits) in [("old-1", true), ("of another engine", false)] {
            let all = [(id, "/cashpilot-pawns", &labels)].into_iter();
            let why = unsettled(id, all, &cold, StartedBy::App);
            assert_eq!(why.is_some(), waits, "{id}: {why:?}");
        }
        assert!(cold.all().notes.iter().all(|n| !n.own));
    }

    /// Labels can be copied, to another engine and to another service. A label proves only what
    /// a container of this app for the same service can have from the deploy.
    #[test]
    fn a_copied_label_does_not_make_a_note_ours() {
        let mut note = open();
        note.service = "pawns".into();
        note.old_attempt = "attempt-0".into();
        let (name, aside) = ("/cashpilot-pawns", "/cashpilot-pawns-replaced");
        for (id, name, service, managed, attempt, ours) in [
            ("old-1", "/any", "other", "", "", true),
            ("x", name, "pawns", "true", "attempt-1", true),
            ("x", "/renamed", "pawns", "true", "attempt-1", true),
            ("x", aside, "pawns", "true", "attempt-0", true),
            // The service itself on an engine to which it was copied before the deploy.
            ("x", name, "pawns", "true", "attempt-0", false),
            (
                "x",
                "/cashpilot-pawns-2-replaced",
                "pawns",
                "true",
                "attempt-0",
                false,
            ),
            ("x", name, "other", "true", "attempt-1", false),
            ("x", aside, "other", "true", "attempt-0", false),
            ("x", name, "pawns", "", "attempt-1", false),
            ("x", name, "pawns", "true", "", false),
        ] {
            let labels = BTreeMap::from(
                [
                    ("cashpilot.managed", managed),
                    ("cashpilot.runtime", "existing-docker"),
                    ("cashpilot.service", service),
                    (LABEL_ATTEMPT, attempt),
                ]
                .map(|(k, v)| (k.to_owned(), v.to_owned())),
            );
            let said = note.names("cashpilot-pawns", (id, name, &labels));
            assert_eq!(said, ours, "{id} {name} {service} {managed} {attempt}");
        }
    }

    /// Somebody reads a note while it is saved again. That must not stop the save, on Windows
    /// too, and the reader has the whole old text.
    #[test]
    fn a_note_is_saved_while_somebody_reads_it() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        write_note(dir.path(), "c", "first").unwrap();
        let mut reader = std::fs::File::open(dir.path().join("c")).unwrap();
        write_note(dir.path(), "c", "second").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("c")).unwrap(),
            "second"
        );
        let mut had = String::new();
        reader.read_to_string(&mut had).unwrap();
        assert_eq!(had, "first");
    }

    /// The order in which the disk lists the notes does not matter.
    #[test]
    fn notes_come_in_the_order_of_their_names() {
        let files = ["b-2", "c", "a", "b+new", "b"].map(str::to_owned);
        assert_eq!(note_names(files.into_iter()), ["a", "b", "b-2", "c"]);
    }

    /// Only a container that still has the name that its labels stand for may be started, with a
    /// note or without one. That holds for every kind of container that the app makes.
    #[test]
    fn only_the_name_of_its_copy_lets_a_container_start() {
        let labels = |more: &[(&str, &str)]| {
            let of = [
                ("cashpilot.managed", "true"),
                ("cashpilot.runtime", "existing-docker"),
                ("cashpilot.service", "pawns"),
            ];
            let all = of.iter().chain(more);
            BTreeMap::from_iter(all.map(|(k, v)| ((*k).to_owned(), (*v).to_owned())))
        };
        let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
        let why = |name: &str, labels: &BTreeMap<_, _>, notes: &OpenDeploys| {
            let all = [("id", name, labels)].into_iter();
            Settled::of(&held, "id", all, notes, StartedBy::User).map(drop)
        };
        let (instance, proxy, role) = ("cashpilot.instance", "cashpilot.proxy", "cashpilot.role");
        for (more, name) in [
            (&[][..], "/cashpilot-pawns"),
            (&[(instance, "1")], "cashpilot-pawns"),
            (&[(instance, "2")], "/cashpilot-pawns-2"),
            (&[(proxy, "7")], "/cashpilot-pawns-p7"),
            (&[(proxy, "7"), (role, "")], "/cashpilot-pawns-p7"),
            (
                &[(proxy, "7"), (role, "tunnel")],
                "/cashpilot-tunnel-pawns-p7",
            ),
        ] {
            let of = labels(more);
            let own = own_name(&of).unwrap();
            assert_eq!(own, name.trim_start_matches('/'));
            let none = OpenDeploys::default();
            assert_eq!(why(name, &of, &none), Ok(()), "{more:?}");
            let noted = OpenDeploys::default();
            noted.write(&own, &open()).unwrap();
            why(name, &of, &noted).unwrap_err();
            for renamed in [
                format!("/0123456789ab_{own}"),
                format!("/0123456789ab_{own}-replaced"),
                "/kept-by-me".to_owned(),
                format!("/{own}-3"),
            ] {
                for notes in [&none, &noted] {
                    let said = why(&renamed, &of, notes).unwrap_err();
                    assert!(
                        said.contains(&format!("made as {own}")),
                        "{renamed}: {said}"
                    );
                }
            }
        }
        // Without what the name is made of, nothing is known.
        for more in [
            &[(instance, "two")][..],
            &[(proxy, "x")],
            &[(role, "tunnel")],
            &[(role, "gate"), (proxy, "7")],
            &[("cashpilot.service", "")],
            &[("cashpilot.runtime", "worker")],
            &[("cashpilot.managed", "")],
        ] {
            let of = labels(more);
            assert_eq!(own_name(&of), None, "{more:?}");
            let said = why("/cashpilot-pawns", &of, &OpenDeploys::default()).unwrap_err();
            assert!(said.contains("do not say which copy"), "{more:?}: {said}");
        }
    }

    /// The names that other containers have for one are not its name, wherever they are listed.
    #[test]
    fn the_name_of_a_container_is_not_the_one_of_a_link() {
        let name = |all: &[&str]| {
            let all: Vec<String> = all.iter().map(|n| (*n).to_owned()).collect();
            listed_name(&all).to_owned()
        };
        assert_eq!(name(&["/a/db", "/cashpilot-pawns"]), "cashpilot-pawns");
        assert_eq!(name(&["cashpilot-pawns", "/a/db"]), "cashpilot-pawns");
        assert_eq!(name(&["/a/db"]), "a/db");
        assert_eq!(name(&[]), "");
    }

    /// A note says the same after the app starts again, on the disk and in memory.
    #[test]
    fn a_note_says_how_far_its_deploy_is() {
        let (kept, tmp) = notes();
        for (notes, on_disk) in [(kept, true), (OpenDeploys::default(), false)] {
            assert_eq!(notes.unfinished("c"), Unfinished::No);
            assert_eq!(notes.all(), AllDeploys::default());
            notes.write("c", &open()).unwrap();
            assert_eq!(notes.unfinished("c"), Unfinished::Open(open()));
            let mut done = open();
            (done.done, done.shared) = (true, true);
            (done.old_attempt, done.started_at) = ("attempt-0".into(), "then".into());
            notes.write("c", &done).unwrap();
            assert_eq!(notes.unfinished("c"), Unfinished::Done(done.clone()));
            if on_disk {
                let again = OpenDeploys::default();
                again.set_root(tmp.path().to_owned());
                let here = again.on("id-here");
                assert_eq!(here.unfinished("c"), Unfinished::Done(done.clone()));
                assert_eq!(again.on("id-other").unfinished("c"), Unfinished::No);
            }
            let all = notes.all().notes;
            assert_eq!(all.len(), 1);
            assert_eq!(
                (all[0].name.as_str(), &all[0].note),
                ("c", &Unfinished::Done(done))
            );
            assert!(notes.pending("c") && !notes.pending("d"));
            notes.over("c", false).unwrap();
            notes.over("c", false).unwrap();
            assert!(!notes.pending("c"));
        }
    }

    /// A note that says nothing is there all the same: it is listed, it blocks, and it names its
    /// file. What was never finished is no note.
    #[test]
    fn a_note_that_cannot_be_read_is_not_passed_over() {
        let (notes, tmp) = notes();
        let dir = tmp.path().join("id-here");
        std::fs::create_dir(&dir).unwrap();
        for (name, text) in [
            ("half", "{\"service\":"),
            (
                "nobody",
                r#"{"service":"","old":"o","startedAt":"","attempt":"a"}"#,
            ),
            (
                "nothing",
                r#"{"service":"s","old":"","startedAt":"","attempt":""}"#,
            ),
            (
                "more",
                r#"{"service":"s","old":"o","startedAt":"","attempt":"a","new":1}"#,
            ),
            ("never+new", "{"),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        std::fs::create_dir(dir.join("folder")).unwrap();
        std::fs::write(dir.join("empty"), "").unwrap();
        for name in ["half", "nobody", "nothing", "more", "folder"] {
            let Unfinished::Unreadable { why, shared } = notes.unfinished(name) else {
                panic!("{name}");
            };
            assert!(why.contains(&dir.join(name).display().to_string()), "{why}");
            assert!(!shared && notes.pending(name), "{name}");
        }
        let empty = Unfinished::Empty { shared: false };
        assert_eq!(notes.unfinished("empty"), empty);
        assert!(notes.pending("empty"));
        assert_eq!(notes.all().notes.len(), 6);
    }

    /// "Not found" means no note only when the nearest thing above it that exists is a folder.
    /// The answers are those of Windows, which says "not found" also below a file.
    #[test]
    fn not_found_below_something_that_is_no_folder_is_not_no_note() {
        use std::io::{Error, ErrorKind};
        let note = Path::new("/data/stops/here/note");
        // What is at a path; nothing has the name of any other one. `None`: the look fails.
        type There<'a> = &'a [(&'a str, Option<bool>)];
        let look = |there: There<'_>, answer: std::io::Result<()>| {
            if_there_as(note, answer, |at| {
                match there.iter().find(|(path, _)| Path::new(path) == at) {
                    Some((_, found)) => found.ok_or_else(|| ErrorKind::PermissionDenied.into()),
                    None => Err(ErrorKind::NotFound.into()),
                }
            })
        };
        let missing = || Err(Error::from(ErrorKind::NotFound));
        let folder = Some(true);
        let file = Some(false);

        for there in [
            &[("/data/stops/here", folder), ("/data", file)] as There<'_>,
            &[("/data/stops", folder)],
            &[("/", folder)],
        ] {
            assert_eq!(look(there, missing()).unwrap(), None, "{there:?}");
        }
        for (there, says) in [
            (
                &[("/data/stops/here", file), ("/data", folder)] as There<'_>,
                "/here is not",
            ),
            (&[("/data/stops", file), ("/data", folder)], "/stops is not"),
            (
                &[("/data/stops/here", None), ("/data", folder)],
                "/here: permission",
            ),
            (
                &[
                    ("/data/stops/here/note", file),
                    ("/data/stops/here", folder),
                ],
                "not found",
            ),
            // Its drive is not there.
            (&[], "not found"),
        ] {
            let why = look(there, missing()).unwrap_err().to_string();
            assert!(why.contains(says), "{there:?}: {why}");
        }

        // Any other answer stands, and nothing is looked at.
        assert_eq!(look(&[], Ok(())).unwrap(), Some(()));
        let denied = look(&[("/", folder)], Err(ErrorKind::PermissionDenied.into()));
        assert_eq!(denied.unwrap_err().kind(), ErrorKind::PermissionDenied);
        let relative = if_there_as::<()>(Path::new("notes/c"), missing(), |_| {
            Err(ErrorKind::NotFound.into())
        });
        assert_eq!(relative.unwrap(), None);
    }

    /// A note below something that is no folder is neither read nor removed. Without the folder
    /// there is none.
    #[test]
    fn a_note_below_a_file_is_an_error_for_its_removal_too() {
        let (notes, tmp) = notes();
        notes.over("c", true).unwrap();
        assert_eq!(notes.unfinished("c"), Unfinished::No);
        assert_eq!(notes.all(), AllDeploys::default());
        std::fs::write(tmp.path().join("id-here"), "").unwrap();
        assert!(notes.over("c", false).unwrap_err().contains("remove"));
        assert!(notes.pending("c"));
    }

    /// The folder is a link, and what it leads to is gone. Its notes can come back with it.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_leads_nowhere_is_not_no_note() {
        let (notes, tmp) = notes();
        let here = tmp.path().join("id-here");
        std::os::unix::fs::symlink(tmp.path().join("gone"), &here).unwrap();
        assert!(notes.pending("c"));
        assert!(notes.all().unread[0].contains("here"));
        assert!(remove_note(&here, "c").is_err());
    }

    /// The folder itself cannot be listed. That is not the same as no note.
    #[test]
    fn a_folder_that_cannot_be_listed_is_an_error() {
        let (notes, tmp) = notes();
        std::fs::write(tmp.path().join("id-here"), "").unwrap();
        assert!(notes.all().unread[0].contains("here"));
        assert!(notes.pending("c"));
    }

    /// A note without an endpoint can be about another Docker: it is not listed and blocks
    /// nothing, an own note wins over it, and it says nothing but that a deploy was open.
    #[test]
    fn a_note_without_an_endpoint_only_says_that_a_deploy_was_open() {
        let (notes, tmp) = notes();
        std::fs::write(tmp.path().join("empty"), "").unwrap();
        std::fs::write(tmp.path().join("text"), "{}").unwrap();
        let empty = Unfinished::Empty { shared: true };
        assert_eq!(notes.unfinished("empty"), empty);
        let text = notes.unfinished("text");
        assert!(matches!(text, Unfinished::Unreadable { shared: true, .. }));
        assert!(!notes.pending("empty") && !notes.pending("text"));
        assert_eq!(notes.all(), AllDeploys::default());
        for name in ["empty", "text"] {
            notes.write(name, &open()).unwrap();
            assert_eq!(notes.unfinished(name), Unfinished::Open(open()));
        }
    }

    /// A note without an endpoint goes only with the note that took it over, and before it: while
    /// it is there, so is the one that says so.
    #[test]
    fn a_note_without_an_endpoint_goes_first() {
        let (notes, tmp) = notes();
        let shared = tmp.path().join("c");
        std::fs::write(&shared, "").unwrap();
        notes.write("c", &open()).unwrap();
        notes.over("c", false).unwrap();
        assert!(shared.exists());

        std::fs::remove_file(&shared).unwrap();
        std::fs::create_dir(&shared).unwrap();
        notes.write("c", &open()).unwrap();
        notes.over("c", true).unwrap_err();
        assert_eq!(notes.unfinished("c"), Unfinished::Open(open()));
        std::fs::remove_dir(&shared).unwrap();
        std::fs::write(&shared, "").unwrap();
        notes.over("c", true).unwrap();
        assert!(!shared.exists());
        assert_eq!(notes.unfinished("c"), Unfinished::No);
    }
}

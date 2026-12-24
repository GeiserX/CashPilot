//! Wave 0 shared Desktop application core (`cashpilot-desktop-app`).
//!
//! Owns B19a rows: L01–L03, L08–L12, E01, E14, D12, D15, and K06, plus the five
//! engine traits (container runtime, LAN fence, firewall, OS service registrar,
//! keychain) with honest unavailable production stubs and feature-gated fakes
//! (`feature = "fakes"` / `cfg(test)`) for Wave 1 crates (B19b–B19j).

#![deny(unsafe_code)]

pub mod app;
pub mod credentials;
pub mod events;
pub mod i18n;
pub mod language;
pub mod links;
pub mod logs;
pub mod not_ready;
pub mod notifications;
pub mod secret_copy;
pub mod securevm;
pub mod securevm_sweep;
pub mod settings;
pub mod state;
pub mod traits;
pub mod window_fit;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;

pub use app::{
    CatalogEntryMeta, DesktopApp, DeviceLinkMeta, Engines, PairingSlotClearStatus, StartupOptions,
    clear_pairing_credential, device_hostname, image_outdated, pairing_slot_owner_id,
    publish_pairing_credential, read_pairing_owned, split_image,
};
pub use credentials::{
    CredentialError, decode_credentials_blob, decrypt_field, delete_credentials,
    delete_credentials_with_key, encode_credentials_blob, encrypt_field, get_credentials,
    list_credential_slugs, save_credentials, save_credentials_keeping,
};
#[cfg(any(test, feature = "fakes"))]
pub use events::RecordingEventSink;
pub use events::{
    AppEvent, ERR_SETTINGS_LOCKED, ERR_STILL_STARTING, EVENT_APP_ERROR, EVENT_APP_NOTICE,
    EventSink, NoopEventSink,
};
pub use language::{LanguageOption, LanguageState, shipped_languages, tray_labels_for};
pub use links::{check_link, server_link, shown_address};
pub use logs::{
    DEFAULT_LOG_CAP_BYTES, LOGS_SUBDIR, RotatingLogWriter, ensure_logs_dir, logs_dir,
    read_log_tail, rotated_path,
};
pub use not_ready::{Engine, NOT_READY, NotReady, not_ready};
pub use notifications::{
    Notification, NotificationInputs, build_notifications, deadline_notifications,
    runtime_notification,
};
pub use secret_copy::{
    CLEAR_AFTER, ClipboardFailed, Copied, KEY_MASK, LastCopy, NotCopied, SecretClipboard,
    SecretCopier, SecretName, fleet_snippets,
};
pub use settings::{
    CollectorSetting, DesktopConfigView, EnvSetting, IP_QUALITY_LISTS, IpChecksView, IpGeoStatus,
    IpQualityListStatus, MAX_MINER_DEVICES, SUPPORTED_CURRENCIES, SaveSettingsOutcome,
    SettingsState, clean_ip_checks_mode, first_lan_address, fleet_url_for, is_supported_currency,
    join_host_port, proxied_only, supported_currencies, validate_miners_list,
    validate_new_server_url, validate_server_url,
};
pub use state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, NotOffered, PendingDeviceLink,
    ReminderItem, RemindersView, RouteState,
};
pub use traits::{
    BoundContainerSession, BoxFuture, CatalogProvider, ContainerDetails, ContainerError,
    ContainerEvent, ContainerInfo, ContainerRuntime, ContainerShape, ContainerStats, DataMount,
    DeploySpec, DirectHold, DirectServices, DirectSettled, DirectStart, EmptyCatalogProvider,
    FenceNetwork, FenceStatus, Firewall, FirewallError, FirewallRuleGuard, FirewallRuleSpec,
    FirewallRuleState, HeldSlug, HoldStep, JoinRequest, JoinResult, Keychain,
    KeychainBackendAdapter, KeychainError, LanFence, MarkStopped, MountSpec, NOT_ON_NETWORK,
    NoopSchedulerProvider, NoopUpstreamProvider, OsKeychainEngine, PairingEnroller, PairingError,
    PortMapping, RegistrarError, RemovalPlan, RemoveOptions, RouteError, RuntimeStatus,
    STAND_IN_REASON, SchedulerProvider, ServiceDefinition, ServiceRegistrar, ServiceScope,
    ServiceStatus, ServiceTrigger, SlugLocker, SlugReleaseGuard, StartGate, StopNote,
    UnavailableContainerRuntime, UnavailableFirewall, UnavailableLanFence,
    UnavailablePairingEnroller, UnavailableServiceRegistrar, UpstreamProvider, stopped_by_user,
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
                let why = format!("{} is not a folder", at.display());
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
        match self {
            Self::Nothing => String::new(),
            Self::Undone(Back::None) => format!(
                "The first deploy of {name} did not finish, so its container was removed. Its volumes and its wallet file are kept. Deploy it again"
            ),
            Self::Undone(back) => format!(
                "Undid the last deploy of {name}, which did not finish. {}",
                back.text()
            ),
            Self::RemovedLeft => format!(
                "Removed {name}{SET_ASIDE_SUFFIX}, the container a deploy that did not finish had replaced. Its volumes were kept"
            ),
            Self::PutBack => format!(
                "Put back {name}, which a deploy that did not finish had set aside as {name}{SET_ASIDE_SUFFIX}. It was not started"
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
        let text = match self {
            Self::None => "",
            Self::Runs => "The previous container runs",
            Self::Started => "The previous container was put back and is running again",
            Self::Stopped => "The previous container was put back and is stopped, as it was",
            Self::Guard => {
                "The previous container was put back, and starts again behind the LAN fence"
            }
            Self::Down => {
                "The previous container was made again by somebody else. It was put back and is stopped. Start it yourself"
            }
            Self::Refused(why) => {
                return format!("The previous container was put back and is kept stopped: {why}");
            }
            Self::NotStarted(why) => {
                return format!(
                    "The previous container was put back but could not be started again ({why})"
                );
            }
        };
        text.to_owned()
    }

    /// Whether it is down although it ran before, and nobody starts it soon.
    pub fn stays_down(&self) -> bool {
        matches!(self, Self::Down | Self::Refused(_) | Self::NotStarted(_))
    }
}

/// The [`OpenDeploy`]s by container name. With a folder they outlive the app; without one they
/// are in memory only.
#[derive(Debug, Default)]
pub struct OpenDeploys {
    inner: std::sync::Mutex<OpenDeploysState>,
}

#[derive(Debug, Default)]
struct OpenDeploysState {
    root: Option<std::path::PathBuf>,
    endpoint: String,
    mem: BTreeMap<String, OpenDeploy>,
}

impl OpenDeploysState {
    fn dir(&self) -> Option<std::path::PathBuf> {
        self.root.as_ref().map(|root| root.join(&self.endpoint))
    }
}

impl OpenDeploys {
    /// Keep them in the folder `endpoint` of `root`: a container that one Docker does not have
    /// can exist on another. A note in `root` itself is for an endpoint that is not known.
    pub fn set_dir(&self, root: std::path::PathBuf, endpoint: &str) {
        let mut st = self.lock();
        st.root = Some(root);
        st.endpoint = endpoint.to_owned();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OpenDeploysState> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record `open` as the deploy of `name`, in place of an earlier one.
    pub fn write(&self, name: &str, open: &OpenDeploy) -> Result<(), String> {
        let mut st = self.lock();
        let Some(dir) = st.dir() else {
            st.mem.insert(name.to_owned(), open.clone());
            return Ok(());
        };
        serde_json::to_string(open)
            .map_err(std::io::Error::from)
            .and_then(|text| write_note(&dir, name, &text))
            .map_err(|e| format!("write settling mark for {name} in {}: {e}", dir.display()))
    }

    /// What the notes say about `name`. One of this endpoint wins over one without an endpoint.
    pub fn unfinished(&self, name: &str) -> Unfinished {
        let known = |open: OpenDeploy| {
            if open.done {
                Unfinished::Done(open)
            } else {
                Unfinished::Open(open)
            }
        };
        let st = self.lock();
        let (Some(root), Some(dir)) = (&st.root, st.dir()) else {
            return st.mem.get(name).cloned().map_or(Unfinished::No, known);
        };
        for (dir, shared) in [(&dir, false), (root, true)] {
            let file = dir.join(name);
            let unreadable = |why: &str| Unfinished::Unreadable {
                why: format!("{}: {why}", file.display()),
                shared,
            };
            return match if_there(&file, std::fs::read_to_string(&file)) {
                Ok(None) => continue,
                Err(e) => unreadable(&e.to_string()),
                Ok(Some(text)) if text.is_empty() => Unfinished::Empty { shared },
                Ok(Some(_)) if shared => unreadable("it is not empty"),
                Ok(Some(text)) => match serde_json::from_str::<OpenDeploy>(&text) {
                    // It has to name a container.
                    Ok(open)
                        if !open.service.is_empty()
                            && !(open.old.is_empty() && open.attempt.is_empty()) =>
                    {
                        known(open)
                    }
                    Ok(_) => unreadable("it names no container"),
                    Err(e) => unreadable(&e.to_string()),
                },
            };
        }
        Unfinished::No
    }

    /// Whether this endpoint has a note about `name`. One without an endpoint does not count: it
    /// can be about another Docker, and blocks nothing here.
    pub fn pending(&self, name: &str) -> bool {
        !matches!(
            self.unfinished(name),
            Unfinished::No
                | Unfinished::Empty { shared: true }
                | Unfinished::Unreadable { shared: true, .. }
        )
    }

    /// The deploy of `name` is over. `shared`: its note came from one without an endpoint, which
    /// goes first, because only the other one says so. Any other note without an endpoint stays:
    /// it can be about another Docker.
    pub fn over(&self, name: &str, shared: bool) -> Result<(), String> {
        let mut st = self.lock();
        let root = st.root.clone().filter(|_| shared);
        let done = root
            .map_or(Ok(()), |root| remove_note(&root, name))
            .and_then(|()| st.dir().map_or(Ok(()), |dir| remove_note(&dir, name)));
        if done.is_ok() {
            st.mem.remove(name);
        }
        done.map_err(|e| format!("remove settling mark for {name}: {e}"))
    }

    /// Every note of this endpoint, by container name.
    pub fn all(&self) -> Result<Vec<(String, Unfinished)>, String> {
        let names: Vec<String> = {
            let st = self.lock();
            match st.dir() {
                None => st.mem.keys().cloned().collect(),
                Some(dir) => {
                    let failed = |e: std::io::Error| format!("read {}: {e}", dir.display());
                    let entries = if_there(&dir, std::fs::read_dir(&dir)).map_err(failed)?;
                    let entries = entries.into_iter().flatten().collect::<Result<Vec<_>, _>>();
                    let entries = entries.map_err(failed)?;
                    let names = entries.into_iter();
                    note_names(names.map(|e| e.file_name().to_string_lossy().into_owned()))
                }
            }
        };
        Ok(names
            .into_iter()
            .map(|name| {
                let note = self.unfinished(&name);
                (name, note)
            })
            .filter(|(_, note)| *note != Unfinished::No)
            .collect())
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

/// Why the container `id` may not be started: the last deploy of its copy is not over, it does not
/// have the name of its copy any more, or that cannot be told. `all`: every container that the
/// engine has.
pub fn unsettled<'a>(
    id: &str,
    all: impl Iterator<Item = Listed<'a>> + Clone,
    notes: &OpenDeploys,
) -> Option<String> {
    let Some((_, name, labels)) = all.clone().find(|(listed, ..)| *listed == id) else {
        return Some("Docker does not list it".to_owned());
    };
    let name = name.trim_start_matches('/');
    if name.is_empty() {
        return Some("Docker did not say its name".to_owned());
    }
    if let Some(base) = set_aside_base(name, labels) {
        return Some(format!("{name} is the previous container of {base}"));
    }
    // Everything that is known about a deploy goes by this name. One that got another name can be
    // the previous container of the copy, and then it would run beside the new one.
    match own_name(labels) {
        Some(own) if own == name => {}
        Some(own) => {
            return Some(format!("{name} was made as {own} and has another name now"));
        }
        None => {
            return Some(format!(
                "The labels of {name} do not say which copy of a service it is"
            ));
        }
    }
    if notes.pending(name) {
        return Some(format!("The last deploy of {name} is not finished"));
    }
    let mut asides = all.filter(|(_, other, labels)| {
        set_aside_base(other, labels).is_some_and(|base| base == name)
    });
    asides.next().map(|(_, aside, _)| {
        let aside = aside.trim_start_matches('/');
        format!("{aside}, the previous container of {name}, is still there")
    })
}

/// The proof that one container may be started: the last deploy of its name is over, and the
/// caller has the lock of its service. Every start and restart of a container takes one and uses
/// it up. Only a deploy, and the undo of one, start a container without it: they have the note.
///
/// ```
/// use std::collections::BTreeMap;
/// use cashpilot_desktop_app::{OpenDeploys, Settled, SlugLocker};
///
/// let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
/// let labels = BTreeMap::from([
///     ("cashpilot.managed".to_owned(), "true".to_owned()),
///     ("cashpilot.runtime".to_owned(), "existing-docker".to_owned()),
///     ("cashpilot.service".to_owned(), "pawns".to_owned()),
/// ]);
/// let all = [("id-1", "/cashpilot-pawns", &labels)];
/// let settled = Settled::of(&held, "id-1", all.into_iter(), &OpenDeploys::default()).unwrap();
/// assert_eq!(settled.spend().unwrap(), "id-1");
/// ```
///
/// It is for one start:
///
/// ```compile_fail,E0382
/// use std::collections::BTreeMap;
/// use cashpilot_desktop_app::{OpenDeploys, Settled, SlugLocker};
///
/// let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
/// let labels = BTreeMap::new();
/// let all = [("id-1", "/cashpilot-pawns", &labels)];
/// let settled = Settled::of(&held, "id-1", all.into_iter(), &OpenDeploys::default()).unwrap();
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
/// use cashpilot_desktop_app::{OpenDeploys, Settled, SlugLocker};
///
/// let labels = BTreeMap::new();
/// let all = [("id-1", "/cashpilot-pawns", &labels)];
/// let settled = {
///     let (held, _guard) = SlugLocker::new().try_lock("pawns").unwrap();
///     Settled::of(&held, "id-1", all.into_iter(), &OpenDeploys::default()).unwrap()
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
    ) -> Result<Self, String> {
        held.verify(held.slug()).map_err(|e| e.to_string())?;
        if let Some(why) = unsettled(id, all.clone(), notes) {
            return Err(why);
        }
        let mut same = all.filter(|(listed, ..)| *listed == id);
        let service = same.next().and_then(|(.., l)| l.get("cashpilot.service"));
        if service.is_none_or(|s| s != held.slug()) {
            return Err("it is a container of another service".to_owned());
        }
        let id = id.to_owned();
        Ok(Self { held, id })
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
        notes.set_dir(tmp.path().to_owned(), "here");
        (notes, tmp)
    }

    fn open() -> OpenDeploy {
        OpenDeploy {
            service: "svc".into(),
            old: "old-1".into(),
            attempt: "attempt-1".into(),
            ..OpenDeploy::default()
        }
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
        let why = |id: &str, all: &[Listed]| Settled::of(&held, id, all.iter().copied(), &notes);
        let one = ("id-1", name, &pawns);
        for (id, all, says) in [
            ("id-2", vec![one], "Docker does not list it"),
            ("id-1", vec![], "Docker does not list it"),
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
            Settled::of(&held, "id", [("id", name, labels)].into_iter(), notes).map(drop)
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
            assert_eq!(notes.all().unwrap(), []);
            notes.write("c", &open()).unwrap();
            assert_eq!(notes.unfinished("c"), Unfinished::Open(open()));
            let mut done = open();
            (done.done, done.shared) = (true, true);
            (done.old_attempt, done.started_at) = ("attempt-0".into(), "then".into());
            notes.write("c", &done).unwrap();
            assert_eq!(notes.unfinished("c"), Unfinished::Done(done.clone()));
            if on_disk {
                let again = OpenDeploys::default();
                again.set_dir(tmp.path().to_owned(), "here");
                assert_eq!(again.unfinished("c"), Unfinished::Done(done.clone()));
                again.set_dir(tmp.path().to_owned(), "elsewhere");
                assert_eq!(again.unfinished("c"), Unfinished::No);
            }
            assert_eq!(notes.all().unwrap(), [("c".into(), Unfinished::Done(done))]);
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
        let dir = tmp.path().join("here");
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
        assert_eq!(notes.all().unwrap().len(), 6);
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
        assert_eq!(notes.all().unwrap(), []);
        std::fs::write(tmp.path().join("here"), "").unwrap();
        assert!(notes.over("c", false).unwrap_err().contains("remove"));
        assert!(notes.pending("c"));
    }

    /// The folder is a link, and what it leads to is gone. Its notes can come back with it.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_leads_nowhere_is_not_no_note() {
        let (notes, tmp) = notes();
        let here = tmp.path().join("here");
        std::os::unix::fs::symlink(tmp.path().join("gone"), &here).unwrap();
        assert!(notes.pending("c"));
        assert!(notes.all().unwrap_err().contains("here"));
        assert!(remove_note(&here, "c").is_err());
    }

    /// The folder itself cannot be listed. That is not the same as no note.
    #[test]
    fn a_folder_that_cannot_be_listed_is_an_error() {
        let (notes, tmp) = notes();
        std::fs::write(tmp.path().join("here"), "").unwrap();
        assert!(notes.all().unwrap_err().contains("here"));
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
        assert_eq!(notes.all().unwrap(), []);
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

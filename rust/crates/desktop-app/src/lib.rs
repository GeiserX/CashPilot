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
pub mod logs;
pub mod notifications;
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
    AppEvent, ERR_STILL_STARTING, EVENT_APP_ERROR, EVENT_APP_NOTICE, EventSink, NoopEventSink,
};
pub use language::{LanguageOption, LanguageState, shipped_languages, tray_labels_for};
pub use logs::{
    DEFAULT_LOG_CAP_BYTES, LOGS_SUBDIR, RotatingLogWriter, ensure_logs_dir, logs_dir,
    read_log_tail, rotated_path,
};
pub use notifications::{
    Notification, NotificationInputs, build_notifications, deadline_notifications,
    runtime_notification,
};
pub use settings::{
    CollectorSetting, DesktopConfigView, EnvSetting, IP_QUALITY_LISTS, IpChecksView, IpGeoStatus,
    IpQualityListStatus, MAX_MINER_DEVICES, SUPPORTED_CURRENCIES, SaveSettingsOutcome,
    SettingsState, clean_ip_checks_mode, first_lan_address, fleet_url_for, is_supported_currency,
    join_host_port, proxied_only, supported_currencies, validate_miners_list, validate_server_url,
};
pub use state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, PendingDeviceLink, ReminderItem,
    RemindersView, RouteState,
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
    SchedulerProvider, ServiceDefinition, ServiceRegistrar, ServiceScope, ServiceStatus,
    ServiceTrigger, SlugLocker, SlugReleaseGuard, StartGate, StopNote, UnavailableContainerRuntime,
    UnavailableFirewall, UnavailableLanFence, UnavailablePairingEnroller,
    UnavailableServiceRegistrar, UpstreamProvider, stopped_by_user,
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
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        // Each new folder is a name in the one above it.
        for made in missing {
            let above = made.parent().filter(|p| !p.as_os_str().is_empty());
            sync_dir(above.unwrap_or(Path::new(".")))?;
        }
    }
    let new = dir.join(format!("{name}+new"));
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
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
/// error.
pub fn remove_note(dir: &Path, name: &str) -> std::io::Result<()> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::remove_file(dir.join(name)) {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(()),
        done => done.and_then(|()| sync_dir(dir)),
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
            return match std::fs::read_to_string(&file) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => unreadable(&e.to_string()),
                Ok(text) if text.is_empty() => Unfinished::Empty { shared },
                Ok(_) if shared => unreadable("it is not empty"),
                Ok(text) => match serde_json::from_str::<OpenDeploy>(&text) {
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
                    let entries = match std::fs::read_dir(&dir) {
                        Ok(entries) => entries.collect::<Result<Vec<_>, _>>().map_err(failed)?,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                        Err(e) => return Err(failed(e)),
                    };
                    entries
                        .into_iter()
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        // One that was never finished is no note.
                        .filter(|name| !name.contains('+'))
                        .collect()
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

/// What a deploy adds to the name of the container that it replaces (Go
/// `internal/runtime/setaside.go:25`).
pub const SET_ASIDE_SUFFIX: &str = "-replaced";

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

/// Why the container `id` may not be started: the last deploy of its name is not over, or that
/// cannot be told. `all`: every container that the engine has.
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
/// let labels = BTreeMap::new();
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
        if service.is_some_and(|s| !s.is_empty() && s != held.slug()) {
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
            ("id-1", vec![("id-1", name, &other)], "of another service"),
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

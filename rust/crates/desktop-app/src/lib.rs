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
    if !dir.is_dir() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            sync_dir(parent)?;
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
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&new, dir.join(name))?;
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

/// Why the containers `name` and `aside` both stay: the one that has the name may not be the one
/// that an unfinished deploy made. A removal of the service takes both and keeps the volumes, and
/// then nothing stops the next deploy.
pub fn unproven_replacement(name: &str, aside: &str) -> String {
    format!(
        "An earlier deploy of {name} did not finish, and the container {name} may not be the one that it made, so nothing was changed: {name} and the previous container {aside} are both kept. Choose Remove for this service, keep its data, and deploy it again"
    )
}

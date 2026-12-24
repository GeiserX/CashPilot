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
    join_host_port, supported_currencies, validate_miners_list, validate_new_server_url,
    validate_server_url,
};
pub use state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, PendingDeviceLink, ReminderItem,
    RemindersView, RouteState,
};
pub use traits::{
    BoundContainerSession, BoxFuture, CatalogProvider, ContainerDetails, ContainerError,
    ContainerEvent, ContainerInfo, ContainerRuntime, ContainerShape, ContainerStats, DataMount,
    DeploySpec, EmptyCatalogProvider, FenceStatus, Firewall, FirewallError, FirewallRuleGuard,
    FirewallRuleSpec, FirewallRuleState, HeldSlug, JoinRequest, JoinResult, Keychain,
    KeychainBackendAdapter, KeychainError, LanFence, MountSpec, NoopSchedulerProvider,
    NoopUpstreamProvider, OsKeychainEngine, PairingEnroller, PairingError, PortMapping,
    RegistrarError, RemovalPlan, RemoveOptions, RuntimeStatus, STAND_IN_REASON, SchedulerProvider,
    ServiceDefinition, ServiceRegistrar, ServiceScope, ServiceStatus, ServiceTrigger, SlugLocker,
    SlugReleaseGuard, UnavailableContainerRuntime, UnavailableFirewall, UnavailableLanFence,
    UnavailablePairingEnroller, UnavailableServiceRegistrar, UpstreamProvider,
};
#[cfg(any(test, feature = "fakes"))]
pub use traits::{
    FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeLanFence,
    FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider,
};
pub use window_fit::{
    DomReadyPlan, WINDOW_HEIGHT, WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH, WINDOW_WIDTH, WindowFit,
    fit_window, logical_pixels,
};

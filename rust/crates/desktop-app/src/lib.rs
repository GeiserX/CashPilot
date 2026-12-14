//! Wave 0 shared Desktop application core (`cashpilot-desktop-app`).
//!
//! Owns B19a rows: L01–L03, L08–L12, E01, E14, D12, D15, and K06, plus the four
//! engine traits (container runtime, keychain, OS service registrar, firewall)
//! with in-memory fakes for Wave 1 crates (B19b–B19j).

#![deny(unsafe_code)]

pub mod app;
pub mod credentials;
pub mod events;
pub mod language;
pub mod logs;
pub mod notifications;
pub mod settings;
pub mod state;
pub mod traits;
pub mod window_fit;

pub use app::{CatalogEntryMeta, DesktopApp, Engines, StartupOptions};
pub use credentials::{
    CredentialError, decode_credentials_blob, decrypt_field, delete_credentials,
    encode_credentials_blob, encrypt_field, get_credentials, list_credential_slugs,
    save_credentials,
};
pub use events::{
    AppEvent, ERR_STILL_STARTING, EVENT_APP_ERROR, EVENT_APP_NOTICE, EventSink, NoopEventSink,
    RecordingEventSink,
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
    CollectorSetting, EnvSetting, IpChecksView, SUPPORTED_CURRENCIES, SaveSettingsOutcome,
    SettingsState, is_supported_currency, supported_currencies,
};
pub use state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, PendingDeviceLink, ReminderItem,
    RemindersView, RouteState,
};
pub use traits::{
    ContainerError, ContainerInfo, ContainerRuntime, DeploySpec, FakeContainerRuntime,
    FakeFirewall, FakeKeychain, FakeServiceRegistrar, FenceState, Firewall, FirewallError,
    FirewallRuleSpec, FirewallRuleState, Keychain, KeychainBackendAdapter, RegistrarError,
    RemovalPlan, RemoveOptions, RuntimeStatus, ServiceRegistrar, ServiceStatus,
};
pub use window_fit::{
    DomReadyPlan, WINDOW_HEIGHT, WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH, WINDOW_WIDTH, WindowFit,
    fit_window, logical_pixels,
};

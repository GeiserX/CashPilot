//! E01 (`GetAppState`) data structures matching Go `9aeb83bc` JSON schemas.

use crate::notifications::Notification;
use crate::settings::DesktopConfigView;
use crate::traits::{FenceStatus, RuntimeStatus};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One row from the `deployments` table (matches Go `store.Deployment`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentRecord {
    pub slug: String,
    pub container_id: String,
    pub name: String,
    pub image: String,
    pub status: String,
    pub runtime: String,
    /// What it uses now. `None`: not known, which is never 0. The database does not keep it, so a
    /// row read from there has none until [`crate::DesktopApp::fill_usage`].
    #[serde(default)]
    pub cpu_percent: Option<f64>,
    #[serde(default)]
    pub memory_mb: Option<f64>,
    #[serde(default)]
    pub custom_image: String,
    #[serde(default = "default_instances")]
    pub instances: i32,
    #[serde(default)]
    pub wallet_address: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

fn default_instances() -> i32 {
    1
}

/// A copy of a service beside its first one, as the window shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceCopy {
    pub slug: String,
    pub container_id: String,
    pub name: String,
    pub image: String,
    pub status: String,
    /// See [`DeploymentRecord::cpu_percent`].
    pub cpu_percent: Option<f64>,
    pub memory_mb: Option<f64>,
    pub instance: u32,
}

/// One row from the `earnings` table (matches Go `store.EarningsRecord` JSON:
/// no `id`, and `error`/`errorKind`/`fxRateUsd` omitted when empty/None).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EarningsRecord {
    pub platform: String,
    pub balance: f64,
    pub currency: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_usd: Option<f64>,
    #[serde(default)]
    pub created_at: String,
}

/// A service that is here and that the catalog does not offer. It has no address and no
/// code on purpose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotOffered {
    pub slug: String,
    pub name: String,
    pub status: String,
    /// Its provider ended it (status `dead`). The server answers with the same name.
    pub discontinued: bool,
}

/// One row from `pending_device_links`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDeviceLink {
    pub slug: String,
    pub device_id: String,
    pub attempts: i32,
    pub first_at: i64,
    pub next_at: i64,
    pub gave_up: bool,
}

/// Reminder item matching Go `obligations.Item` (`internal/obligations/obligations.go:101-131`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReminderItem {
    pub slug: String,
    pub name: String,
    pub rule: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub action: String,
    pub title: String,
    #[serde(default)]
    pub loss: String,
    #[serde(default)]
    pub occurrence: String,
    pub stage: String,
    #[serde(default)]
    pub due: String,
    /// Always serialized (as `null` when `None`), matching Go `*int` without `omitempty`.
    pub days_left: Option<i32>,
    #[serde(default)]
    pub censored: bool,
    #[serde(default)]
    pub closes: String,
    #[serde(default)]
    pub how: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub checked: String,
    #[serde(default)]
    pub can_done: bool,
    #[serde(default)]
    pub can_snooze: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "go_float"
    )]
    pub balance: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub currency: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "go_float"
    )]
    pub balance_usd: Option<f64>,
}

/// Go `encoding/json` writes a whole float64 without a fraction (`25`, not `25.0`).
fn go_float<S: serde::Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => s.serialize_i64(*f as i64),
        Some(f) => s.serialize_f64(*f),
        None => s.serialize_none(),
    }
}

/// Money-waiting reminders view (matches Go `RemindersView`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemindersView {
    pub joined: bool,
    pub server_url: String,
    pub unknown: bool,
    #[serde(default)]
    pub items: Vec<ReminderItem>,
    #[serde(default)]
    pub muted: Vec<serde_json::Value>,
}

/// Earnings summary slice in `AppState` (matches Go `EarningsSummary`).
/// Populated with live FX/accrual calculations by B19d (`desktop-earnings`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EarningsSummary {
    /// Each account's balance, when a service has more than one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<serde_json::Value>,
    pub display_currency: String,
    pub total: f64,
    pub total_known: bool,
    pub today: f64,
    pub month: f64,
    pub today_change: f64,
    pub month_change: f64,
    #[serde(default)]
    pub breakdown: Vec<serde_json::Value>,
    #[serde(default)]
    pub points: Vec<serde_json::Value>,
    #[serde(default)]
    pub daily: Vec<serde_json::Value>,
    pub rates_stale: bool,
    pub rates_updated: String,
    pub paid_out: Option<f64>,
    pub earned_all_time: Option<f64>,
    pub unpriced_payouts: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fiat_currencies: Vec<String>,
}

/// Route box slice in `AppState` (matches Go `RouteState`).
/// Populated with live proxy/route state by B19c (`desktop-proxies`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteState {
    #[serde(default)]
    pub proxies: Vec<serde_json::Value>,
    #[serde(default)]
    pub refusals: BTreeMap<String, String>,
    #[serde(default)]
    pub needs: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub udp: BTreeMap<String, bool>,
    #[serde(default)]
    pub recorded: BTreeMap<String, i64>,
    #[serde(default)]
    pub running: BTreeMap<String, i64>,
    pub proxied_only: bool,
}

/// Top-level `GetAppState` response (matches Go `AppState` JSON field names).
///
/// Wave 0 (`B19a`) populates: `config`, `runtime`, `deployments`, `outdated_services`,
/// `earnings`, `notifications`, `currencies`, `service_details`, `hostname`,
/// `retrying_devices`, `isolation`, `route.proxied_only`, `reminders.joined/server_url`.
///
/// Wave 1 placeholder ownership:
/// - `B19b`: `services`, `scaling`, `copies`, `drift`
/// - `B19c`: `route` (proxies/refusals/needs/udp/recorded/running)
/// - `B19d`: `summary`, `collector_fields`, `credential_checks`, `added_devices`, `reminders`
/// - `B19e`: `fleet`, `pairing`, `server_commands`, `worker_targets`
/// - `B19g`: `guides`
/// - `B19h`: `state_backups`
/// - `B19i`: `health`, `producer_states`, `stalls`, `stalls_server`
/// - `B19j`: `release_notice`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub config: DesktopConfigView,
    pub runtime: RuntimeStatus,
    pub services: Vec<serde_json::Value>,
    pub deployments: Vec<DeploymentRecord>,
    pub outdated_services: Vec<String>,
    pub earnings: Vec<EarningsRecord>,
    pub guides: Vec<serde_json::Value>,
    pub notifications: Vec<Notification>,
    pub currencies: Vec<String>,
    pub summary: EarningsSummary,
    pub health: BTreeMap<String, serde_json::Value>,
    pub producer_states: BTreeMap<String, serde_json::Value>,
    pub service_details: BTreeMap<String, String>,
    pub fleet: Option<serde_json::Value>,
    pub pairing: Option<serde_json::Value>,
    pub server_commands: Option<serde_json::Value>,
    pub hostname: String,
    pub collector_fields: BTreeMap<String, Vec<serde_json::Value>>,
    pub credential_checks: Vec<String>,
    /// The services whose balance this computer can read.
    pub balance_readers: Vec<String>,
    pub scaling: BTreeMap<String, serde_json::Value>,
    pub copies: BTreeMap<String, Vec<ServiceCopy>>,
    pub added_devices: BTreeMap<String, String>,
    pub retrying_devices: BTreeMap<String, String>,
    pub state_backups: Vec<serde_json::Value>,
    pub drift: BTreeMap<String, Vec<String>>,
    pub isolation: Option<FenceStatus>,
    pub route: RouteState,
    pub reminders: RemindersView,
    pub stalls: Vec<serde_json::Value>,
    pub stalls_server: String,
    pub worker_targets: Vec<serde_json::Value>,
    pub release_notice: Option<serde_json::Value>,
    /// The services in use, those that a failed read left open, and whether one did so
    /// for all of them. The window fills the three (`desktop-services::in_use`).
    pub in_use: Vec<String>,
    pub in_use_unknown: Vec<String>,
    pub in_use_all_unknown: bool,
    /// The services that are here (deployed, or with a balance) and that the catalog does
    /// not offer any more. `services` lacks them, so no page offers to set one up. The
    /// window fills it (`desktop-services::catalog_view`).
    pub not_offered: Vec<NotOffered>,
    /// The parts this build does not fill, by name (`crate::not_ready`). The screens
    /// show "not available yet" there, never the empty value.
    #[serde(default)]
    pub not_ready: Vec<String>,
}

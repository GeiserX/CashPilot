//! E01 (`GetAppState`) data structures matching Go `app.go:487-717` JSON schema.

use crate::notifications::Notification;
use crate::traits::{ContainerInfo, FenceState, RuntimeStatus};
use cashpilot_desktop_runtime::config::DesktopConfig;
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
    #[serde(default)]
    pub cpu_percent: f64,
    #[serde(default)]
    pub memory_mb: f64,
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

/// One row from the `earnings` table (matches Go `store.EarningsRecord`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EarningsRecord {
    pub id: i64,
    pub platform: String,
    pub balance: f64,
    pub currency: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub error_kind: String,
    #[serde(default)]
    pub created_at: String,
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

/// Fixed-date reminder item (matches Go `obligations.Item` subset used by bell and panel).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReminderItem {
    pub slug: String,
    pub name: String,
    pub rule: String,
    pub title: String,
    pub stage: String,
    #[serde(default)]
    pub due: String,
    #[serde(default)]
    pub closes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_left: Option<i32>,
}

/// Money-waiting reminders view (matches Go `RemindersView`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EarningsSummary {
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
    pub unpriced_payouts: i32,
}

/// Route box slice in `AppState` (matches Go `RouteState`).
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
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub config: DesktopConfig,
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
    pub scaling: BTreeMap<String, serde_json::Value>,
    pub copies: BTreeMap<String, Vec<ContainerInfo>>,
    pub added_devices: BTreeMap<String, String>,
    pub retrying_devices: BTreeMap<String, String>,
    pub state_backups: Vec<serde_json::Value>,
    pub drift: BTreeMap<String, Vec<String>>,
    pub isolation: Option<FenceState>,
    pub route: RouteState,
    pub reminders: RemindersView,
    pub stalls: Vec<serde_json::Value>,
    pub stalls_server: String,
    pub worker_targets: Vec<serde_json::Value>,
    pub release_notice: Option<serde_json::Value>,
}

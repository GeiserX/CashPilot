//! E14: Notification bell aggregation.
//!
//! Covers all six bell categories in Go `app.go:2492-2566`, `runtime_gate.go:69-102`,
//! and `reminders_app.go:170-199`:
//! 1. runtime (offline / setup task / native-only)
//! 2. outdated image
//! 3. collector error (suppressed while joined/follower)
//! 4. unlinked device (suppressed while joined/follower)
//! 5. deadline (fixed-date reminders with `closes != ""`)
//! 6. device link given up (`pending_device_links.gave_up = 1`)
//!
//! Plus the `"noServices"` info item when no deployments exist.

use crate::state::{DeploymentRecord, EarningsRecord, PendingDeviceLink, ReminderItem};
use crate::traits::RuntimeStatus;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One item in the notification bell (matches Go `Notification` JSON shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub level: String,
    pub title: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub runtime: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<ReminderItem>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Inputs required to assemble the notification bell deterministically.
#[derive(Debug)]
pub struct NotificationInputs<'a> {
    pub runtime: &'a RuntimeStatus,
    pub joined: bool,
    pub deployments: &'a [DeploymentRecord],
    pub outdated_slugs: &'a [String],
    pub service_names: &'a BTreeMap<String, String>,
    pub earnings: &'a [EarningsRecord],
    pub unlinked_devices: &'a BTreeMap<String, Vec<String>>,
    pub pending_device_links: &'a [PendingDeviceLink],
    pub reminders: &'a [ReminderItem],
}

/// Build the notification bell list in the exact Go order.
pub fn build_notifications(input: &NotificationInputs<'_>) -> Vec<Notification> {
    let mut items = Vec::new();

    // 1. Runtime status notification
    if let Some(notice) = runtime_notification(input.runtime) {
        items.push(notice);
    }

    // 2. Outdated image notifications
    for slug in input.outdated_slugs {
        let name = input
            .service_names
            .get(slug)
            .map(String::as_str)
            .unwrap_or(slug.as_str());
        items.push(Notification {
            level: "warning".to_owned(),
            title: format!("Update available for {name}"),
            message: "A newer container image is in the catalog. Redeploy to update.".to_owned(),
            runtime: false,
            reminder: None,
        });
    }

    // 3 & 4. Collector errors and unlinked devices (suppressed while joined as follower)
    if !input.joined {
        for rec in input.earnings {
            if !rec.error.is_empty() {
                items.push(Notification {
                    level: "error".to_owned(),
                    title: format!("Collector error: {}", rec.platform),
                    message: rec.error.clone(),
                    runtime: false,
                    reminder: None,
                });
            }
        }

        let pending_set: BTreeSet<(&str, &str)> = input
            .pending_device_links
            .iter()
            .map(|p| (p.slug.as_str(), p.device_id.as_str()))
            .collect();

        for dep in input.deployments {
            if let Some(ids) = input.unlinked_devices.get(&dep.slug) {
                let filtered: Vec<&str> = ids
                    .iter()
                    .map(String::as_str)
                    .filter(|id| !pending_set.contains(&(dep.slug.as_str(), *id)))
                    .collect();
                if !filtered.is_empty() {
                    let name = input
                        .service_names
                        .get(&dep.slug)
                        .map(String::as_str)
                        .unwrap_or(dep.slug.as_str());
                    items.push(Notification {
                        level: "warning".to_owned(),
                        title: format!("{name}: device not linked"),
                        message: format!(
                            "Device(s) not linked to your account: {}",
                            filtered.join("; ")
                        ),
                        runtime: false,
                        reminder: None,
                    });
                }
            }
        }
    }

    // 5. Device link given up
    for row in input.pending_device_links {
        if row.gave_up {
            let name = input
                .service_names
                .get(&row.slug)
                .map(String::as_str)
                .unwrap_or(row.slug.as_str());
            items.push(Notification {
                level: "warning".to_owned(),
                title: format!("{name}: could not link device"),
                message: format!(
                    "Automatic device registration gave up for {}. Link it manually.",
                    row.device_id
                ),
                runtime: false,
                reminder: None,
            });
        }
    }

    // 6. No deployed services advisory
    if input.deployments.is_empty() {
        items.push(Notification {
            level: "info".to_owned(),
            title: "No services deployed".to_owned(),
            message: "Deploy a service from the catalog to start earning.".to_owned(),
            runtime: false,
            reminder: None,
        });
    }

    // 7. Fixed-date reminder deadlines (appended in GetAppState right after notifications())
    items.extend(deadline_notifications(input.reminders));

    items
}

/// Runtime notification (matches Go `runtime_gate.go:69-102`).
pub fn runtime_notification(status: &RuntimeStatus) -> Option<Notification> {
    if !status.available && !status.native_available {
        return Some(Notification {
            level: "warning".to_owned(),
            title: "Container runtime offline".to_owned(),
            message: status.message.clone(),
            runtime: true,
            reminder: None,
        });
    }
    if status.available && !status.setup_task.is_empty() {
        return Some(Notification {
            level: "warning".to_owned(),
            title: "Finish Docker setup".to_owned(),
            message: format!("Next step: {}", status.setup_task),
            runtime: true,
            reminder: None,
        });
    }
    if !status.available && status.native_available {
        let message = if status.native_services.is_empty() {
            "Only native apps can run until Docker is ready.".to_owned()
        } else {
            format!(
                "Only {} can run until Docker is ready.",
                status.native_services.join(", ")
            )
        };
        return Some(Notification {
            level: "warning".to_owned(),
            title: "Docker not ready".to_owned(),
            message,
            runtime: true,
            reminder: None,
        });
    }
    None
}

/// Fixed-date reminder deadline notifications (matches Go `reminders_app.go:170-199`).
pub fn deadline_notifications(reminders: &[ReminderItem]) -> Vec<Notification> {
    let mut out = Vec::new();
    for item in reminders {
        if item.closes.is_empty() {
            continue;
        }
        let level = if item.stage == "overdue" || item.stage == "closing" {
            "error"
        } else if item.days_left.is_some_and(|d| d <= 7) {
            "warning"
        } else {
            "info"
        };
        let message = if item.stage == "closing" {
            format!("Closes on {}.", item.closes)
        } else {
            format!("Due by {} (closes {}).", item.due, item.closes)
        };
        out.push(Notification {
            level: level.to_owned(),
            title: format!("{}: {}", item.name, item.title),
            message,
            runtime: false,
            reminder: Some(item.clone()),
        });
    }
    out
}

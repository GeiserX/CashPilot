//! E14: Notification bell aggregation matching Go `9aeb83bc` (`app.go:2492-2566`,
//! `runtime_gate.go:69-102`, `app_device_links.go:208-233`, `reminders_app.go:170-199`).
//!
//! Covers all six bell categories with exact Go `go.app.notify.*` localized strings
//! and gating rules:
//! 1. runtime (offline / setup task / native-only)
//! 2. outdated image (using Go `catalog.ImageOutdated`)
//! 3. collector error (suppressed while joined/follower)
//! 4. unlinked device (suppressed while joined/follower; requires `device_link`, includes steps + URL)
//! 5. device link given up (requires `gave_up`, `device_link`, running device, and still unlinked)
//! 6. deadline (fixed-date reminders with `closes != ""`)
//!
//! Plus the `"noServices"` info item before the first deployment or balance reading.

use crate::app::{CatalogEntryMeta, DeviceLinkMeta};
use crate::i18n;
use crate::state::{DeploymentRecord, EarningsRecord, PendingDeviceLink, ReminderItem};
use crate::traits::{RuntimeStatus, STAND_IN_REASON};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One item in the notification bell (matches Go `Notification` JSON shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub level: String,
    pub title: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub runtime: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<ReminderItem>,
    #[serde(skip)]
    pub dynamic: Option<DynamicNotification>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DynamicNotification {
    Stall {
        service: String,
        copy: i64,
        container: String,
        sent: f64,
        peers: f64,
        hours: i64,
    },
}

impl Notification {
    /// Construct a stall notification whose text is re-rendered whenever the
    /// bell is read in a different locale.
    pub fn stall(
        locale: &str,
        service: &str,
        copy: i64,
        container: &str,
        sent: f64,
        peers: f64,
        hours: i64,
    ) -> Self {
        let out = Self {
            level: "warning".to_owned(),
            title: String::new(),
            message: String::new(),
            runtime: false,
            reminder: None,
            dynamic: Some(DynamicNotification::Stall {
                service: service.to_owned(),
                copy,
                container: container.to_owned(),
                sent,
                peers,
                hours,
            }),
        };
        out.localize(locale)
    }

    /// Construct a stall notification from an alert that has no retained
    /// parameters, preserving its stored message while translating its title.
    pub fn stall_with_message(locale: &str, service: &str, copy: i64, message: &str) -> Self {
        let mut out = Self::stall(locale, service, copy, "", 0.0, 0.0, 0);
        out.dynamic = None;
        out.message = message.to_owned();
        out
    }

    fn localize(mut self, locale: &str) -> Self {
        let Some(DynamicNotification::Stall {
            service,
            copy,
            container,
            sent,
            peers,
            hours,
        }) = self.dynamic.clone()
        else {
            return self;
        };
        let copy_label = if copy == 0 {
            i18n::t(locale, "go.app.stall.proxiedCopy", &[])
        } else {
            i18n::t_params(locale, "go.app.stall.copy", &serde_json::json!({"n": copy}))
        };
        let mb = |rate: f64| {
            if rate < 0.1 * 1_000_000.0 {
                i18n::t(locale, "go.app.stall.underMB", &[("mb", "0.1")])
            } else {
                i18n::t(
                    locale,
                    "go.app.stall.mb",
                    &[("mb", &format!("{:.1}", rate / 1_000_000.0))],
                )
            }
        };
        self.title = i18n::t(
            locale,
            "go.app.notify.stall.title",
            &[("service", &service), ("copy", &copy_label)],
        );
        self.message = i18n::t_params(
            locale,
            "go.app.stall.message",
            &serde_json::json!({
                "name": service,
                "copy": copy_label,
                "container": container,
                "sent": mb(sent),
                "hours": hours,
                "peers": mb(peers),
            }),
        );
        self
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Inputs required to assemble the notification bell deterministically.
#[derive(Debug)]
pub struct NotificationInputs<'a> {
    pub locale: &'a str,
    pub runtime: &'a RuntimeStatus,
    pub joined: bool,
    pub deployments: &'a [DeploymentRecord],
    pub outdated_slugs: &'a [String],
    pub catalog_meta: &'a [CatalogEntryMeta],
    pub earnings: &'a [EarningsRecord],
    pub unlinked_devices: &'a BTreeMap<String, Vec<String>>,
    /// Map of `slug -> device_id` currently deployed & saved in credentials (Go `runsDevice`).
    pub running_device_ids: &'a BTreeMap<String, String>,
    pub pending_device_links: &'a [PendingDeviceLink],
    pub reminders: &'a [ReminderItem],
    /// Go `stallNotifications` (`app.go:2525`), rendered using the active locale
    /// when the stall checker supplies the bell items.
    pub stalls: &'a [Notification],
    /// See `DesktopApp::set_unsettled`.
    pub unsettled: &'a [String],
    /// See `DesktopApp::tell`. The newest first.
    pub told: &'a [String],
}

/// Build the notification bell list in the exact Go order and wording.
pub fn build_notifications(input: &NotificationInputs<'_>) -> Vec<Notification> {
    let mut items = Vec::new();
    let by_slug: BTreeMap<&str, &CatalogEntryMeta> = input
        .catalog_meta
        .iter()
        .map(|m| (m.slug.as_str(), m))
        .collect();

    // 1. Runtime status notification
    if let Some(notice) = runtime_notification(input.locale, input.runtime) {
        items.push(notice);
    }

    // 2. Outdated image notifications
    for slug in input.outdated_slugs {
        let name = by_slug
            .get(slug.as_str())
            .map(|m| m.name.as_str())
            .unwrap_or(slug.as_str());
        items.push(Notification {
            level: "warning".to_owned(),
            title: i18n::t(
                input.locale,
                "go.app.notify.update.title",
                &[("name", name)],
            ),
            message: i18n::t(input.locale, "go.app.notify.update.message", &[]),
            runtime: false,
            reminder: None,
            dynamic: None,
        });
    }

    // 3 & 4. Collector errors and unlinked devices (suppressed while joined as follower)
    if !input.joined {
        for rec in input.earnings {
            if !rec.error.is_empty() {
                items.push(Notification {
                    level: "error".to_owned(),
                    title: i18n::t(
                        input.locale,
                        "go.app.notify.collector.title",
                        &[("platform", &rec.platform)],
                    ),
                    message: rec.error.clone(),
                    runtime: false,
                    reminder: None,
                    dynamic: None,
                });
            }
        }

        let pending_set: BTreeSet<(&str, &str)> = input
            .pending_device_links
            .iter()
            .map(|p| (p.slug.as_str(), p.device_id.as_str()))
            .collect();

        for dep in input.deployments {
            let Some(entry) = by_slug.get(dep.slug.as_str()) else {
                continue;
            };
            let Some(ref link) = entry.device_link else {
                continue;
            };
            let Some(ids) = input.unlinked_devices.get(&dep.slug) else {
                continue;
            };
            let filtered: Vec<&str> = ids
                .iter()
                .map(String::as_str)
                .filter(|id| !pending_set.contains(&(dep.slug.as_str(), *id)))
                .collect();
            if filtered.is_empty() {
                continue;
            }
            let lines: Vec<String> = filtered
                .iter()
                .map(|id| format_device_line(id, link))
                .collect();
            let devices_joined = lines.join("; ");
            items.push(Notification {
                level: "warning".to_owned(),
                title: i18n::t(
                    input.locale,
                    "go.app.notify.unlinked.title",
                    &[("name", &entry.name)],
                ),
                message: i18n::t(
                    input.locale,
                    "go.app.notify.unlinked.message",
                    &[("steps", link.steps.trim()), ("devices", &devices_joined)],
                ),
                runtime: false,
                reminder: None,
                dynamic: None,
            });
        }
    }

    // 5. Device link given up (matches Go app_device_links.go:208-232):
    // requires gave_up, catalog entry with DeviceLink, runsDevice, AND still in Unlinked.
    for row in input.pending_device_links {
        if !row.gave_up {
            continue;
        }
        let Some(entry) = by_slug.get(row.slug.as_str()) else {
            continue;
        };
        let Some(ref link) = entry.device_link else {
            continue;
        };
        let runs_here = input
            .running_device_ids
            .get(&row.slug)
            .is_some_and(|id| id == &row.device_id);
        let still_unlinked = input
            .unlinked_devices
            .get(&row.slug)
            .is_some_and(|ids| ids.iter().any(|id| id == &row.device_id));
        if !runs_here || !still_unlinked {
            continue;
        }
        let formatted_url = substitute_device_url(link, &row.device_id);
        let msg = i18n::t(
            input.locale,
            "go.app.notify.deviceGaveUp.message",
            &[
                ("name", &entry.name),
                ("device", &row.device_id),
                ("steps", link.steps.trim()),
                ("url", &formatted_url),
            ],
        );
        items.push(Notification {
            level: "warning".to_owned(),
            title: i18n::t(
                input.locale,
                "go.app.notify.unlinked.title",
                &[("name", &entry.name)],
            ),
            message: msg.trim().to_owned(),
            runtime: false,
            reminder: None,
            dynamic: None,
        });
    }

    // Traffic stall alerts (Go `stallNotifications`, appended before the advisory).
    items.extend(
        input
            .stalls
            .iter()
            .cloned()
            .map(|n| n.localize(input.locale)),
    );

    if !input.unsettled.is_empty() {
        items.push(Notification {
            level: "warning".to_owned(),
            title: i18n::t(input.locale, "go.app.settings.proxiedOnly.label", &[]),
            message: i18n::t(
                input.locale,
                "go.app.notify.holdDirect.message",
                &[("names", &input.unsettled.join(", "))],
            ),
            runtime: false,
            reminder: None,
            dynamic: None,
        });
    }

    for text in input.told {
        items.push(Notification {
            level: "warning".to_owned(),
            // The name of a product, so it is the same in every language.
            title: "Docker".to_owned(),
            message: text.clone(),
            runtime: false,
            reminder: None,
            dynamic: None,
        });
    }

    // 6. Even a failed balance reading means the user already tracks a service.
    if input.deployments.is_empty() && input.earnings.is_empty() {
        items.push(Notification {
            level: "info".to_owned(),
            title: i18n::t(input.locale, "go.app.notify.noServices.title", &[]),
            message: i18n::t(input.locale, "go.app.notify.noServices.message", &[]),
            runtime: false,
            reminder: None,
            dynamic: None,
        });
    }

    // 7. Fixed-date reminder deadlines
    items.extend(deadline_notifications(input.locale, input.reminders));

    items
}

fn substitute_device_url(link: &DeviceLinkMeta, device_id: &str) -> String {
    if link.url.is_empty() {
        return String::new();
    }
    let escaped = percent_encode_path_segment(device_id);
    link.url.replace(&format!("${{{}}}", link.id_env), &escaped)
}

fn format_device_line(device_id: &str, link: &DeviceLinkMeta) -> String {
    let url = substitute_device_url(link, device_id);
    if url.is_empty() {
        device_id.to_owned()
    } else {
        format!("{device_id} {url}")
    }
}

/// Percent-encode a URL path segment matching Go `net/url.PathEscape`.
fn percent_encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let safe = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'~' | b'$' | b'&' | b'+' | b':' | b'=' | b'@'
            );
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Runtime notification (matches Go `runtime_gate.go:69-102`).
pub fn runtime_notification(locale: &str, status: &RuntimeStatus) -> Option<Notification> {
    if status.reason == STAND_IN_REASON {
        return None;
    }
    if !status.available && !status.native_available {
        return Some(Notification {
            level: "warning".to_owned(),
            title: i18n::t(locale, "go.app.notify.runtimeOffline.title", &[]),
            message: status.message.clone(),
            runtime: true,
            reminder: None,
            dynamic: None,
        });
    }
    if status.available && !status.setup_task.is_empty() {
        return Some(Notification {
            level: "warning".to_owned(),
            title: i18n::t(locale, "go.app.notify.dockerSetup.title", &[]),
            message: i18n::t(
                locale,
                "go.app.notify.dockerSetup.message",
                &[("task", &status.setup_task)],
            ),
            runtime: true,
            reminder: None,
            dynamic: None,
        });
    }
    if !status.available && status.native_available {
        let message = if status.native_services.is_empty() {
            i18n::t(locale, "go.app.notify.dockerNotReady.fewApps", &[])
        } else {
            let apps = status.native_services.join(", ");
            i18n::t(
                locale,
                "go.app.notify.dockerNotReady.message",
                &[("apps", &apps)],
            )
        };
        return Some(Notification {
            level: "warning".to_owned(),
            title: i18n::t(locale, "go.app.notify.dockerNotReady.title", &[]),
            message,
            runtime: true,
            reminder: None,
            dynamic: None,
        });
    }
    None
}

/// Fixed-date reminder deadline notifications (matches Go `reminders_app.go:170-199`).
pub fn deadline_notifications(locale: &str, reminders: &[ReminderItem]) -> Vec<Notification> {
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
            i18n::t(
                locale,
                "go.app.notify.deadline.closing",
                &[("closes", &item.closes)],
            )
        } else {
            i18n::t(
                locale,
                "go.app.notify.deadline.message",
                &[("due", &item.due), ("closes", &item.closes)],
            )
        };
        out.push(Notification {
            level: level.to_owned(),
            title: i18n::t(
                locale,
                "go.app.notify.deadline.title",
                &[("name", &item.name), ("title", &item.title)],
            ),
            message,
            runtime: false,
            reminder: Some(item.clone()),
            dynamic: None,
        });
    }
    out
}

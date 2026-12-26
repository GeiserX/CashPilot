//! Fleet directory state and manual device management (**F01**, **F02**, **F03**).
//!
//! Matches Go `app.go` (`GetFleetState`, `AddFleetDevice`, `RemoveFleetDevice`).

use crate::db::{self, FleetDb};
use crate::lead_workers::{FleetCopies, not_lead, worker_reason};
use crate::miners::MinerSnapshot;
use crate::protocol::{go_arch, go_os};
use crate::reach::{FleetReach, fleet_reach, fleet_url_for};
use crate::store_fleet::{
    FleetContainer, FleetDevice, delete_fleet_device, effective_fleet_status, fleet_command_key,
    fleet_offline_after_secs, fleet_reports, list_deployment_slugs, list_fleet_devices,
    sweep_stale_fleet_devices, upsert_fleet_device,
};
use cashpilot_desktop_app::i18n::{current, t};
use cashpilot_desktop_app::{KEY_MASK, fleet_snippets, shown_address};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Per-worker copies and commandability reason shown on the Fleet page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerCommandsView {
    pub reason: String,
    pub copies: Vec<FleetContainer>,
}

/// Complete Fleet page state (F01, matches Go `FleetState`).
/// It never holds the fleet key: the snippets have [`KEY_MASK`] in its place, and Rust
/// copies the real ones (`SecretCopier`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetState {
    pub miners: Option<BTreeMap<String, MinerSnapshot>>,
    pub workers: usize,
    pub mobiles: usize,
    pub online: usize,
    pub services: usize,
    pub devices: Vec<FleetDevice>,
    pub ui_url: String,
    pub local_api_url: String,
    pub reach: FleetReach,
    pub api_key_saved: bool,
    pub api_listening: bool,
    pub worker_snippet: String,
    pub mobile_snippet: String,
    pub worker_commands: BTreeMap<String, WorkerCommandsView>,
    /// This computer's public address with its score of the IP checks. `null` while nobody knows
    /// the address.
    pub this_line: Option<serde_json::Value>,
}

/// Inputs required to build [`FleetState`] (F01).
pub struct FleetStateInputs<'a> {
    pub conn: &'a Connection,
    pub master_key: &'a [u8; 32],
    pub hostname: &'a str,
    pub hostname_prefix: &'a str,
    pub fleet_bind_address: &'a str,
    pub fleet_port: u16,
    pub fleet_server_enabled: bool,
    pub joined: bool,
    pub listen_addr: &'a str,
    pub lan_address: &'a str,
    pub fleet_key: &'a str,
    pub visible_services_count: usize,
    pub local_miners: Option<MinerSnapshot>,
    pub now: DateTime<Utc>,
}

/// **F01**: `GetFleetState`.
pub fn get_fleet_state(inputs: &FleetStateInputs<'_>) -> Result<FleetState, String> {
    let remote_devices = list_fleet_devices(inputs.conn)?;
    let local_services = list_deployment_slugs(inputs.conn)?;
    let local = FleetDevice {
        id: 0,
        name: if inputs.hostname.trim().is_empty() {
            "desktop".to_owned()
        } else {
            inputs.hostname.to_owned()
        },
        kind: "desktop".to_owned(),
        endpoint: "local".to_owned(),
        os: go_os(std::env::consts::OS).to_owned(),
        arch: go_arch(std::env::consts::ARCH).to_owned(),
        status: "online".to_owned(),
        services: local_services,
        last_seen: inputs.now.to_rfc3339(),
        egress_ip: String::new(),
    };

    let mut devices = Vec::with_capacity(remote_devices.len() + 1);
    devices.push(local);
    devices.extend(remote_devices);

    let mut workers = 0usize;
    let mut mobiles = 0usize;
    let mut online = 0usize;
    for d in &mut devices {
        d.status = effective_fleet_status(
            &d.status,
            &d.last_seen,
            fleet_offline_after_secs(&d.kind),
            inputs.now,
        );
        if d.kind == "mobile" {
            mobiles += 1;
        } else {
            workers += 1;
        }
        if d.status == "online" {
            online += 1;
        }
    }

    let reports = fleet_reports(inputs.conn).ok();
    let miners = reports.as_ref().map(|reps| {
        let mut out = BTreeMap::new();
        if let Some(local_snap) = inputs.local_miners.clone() {
            out.insert("0".to_owned(), local_snap);
        }
        for d in &devices {
            if d.id > 0
                && let Some(r) = reps.get(&d.id)
                && let Some(ref m) = r.miners
            {
                out.insert(d.id.to_string(), m.clone());
            }
        }
        out
    });

    let listen_for_url = if inputs.listen_addr.is_empty() {
        format!("{}:{}", inputs.fleet_bind_address, inputs.fleet_port)
    } else {
        inputs.listen_addr.to_owned()
    };
    let ui_url = fleet_url_for(&listen_for_url, || inputs.lan_address.to_owned());
    let local_api_url = format!("http://127.0.0.1:{}", inputs.fleet_port);
    let reach = fleet_reach(
        inputs.fleet_server_enabled,
        inputs.listen_addr,
        inputs.fleet_bind_address,
        inputs.fleet_port,
    );

    let lead_err = not_lead(inputs.joined, inputs.fleet_server_enabled)
        .map(|why| format!("{}.", upper_first(&why)));

    let mut worker_commands = BTreeMap::new();
    for d in &devices {
        if d.kind != "worker" || d.id <= 0 {
            continue;
        }
        let copies = reports
            .as_ref()
            .and_then(|r| r.get(&d.id))
            .map(|r| r.containers.clone())
            .unwrap_or_default();
        let reason = if let Some(ref le) = lead_err {
            le.clone()
        } else {
            let key = fleet_command_key(inputs.conn, inputs.master_key, d.id).ok();
            worker_reason(d, d.status == "online", key.as_ref())
        };
        worker_commands.insert(d.id.to_string(), WorkerCommandsView { reason, copies });
    }

    // Only what is shown: the reasons above need the address as the device sent it.
    // A user can also write a note here ("in the kitchen"), and one without these characters
    // has no login.
    let unclear = |d: &&mut FleetDevice| d.id > 0 && d.endpoint.contains(['@', '%']);
    for d in devices.iter_mut().filter(unclear) {
        d.endpoint = shown_address(&d.endpoint);
    }

    let api_key_saved = !inputs.fleet_key.is_empty();
    let (worker_snippet, mobile_snippet) = fleet_snippets(
        &ui_url,
        if api_key_saved { KEY_MASK } else { "" },
        inputs.hostname_prefix,
    );

    Ok(FleetState {
        miners,
        workers,
        mobiles,
        online,
        services: inputs.visible_services_count,
        devices,
        ui_url,
        local_api_url,
        reach,
        api_key_saved,
        api_listening: !inputs.listen_addr.is_empty(),
        worker_snippet,
        mobile_snippet,
        worker_commands,
        this_line: None,
    })
}

fn upper_first(s: &str) -> String {
    let mut chars = s.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

/// **F02**: `AddFleetDevice`: validate and save a device the user adds by hand. The caller
/// answers with [`get_fleet_state`].
///
/// Adding a device that is here already rewrites it as offline. If it was online, its
/// services stop counting as in use, so the window is told.
pub fn add_fleet_device(
    db: &(impl FleetDb + ?Sized),
    copies: &FleetCopies,
    values: &BTreeMap<String, String>,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let value = |key: &str| values.get(key).map_or("", |s| s.trim()).to_owned();
    let device = FleetDevice {
        id: 0,
        name: value("name"),
        kind: match value("kind").as_str() {
            "mobile" => "mobile".to_owned(),
            _ => "worker".to_owned(),
        },
        endpoint: value("endpoint"),
        os: value("os"),
        arch: value("arch"),
        status: "offline".to_owned(),
        services: value("services")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        last_seen: "not connected yet".to_owned(),
        egress_ip: String::new(),
    };
    if device.name.is_empty() {
        return Err(t(&current(), "go.app.fleet.error.nameRequired", &[]));
    }
    // The lock keeps a heartbeat from landing between the read and the write.
    let pending = copies.lock();
    let was_in_use = db::write(db, |c| {
        let before = list_fleet_devices(c)?
            .into_iter()
            .find(|d| d.kind == device.kind && d.name == device.name);
        upsert_fleet_device(c, device.clone())?;
        Ok(before.is_some_and(|b| {
            let limit = fleet_offline_after_secs(&b.kind);
            !b.services.is_empty()
                && effective_fleet_status(&b.status, &b.last_seen, limit, now) == "online"
        }))
    })?;
    drop(pending);
    if was_in_use {
        copies.announce();
    }
    Ok(())
}

/// **F03**: `RemoveFleetDevice`: delete a device, never this computer. Its copies go with it,
/// maybe the last copy of a service, so the window is told.
pub fn remove_fleet_device(
    db: &(impl FleetDb + ?Sized),
    copies: &FleetCopies,
    id: i64,
) -> Result<(), String> {
    if id <= 0 {
        return Err(t(&current(), "go.app.fleet.error.removeLocal", &[]));
    }
    let pending = copies.lock();
    db::write(db, |c| delete_fleet_device(c, id))?;
    drop(pending);
    copies.announce();
    Ok(())
}

/// Go `sweepFleet`: [`sweep_stale_fleet_devices`] under the lock of the heartbeats, so a
/// device that reports right now is not taken for a silent one. The collection cycle runs it
/// and tells the window.
pub fn sweep_fleet(
    db: &(impl FleetDb + ?Sized),
    copies: &FleetCopies,
    offline_after_secs: i64,
    mobile_offline_after_secs: i64,
    reap_after_secs: i64,
) -> Result<(u64, u64), String> {
    let _pending = copies.lock();
    db::write(db, |c| {
        sweep_stale_fleet_devices(
            c,
            offline_after_secs,
            mobile_offline_after_secs,
            reap_after_secs,
            Utc::now(),
        )
    })
}

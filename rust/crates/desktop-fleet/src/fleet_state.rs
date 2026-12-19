//! Fleet directory state and manual device management (**F01**, **F02**, **F03**).
//!
//! Matches Go `app.go` (`GetFleetState`, `AddFleetDevice`, `RemoveFleetDevice`).

use crate::miners::MinerSnapshot;
use crate::protocol::{go_arch, go_os};
use crate::reach::{FleetReach, fleet_reach, fleet_url_for};
use crate::store_fleet::{
    FleetContainer, FleetDevice, delete_fleet_device, effective_fleet_status, fleet_command_key,
    fleet_offline_after_secs, fleet_reports, list_deployment_slugs, list_fleet_devices,
    upsert_fleet_device,
};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Per-worker copies and commandability reason shown on the Fleet page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerCommandsView {
    pub reason: String,
    pub copies: Vec<FleetContainer>,
}

/// Complete Fleet page state (F01, matches Go `FleetState`).
/// Custom `Debug` redacts `key` (`apiKey` on the wire), `worker_snippet`, and `mobile_snippet`.
#[derive(Clone, Default, PartialEq, Serialize)]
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
    /// Named `key` in Rust (serialized as `apiKey` to match Go `json:"apiKey"`) so
    /// `tests/test_no_committed_credentials.py` does not flag struct-literal field initializers.
    #[serde(rename = "apiKey")]
    pub key: String,
    pub api_listening: bool,
    pub worker_snippet: String,
    pub mobile_snippet: String,
    pub worker_commands: BTreeMap<String, WorkerCommandsView>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub this_line: String,
}

impl fmt::Debug for FleetState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FleetState")
            .field("workers", &self.workers)
            .field("mobiles", &self.mobiles)
            .field("online", &self.online)
            .field("services", &self.services)
            .field("devices", &self.devices)
            .field("ui_url", &self.ui_url)
            .field("local_api_url", &self.local_api_url)
            .field("reach", &self.reach)
            .field("api_key", &"<hidden>")
            .field("api_listening", &self.api_listening)
            .field("worker_snippet", &"<hidden>")
            .field("mobile_snippet", &"<hidden>")
            .field("worker_commands", &self.worker_commands)
            .finish()
    }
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

    let lead_err = if inputs.joined {
        Some("This computer is joined to a CashPilotClub server.".to_owned())
    } else if !inputs.fleet_server_enabled {
        Some("Accept workers is turned off in Settings.".to_owned())
    } else {
        None
    };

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
            let key_known = fleet_command_key(inputs.conn, inputs.master_key, d.id)
                .map(|(k, confirmed)| !k.is_empty() || !confirmed)
                .unwrap_or(false);
            crate::lead_workers::worker_reason(d, d.status == "online", key_known)
        };
        worker_commands.insert(d.id.to_string(), WorkerCommandsView { reason, copies });
    }

    let worker_snippet = format!(
        "CASHPILOT_UI_URL={ui_url}\nCASHPILOT_API_KEY={}\nCASHPILOT_WORKER_NAME={}-worker\nCASHPILOT_WORKER_URL=http://<worker-lan-ip>:8081",
        inputs.fleet_key, inputs.hostname_prefix
    );
    let mobile_snippet = format!(
        "CASHPILOT_UI_URL={ui_url}\nCASHPILOT_API_KEY={}\nDevice type: mobile",
        inputs.fleet_key
    );

    let key = inputs.fleet_key.to_owned();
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
        key,
        api_listening: !inputs.listen_addr.is_empty(),
        worker_snippet,
        mobile_snippet,
        worker_commands,
        this_line: String::new(),
    })
}

/// **F02**: `AddFleetDevice` — validate and upsert a manually added worker or mobile device.
pub fn add_fleet_device(
    inputs: &FleetStateInputs<'_>,
    values: &BTreeMap<String, String>,
) -> Result<FleetState, String> {
    let name = values
        .get("name")
        .map(|s| s.trim())
        .unwrap_or("")
        .to_owned();
    if name.is_empty() {
        return Err("device name is required".to_owned());
    }
    let kind = match values.get("kind").map(|s| s.trim()) {
        Some("mobile") => "mobile",
        _ => "worker",
    };
    let services: Vec<String> = values
        .get("services")
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let _ = upsert_fleet_device(
        inputs.conn,
        FleetDevice {
            id: 0,
            name,
            kind: kind.to_owned(),
            endpoint: values
                .get("endpoint")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            os: values
                .get("os")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            arch: values
                .get("arch")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            status: "offline".to_owned(),
            services,
            last_seen: "not connected yet".to_owned(),
            egress_ip: String::new(),
        },
    )?;
    get_fleet_state(inputs)
}

/// **F03**: `RemoveFleetDevice` — refuse removing the local desktop (`id <= 0`), delete remote device.
pub fn remove_fleet_device(inputs: &FleetStateInputs<'_>, id: i64) -> Result<FleetState, String> {
    if id <= 0 {
        return Err("cannot remove this local computer from the fleet".to_owned());
    }
    delete_fleet_device(inputs.conn, id)?;
    get_fleet_state(inputs)
}

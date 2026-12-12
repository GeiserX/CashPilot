//! Synthetic observations projected onto the existing fleet receiver contract.

use cashpilot_contracts::desktop_version;
use cashpilot_fleet::{desktop::Container, worker::Heartbeat};
use serde::Serialize;
use serde_json::json;

use crate::{PreparationFailed, Profile};

#[derive(Debug, Serialize)]
pub struct Unit {
    pub name: String,
    pub status: String,
    #[serde(flatten)]
    pub counters: Container,
}

#[derive(Debug)]
pub enum Inventory {
    Listed(Vec<Unit>),
    /// Worker partial results or Desktop's stored first copies.
    Incomplete(Vec<Unit>),
}

#[derive(Debug, Serialize)]
pub struct Proxied {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub tunnel_container_id: String,
    pub net_rx_bytes: Option<u64>,
    pub net_tx_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Disk {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug)]
pub struct Observation {
    pub inventory: Inventory,
    pub proxied: Option<Vec<Proxied>>,
    pub proxied_listed: bool,
    pub routes_read: bool,
    pub disk: Option<Disk>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Sample {
    pub container: String,
    pub status: String,
    pub opens: Option<u64>,
    pub resets: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub window_end: u64,
    pub worker_status: String,
    pub samples: Vec<Sample>,
}

impl Observation {
    pub(crate) fn report(
        self,
        profile: &Profile,
        window: Option<&Window>,
    ) -> Result<Heartbeat, PreparationFailed> {
        let (listed, units) = match self.inventory {
            Inventory::Listed(rows) => (true, rows),
            Inventory::Incomplete(rows) => (false, rows),
        };
        let mut info = json!({
            "containers_listed": listed,
            "proxied_listed": self.proxied_listed && self.proxied.is_some(),
            "routes_read": self.routes_read,
        });
        let (name, id, desktop) = match profile {
            Profile::Worker {
                name,
                client_id,
                version,
            } => {
                info["version"] = json!(version);
                info["disk"] = json!(self.disk);
                (name, client_id, false)
            }
            Profile::Desktop {
                host, build_tag, ..
            } => {
                info["device_type"] = json!("desktop");
                info["hostname"] = json!(host);
                let version = desktop_version(build_tag);
                if !version.is_empty() {
                    info["version"] = json!(version);
                }
                (host, host, true)
            }
            Profile::Unconfigured { .. } | Profile::Refused { .. } => {
                return Err(PreparationFailed);
            }
        };

        let containers: Vec<_> = units
            .into_iter()
            .filter_map(|mut unit| {
                if desktop && !listed {
                    // Stored copies have no fresh measurements or live instance identity.
                    if unit.counters.slug.trim().is_empty() {
                        return None;
                    }
                    unit.counters.container_id.clear();
                    unit.counters.instance = 1;
                    unit.counters.cpu_percent = None;
                    unit.counters.memory_mb = None;
                    unit.counters.net_rx_bytes = None;
                    unit.counters.net_tx_bytes = None;
                }
                if desktop {
                    unit.counters = unit.counters.for_heartbeat()?;
                }
                Some(unit)
            })
            .collect();
        let proxied = self.proxied.map(|mut copies| {
            if desktop {
                copies.retain(|copy| !copy.slug.is_empty());
                for copy in &mut copies {
                    if copy.net_rx_bytes.is_none() || copy.net_tx_bytes.is_none() {
                        copy.net_rx_bytes = None;
                        copy.net_tx_bytes = None;
                    }
                    let id = &mut copy.tunnel_container_id;
                    if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                        id.truncate(12);
                    }
                }
            }
            copies
        });
        info["proxied"] = json!(proxied);
        let mut report = json!({
            "name": name, "client_id": id, "containers": containers,
            "apps": [], "system_info": info,
        });
        if let Some(window) = window {
            report["activity"] = json!({
                "v": 1, "window_end": window.window_end,
                "worker_status": window.worker_status, "samples": window.samples,
                "leftover_probes": [],
            });
        }
        let report: Heartbeat = serde_json::from_value(report).map_err(|_| PreparationFailed)?;
        report.identity().map_err(|_| PreparationFailed)?;
        Ok(report)
    }
}

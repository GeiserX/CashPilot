use std::collections::BTreeMap;

use crate::{Container, Service, Snapshot, Worker};

/// Share the 40% idle floor across all running containers on this worker.
/// A multi-core CPU observation can exceed 100%.
pub fn estimate_watts(cpu_percent: f64, host_tdp_watts: f64, container_count: usize) -> f64 {
    let tdp = host_tdp_watts.max(0.0);
    tdp * 0.4 / container_count.max(1) as f64 + tdp * 0.6 * (cpu_percent.max(0.0) / 100.0)
}

pub fn energy_cost(watts: f64, hours: f64, price_per_kwh: f64) -> f64 {
    if watts <= 0.0 || hours <= 0.0 || price_per_kwh <= 0.0 {
        return 0.0;
    }
    watts / 1000.0 * hours * price_per_kwh
}

#[derive(Clone, Copy, Default)]
pub(super) struct Draw {
    deployed: bool,
    pub running: bool,
    pub metered: bool,
    pub unmetered: bool,
    unread: bool,
    cpu_watts: Option<f64>,
}

pub(super) struct Power {
    pub watts: Option<f64>,
    pub source: Option<&'static str>,
    pub device: bool,
    pub missing_miner_cpu: bool,
}

impl Draw {
    pub fn resolve(
        self,
        snapshot: &Snapshot,
        slug: &str,
        service: Service,
        check_external: bool,
    ) -> Power {
        let external = check_external && service.external && !self.deployed;
        let device = service.draws_device_power() && (external || service.gpu);
        let mut missing_miner_cpu = false;
        let (watts, source) = if service.accrued && !external && !self.deployed {
            // Historical pool earnings can outlive the deployment.
            (None, None)
        } else if self.unmetered && !self.metered {
            (Some(0.0), None)
        } else if device {
            // One entered number cannot be split between fixed and metered copies.
            let entered = snapshot
                .setting(&format!("power_device_{slug}_watts"))
                .and_then(Snapshot::number)
                .filter(|w| !self.unmetered && *w >= 1.0);
            (entered, entered.map(|_| "entered"))
        } else if self.unread && (self.unmetered || service.miner) {
            missing_miner_cpu = service.miner;
            (None, None)
        } else if snapshot.inventory.is_none() {
            (None, None)
        } else {
            (
                Some(self.cpu_watts.unwrap_or(0.0)),
                self.cpu_watts.map(|_| "cpu_share"),
            )
        };
        Power {
            watts,
            source,
            device,
            missing_miner_cpu,
        }
    }
}

pub(super) fn worker_terms(snapshot: &Snapshot, worker: Option<&Worker>) -> (bool, Option<f64>) {
    let key = worker
        .map(|w| {
            if w.client_id.is_empty() {
                w.id.to_string()
            } else {
                w.client_id.clone()
            }
        })
        .unwrap_or_default();
    // Only the watts setting supports a legacy row-ID fallback.
    let metered = snapshot
        .setting(&format!("worker_{key}_unmetered"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| !matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or_else(|| worker.and_then(|w| w.metered).unwrap_or(true));
    let entered = worker.and_then(|w| {
        snapshot
            .setting(&format!("worker_{key}_watts"))
            .or_else(|| snapshot.setting(&format!("worker_{}_watts", w.id)))
            .and_then(Snapshot::number)
            .filter(|w| *w > 0.0)
    });
    (metered, entered)
}

pub(super) fn observe(snapshot: &Snapshot, default_tdp: f64) -> BTreeMap<&str, Draw> {
    let mut draws = BTreeMap::<&str, Draw>::new();
    let Some(inventory) = &snapshot.inventory else {
        return draws;
    };
    let workers: BTreeMap<_, _> = inventory.workers.iter().map(|w| (Some(w.id), w)).collect();
    let mut groups = BTreeMap::<_, Vec<&Container>>::new();
    for container in &inventory.containers {
        let slug = container.platform();
        if slug.is_empty() {
            continue;
        }
        let draw = draws.entry(slug).or_default();
        draw.deployed = true;
        if container.status.eq_ignore_ascii_case("running") {
            draw.running = true;
            groups
                .entry(container.worker_id)
                .or_default()
                .push(container);
        }
    }
    for (id, containers) in groups {
        let worker = workers.get(&id).copied();
        let (metered, entered) = worker_terms(snapshot, worker);
        let tdp = entered
            .or_else(|| {
                worker
                    .and_then(|w| w.host_tdp_watts)
                    .filter(|w| w.is_finite() && *w != 0.0)
            })
            .unwrap_or(default_tdp);
        let mut shares = BTreeMap::<&str, f64>::new();
        let count = containers.len();
        for container in containers {
            let slug = container.platform();
            let draw = draws.entry(slug).or_default();
            if !metered {
                draw.unmetered = true;
                continue;
            }
            draw.metered = true;
            if let Some(cpu) = container.cpu_percent {
                *shares.entry(slug).or_default() += estimate_watts(cpu, tdp, count);
            } else {
                draw.unread = true;
            }
        }
        // Only entered draw caps the sum. Scale before merging across workers.
        let total = shares.values().sum::<f64>();
        let ceiling = entered.filter(|w| total > *w);
        for (slug, watts) in shares {
            let value = ceiling.map_or(watts, |cap| watts * cap / total);
            *draws.entry(slug).or_default().cpu_watts.get_or_insert(0.0) += value;
        }
    }
    draws
}

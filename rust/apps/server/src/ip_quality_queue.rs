//! Background IP quality queueing from heartbeats, proxied exits, and proxy tests.
//!
//! Port of `app/main.py:_queue_ip_quality` (`:180-203`) and its three call sites:
//! heartbeat egress IP (`:15353-15354`), proxied exits (`:10865-10867`), and
//! proxy test (`:9915`).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use cashpilot_store_server::ServerStore;
use serde_json::Value;

use crate::ip_checks::{Checks, public_exit_ip};

/// Queue a background IP quality lookup for a single address (e.g. after proxy test).
pub(crate) fn queue_proxy_test(checks: Option<&Arc<Checks>>, exit_ip: Option<&str>) {
    let (Some(checks), Some(ip)) = (checks, exit_ip) else {
        return;
    };
    checks.queue_background(ip);
}

/// The background lookups of one heartbeat. The configuration is read once per beat, and
/// there is nothing to do for a phone or unless IP checks are switched to `online`.
pub(crate) struct HeartbeatLookups<'a> {
    checks: &'a Arc<Checks>,
    config: BTreeMap<String, String>,
}

impl<'a> HeartbeatLookups<'a> {
    pub(crate) fn new(checks: Option<&'a Arc<Checks>>, is_phone: bool) -> Option<Self> {
        let checks = checks.filter(|_| !is_phone)?;
        let config = checks.online_config()?;
        Some(Self { checks, config })
    }

    /// The worker's own egress address (`app/main.py:15353-15354`).
    pub(crate) fn queue_own_exit(&self, system_info: Option<&Value>) {
        if let Some(ip) = public_exit_ip(system_info.and_then(|info| info.get("egress_ip"))) {
            self.checks.queue_background_batch(&[ip], &self.config);
        }
    }

    /// Recorded exits of non-rotating proxies (`app/main.py:10865-10867`).
    pub(crate) fn queue_proxied_exits(
        &self,
        store: &ServerStore,
        worker_id: i64,
        proxied: &[Value],
    ) {
        if proxied.is_empty() {
            return;
        }
        let mut seen_ips: BTreeSet<String> = BTreeSet::new();
        let mut to_queue: Vec<String> = Vec::new();
        // Load recorded proxied copies on this worker and whether each proxy is rotating.
        // Proxies whose definition cannot be decrypted or parsed are skipped (never assumed non-rotating).
        let recorded_non_rotating: HashMap<(i64, String), bool> = store
            .with_connection(|conn| -> rusqlite::Result<HashMap<(i64, String), bool>> {
                let mut stmt = conn.prepare(
                    "SELECT pc.proxy_id, pc.slug, p.definition_encrypted \
                     FROM proxied_copies pc \
                     JOIN proxies p ON p.id = pc.proxy_id \
                     WHERE pc.worker_id = ?1",
                )?;
                let mut out = HashMap::new();
                let mut rows = stmt.query([worker_id])?;
                while let Some(r) = rows.next()? {
                    let pid: i64 = r.get(0)?;
                    let slug: String = r.get(1)?;
                    let def_enc: String = r.get(2)?;
                    let Some(def) = store
                        .fernet()
                        .decrypt_value(&def_enc)
                        .ok()
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    else {
                        continue;
                    };
                    let rotating = def
                        .get("rotating")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    out.insert((pid, slug), rotating);
                }
                Ok(out)
            })
            .unwrap_or_default();

        // Take at most one public exit address per recorded non-rotating copy.
        let mut seen_copies: HashSet<(i64, String)> = HashSet::new();
        for entry in proxied {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let Some(pid) = obj.get("proxy_id").and_then(Value::as_i64) else {
                continue;
            };
            let Some(slug) = obj.get("slug").and_then(Value::as_str) else {
                continue;
            };
            let copy_key = (pid, slug.to_owned());
            if recorded_non_rotating.get(&copy_key) != Some(&false) {
                continue;
            }
            if seen_copies.contains(&copy_key) {
                continue;
            }
            if let Some(ip) = public_exit_ip(obj.get("exit_ip")) {
                seen_copies.insert(copy_key);
                if seen_ips.insert(ip.clone()) {
                    to_queue.push(ip);
                }
            }
        }

        self.checks.queue_background_batch(&to_queue, &self.config);
    }
}

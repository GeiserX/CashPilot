use super::{
    Error, Result, StatusCode, bad, conflict, error, invalid, message, model::*, unsupported,
};
use serde::Deserialize;
use serde_json::{Value, json};

const ACKS: [&str; 5] = [
    "net_admin",
    "net_raw",
    "tun_device",
    "no_inbound",
    "account_risk",
];
pub(crate) fn ordered(labels: &[Label]) -> Vec<Label> {
    ACKS.iter()
        .filter_map(|&key| labels.iter().find(|l| l.0 == key).cloned())
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub worker_id: i64,
    pub slug: Label,
    #[serde(default)]
    pub acknowledged: Vec<Label>,
}

impl Service {
    fn name(&self) -> &str {
        &self.name.as_ref().unwrap_or(&self.slug).0
    }
    fn reason(&self, key: &str) -> String {
        message(key, json!({"name":self.name(),"slug":self.slug}))
    }
    fn refusal(&self, proxy: &Proxy) -> Option<String> {
        if self.prohibited {
            Some(self.reason("api.terms_forbid_proxy"))
        } else if matches!(proxy.settings.kind.as_str(), "socks5" | "http")
            && self.needs.iter().any(|l| l.0 == "no_inbound")
        {
            Some(self.reason("api.udp_needs_tailscale"))
        } else {
            None
        }
    }
    fn record(&self, wid: i64) -> Option<&Record> {
        self.records.iter().find(|r| r.worker_id == wid)
    }
    fn acknowledgements(&self) -> Result<Vec<Label>> {
        if self.needs.iter().any(|k| !ACKS.contains(&k.0.as_str())) {
            return Err(invalid("needs"));
        }
        let mut needs = ordered(&self.needs);
        if self.risk_source.is_some() && !needs.iter().any(|l| l.0 == "account_risk") {
            needs.push(Label("account_risk".into()));
        }
        Ok(needs)
    }
}

impl Observations {
    fn service(&self, slug: &Label) -> Result<&Service> {
        self.services
            .iter()
            .find(|s| s.slug == *slug)
            .ok_or_else(|| {
                Error(
                    StatusCode::NOT_FOUND,
                    json!(message("api.service_not_found", json!({"slug":slug}))),
                )
            })
    }
    fn supported(&self, wid: i64) -> Result<&Worker> {
        let w = self
            .worker(wid)
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "api.worker_not_found"))?;
        if !w.supported {
            return Err(conflict("api.worker_too_old_run_copies"));
        }
        Ok(w)
    }
}

impl Proxy {
    fn check_cap(&self, key: &str) -> Result<()> {
        if self.capped_at.is_some() {
            return Err(Error(
                StatusCode::CONFLICT,
                json!(
                    self.cap_reason()
                        .unwrap_or_else(|| message(key, Value::Null))
                ),
            ));
        }
        Ok(())
    }
}

impl Directory {
    pub fn test_observation(
        &mut self,
        pid: i64,
        worker: Option<i64>,
        obs: &Observations,
    ) -> Result<Value> {
        let row = self.get_mut(pid)?;
        let wid = match worker {
            Some(wid) => wid,
            None => {
                let mut iter = obs.workers.iter().filter(|w| w.eligible);
                let w = iter.next().ok_or_else(|| {
                    error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "api.no_workers_online_can_receive",
                    )
                })?;
                if iter.next().is_some() {
                    return Err(bad("api.worker_id_required_multiple_workers"));
                }
                w.id
            }
        };
        let w = obs.supported(wid)?;
        if row.settings.kind == "wireguard" && !row.copies.is_empty() {
            return Err(conflict("api.wireguard_test_in_use"));
        }
        let out = obs
            .outcome(pid, wid, None)
            .filter(|o| o.tested)
            .ok_or_else(unsupported)?;
        row.last_exit = out.exit.clone();
        row.last_country = out.country.clone();
        row.last_checked_at = Some(obs.today.clone());
        row.last_test = json!({"ok":true,"worker":w.name,"error":"","at":obs.today});
        Ok(json!({"exit_ip":out.exit,"country":out.country,"worker":w.name,"ms":out.ms}))
    }

    pub fn needs(
        &self,
        pid: i64,
        wid: Option<i64>,
        slug: &Label,
        obs: &Observations,
    ) -> Result<Value> {
        let row = self.get(pid)?;
        let svc = obs.service(slug)?;
        let record = wid.and_then(|w| svc.record(w));
        let refusal = svc.refusal(row).or_else(|| {
            record
                .filter(|r| r.refused)
                .map(|_| svc.reason("api.deploy_worker_first_proxied_copy"))
        });
        let mut needs = Vec::new();
        let mut volumes = Vec::new();
        let mut same = Vec::new();
        if refusal.is_none() {
            needs = svc.acknowledgements()?;
            volumes = record
                .map(|r| &r.volumes)
                .unwrap_or(&svc.volumes)
                .iter()
                .map(|v| format!("{}-p{pid}", v.0))
                .collect();
            if !row.settings.rotating
                && let Some(exit) = &row.last_exit
            {
                same = obs.sources(slug, exit, wid.map(|w| (w, pid)));
            }
        }
        Ok(
            json!({"name":svc.name(),"risk_source":svc.risk_source.as_ref().map(|l|l.0.as_str()).unwrap_or_default(),
            "refusal":refusal,"needs":needs,"volumes":volumes,"same_exit":same,"devices_per_ip":svc.devices_per_ip}),
        )
    }

    pub fn add_copy(&mut self, pid: i64, req: Request, obs: &Observations) -> Result<Value> {
        let row = self.get_mut(pid)?;
        row.check_cap("api.proxy_reached_traffic_cap")?;
        let Request {
            worker_id: wid,
            slug,
            acknowledged,
        } = req;
        let svc = obs.service(&slug)?;
        if svc.unavailable {
            return Err(Error(
                StatusCode::CONFLICT,
                json!(svc.reason("api.service_no_longer_available_deployment_2")),
            ));
        }
        if let Some(reason) = svc.refusal(row) {
            return Err(Error(StatusCode::BAD_REQUEST, json!(reason)));
        }
        let required = svc.acknowledgements()?;
        let missing: Vec<_> = required
            .iter()
            .filter(|key| !acknowledged.contains(key))
            .collect();
        if !missing.is_empty() {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                json!({"error":"acknowledge_reduced_isolation","needs":missing,
                "message":svc.reason("api.lowers_isolation_tick_each")}),
            ));
        }
        obs.supported(wid)?;
        let record = svc.record(wid).ok_or_else(|| {
            Error(
                StatusCode::CONFLICT,
                json!(svc.reason("api.deploy_worker_first_proxied_copy")),
            )
        })?;
        if record.routed_via == Some(pid) {
            return Err(Error(
                StatusCode::CONFLICT,
                json!(svc.reason("api.already_runs_through_proxy_worker")),
            ));
        }
        if record.refused {
            return Err(Error(
                StatusCode::BAD_REQUEST,
                json!(svc.reason("api.deploy_worker_first_proxied_copy")),
            ));
        }
        if svc.step_up_required {
            return Err(Error(
                StatusCode::FORBIDDEN,
                json!({"error":"step_up_required","message":svc.reason("api.running_another_image_identity")}),
            ));
        }
        if row.settings.kind == "wireguard" && row.copies.keys().any(|(other, _)| *other != wid) {
            return Err(Error(
                StatusCode::CONFLICT,
                json!(message(
                    "api.wireguard_one_tunnel",
                    json!({"name":svc.name(),"proxy":row.settings.name})
                )),
            ));
        }
        let out = obs
            .outcome(pid, wid, Some(&slug))
            .filter(|o| o.deployed)
            .ok_or_else(unsupported)?;
        let mut result = json!({"status":"deployed","exit_ip":out.exit,"country":out.country});
        if let Some(exit) = &out.exit {
            let others: Vec<_> = obs
                .sources(&slug, exit, Some((wid, pid)))
                .into_iter()
                .map(|s| {
                    let name = s["worker_name"].as_str().unwrap_or_default();
                    match s["proxy_id"].as_i64() {
                        Some(id) => format!("{name} (through proxy {id})"),
                        None => format!("{name} (its own connection)"),
                    }
                })
                .collect();
            if !others.is_empty() {
                let note = if svc.devices_per_ip == Some(1) {
                    "Its provider allows one device per IP, so this copy earns nothing there."
                } else {
                    "Copies on one IP share its bandwidth, and the provider may limit devices per IP."
                };
                result["warning"] = json!(format!(
                    "{} already leaves from {} on {}. {note}",
                    svc.name(),
                    exit.0,
                    others.join(", ")
                ));
            }
        }
        row.copies.insert(
            (wid, slug.clone()),
            CopyState {
                worker_id: wid,
                slug,
                acknowledged: required,
                removing: false,
                stopped_by_cap: false,
            },
        );
        Ok(result)
    }

    pub fn command(
        &mut self,
        pid: i64,
        wid: i64,
        slug: Label,
        action: &str,
        obs: &Observations,
    ) -> Result<Value> {
        if !matches!(action, "start" | "stop") {
            return Err(bad("api.command_start_stop"));
        }
        let row = self.get_mut(pid)?;
        if action == "start" {
            row.check_cap("api.proxy_reached_cap")?;
        }
        obs.supported(wid)?;
        let out = obs.outcome(pid, wid, Some(&slug)).ok_or_else(unsupported)?;
        let status = match action {
            "start" if out.started => "started",
            "stop" if out.stopped => "stopped",
            _ => return Err(unsupported()),
        };
        let copy = row.copies.get_mut(&(wid, slug)).ok_or_else(unsupported)?;
        copy.stopped_by_cap = false;
        Ok(json!({"status":status}))
    }

    pub fn remove_copy(
        &mut self,
        pid: i64,
        wid: i64,
        slug: Label,
        obs: &Observations,
    ) -> Result<Value> {
        let row = self.get_mut(pid)?;
        let key = (wid, slug);
        if obs.worker(wid).is_none() {
            row.copies.remove(&key);
            return Ok(
                json!({"status":"removed","containers":[],"note":message("api.worker_no_longer_exists_only",Value::Null)}),
            );
        }
        let out = obs
            .outcome(pid, wid, Some(&key.1))
            .ok_or_else(unsupported)?;
        if out.pending && !out.removed {
            if let Some(copy) = row.copies.get_mut(&key) {
                copy.removing = true;
            }
            Ok(
                json!({"status":"removing","note":message("api.worker_has_not_confirmed_yet",Value::Null)}),
            )
        } else if out.removed && !out.pending {
            row.copies.remove(&key);
            Ok(json!({"status":"removed","containers":[]}))
        } else {
            Err(unsupported())
        }
    }
}

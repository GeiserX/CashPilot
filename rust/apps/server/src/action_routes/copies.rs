//! A proxy copy has its own device identifiers, volumes and approval. It is
//! never the routed original even though both use the worker's proxied API.
use super::*;
use crate::worker_proxy::{try_worker, try_workers};
use crate::worker_routes::{Field, collect_422, integer, model, query_id};
use routed::{Proxy, proxy};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
mod identity;
pub(super) mod spec;
pub(super) use identity::change;
type Reply = Result<Json<Value>, ApiError>;

struct Target<'a> {
    state: &'a ActionState,
    slug: &'a str,
    wid: i64,
    lang: &'a str,
    svc: &'a Value,
}
struct CopyRow {
    pid: i64,
    acks: Value,
    removing: bool,
    stopped: bool,
    pending: bool,
}
fn service(store: &ServerStore, slug: &str, lang: &str) -> Result<Value, ApiError> {
    if let Some(service) = load_catalog().get(slug) {
        return Ok(service.data().clone());
    }
    deployment::try_custom(store, slug, true, true)?.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            tr(lang, "api.service_not_found", json!({"slug":slug})),
        )
    })
}
impl Target<'_> {
    fn name(&self) -> &str {
        self.svc["name"].as_str().unwrap_or(self.slug)
    }
    fn error(&self, code: StatusCode, key: &str) -> ApiError {
        ApiError::new(
            code,
            tr(self.lang, key, json!({"name":self.name(),"slug":self.slug})),
        )
    }
    fn conflict(&self, key: &str) -> ApiError {
        self.error(StatusCode::CONFLICT, key)
    }
    fn store(&self) -> &ServerStore {
        &self.state.store
    }
    fn record_on(&self, c: &rusqlite::Connection) -> rusqlite::Result<Option<Value>> {
        let enc = c
            .query_row(
                "SELECT spec_encrypted FROM deployment_specs WHERE slug=? AND worker_id=?",
                params![self.slug, self.wid],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?;
        let raw = match enc {
            Some(v) => v,
            None => {
                let legacy=c.query_row("SELECT d.spec_encrypted,d.container_id,w.containers FROM deployments d JOIN workers w ON w.id=? WHERE d.slug=?",params![self.wid,self.slug],|r|Ok((r.get::<_,Option<String>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?))).optional()?;
                legacy.and_then(|(enc, cid, inventory)| {
                    let cid = cid?;
                    let list: Value = serde_json::from_str(&inventory?).ok()?;
                    rows(&list)
                        .iter()
                        .any(|e| {
                            e["slug"] == self.slug
                                && text(&e["container_id"]).len() >= 12
                                && cid.starts_with(text(&e["container_id"]))
                        })
                        .then_some(enc)
                        .flatten()
                })
            }
        };
        Ok(raw
            .and_then(|s| self.store().fernet().decrypt_value(&s).ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object))
    }
    fn record(&self) -> Result<Option<Value>, ApiError> {
        self.store()
            .with_connection(|c| self.record_on(c))
            .map_err(internal)
    }
    fn copies(&self, record: &Value, pending: bool) -> Result<Vec<CopyRow>, ApiError> {
        self.store().with_connection(|c|->rusqlite::Result<_>{
            let mut s=c.prepare("SELECT proxy_id,acknowledged,removing_since,stopped_by_cap,rename_pending FROM proxied_copies WHERE worker_id=? AND slug=? ORDER BY proxy_id")?;
            let list=s.query_map(params![self.wid,self.slug],|r|{
                let acks=r.get::<_,Option<String>>(1)?.and_then(|s|serde_json::from_str::<Value>(&s).ok()).filter(Value::is_array).unwrap_or_else(||json!([]));
                Ok(CopyRow{pid:r.get(0)?,acks,removing:r.get::<_,Option<String>>(2)?.is_some_and(|s|!s.is_empty()),stopped:r.get(3)?,pending:r.get(4)?})
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(list.into_iter().filter(|r|Some(r.pid)!=route_of_spec(record) && (!pending || r.pending)).collect())
        }).map_err(internal)
    }
    fn settle(&self, pid: i64, record: &Value, earner: &Value) -> Result<(), ApiError> {
        self.store().with_connection_mut(|c|->rusqlite::Result<()>{
            let tx=c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(latest)=self.record_on(&tx)?{
                tx.execute("UPDATE proxied_copies SET rename_pending=?,runs_alone=max(coalesce(runs_alone,0),?) WHERE proxy_id=? AND worker_id=? AND slug=?",params![latest!=*record,spec::alone(record),pid,self.wid,self.slug])?;
            }
            tx.commit()
        }).map_err(internal)?;
        if Hold::copy(
            self.store(),
            self.slug,
            self.wid,
            format!("p{pid}"),
            self.svc,
            &earner["env"],
        )
        .is_err()
        {
            eprintln!(
                "Could not record device ids of {} through proxy {pid}",
                self.slug
            );
        }
        Ok(())
    }
    fn wireguard(&self, p: &Proxy, record: &Value) -> Result<(), ApiError> {
        if p.definition["kind"] != "wireguard" {
            return Ok(());
        }
        let _test = routed::test_tunnel(p.id, self.lang)?;
        let conflict=self.store().with_connection(|c|c.query_row("SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=? AND (worker_id!=? OR (slug!=? AND (runs_alone OR ?))))",params![p.id,self.wid,self.slug,spec::alone(record)],|r|r.get::<_,bool>(0))).map_err(internal)?;
        if conflict {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                tr(
                    self.lang,
                    "api.wireguard_one_tunnel",
                    json!({"name":self.name(),"proxy":p.definition["name"].as_str().map(str::to_owned).unwrap_or_else(||format!("#{}",p.id))}),
                ),
            ));
        }
        Ok(())
    }
    fn cap(&self, p: &Proxy) -> ApiError {
        p.state["cap_reason"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map_or_else(
                || self.conflict("api.proxy_reached_traffic_cap"),
                |why| ApiError::new(StatusCode::CONFLICT, why),
            )
    }
    async fn confirm(&self, record: &Value, pending: bool) -> Result<(), ApiError> {
        let mut keys = vec![];
        if !pending {
            if let Some(id) = route_of_spec(record) {
                keys.push((1, Some(id)))
            } else {
                let n = validate_instance(record["instances"].as_i64().unwrap_or(1), self.lang)?;
                keys.extend((1..=n).map(|i| (i, None)))
            }
        }
        keys.extend(
            self.copies(record, pending)?
                .into_iter()
                .filter(|r| !r.removing && !r.stopped)
                .map(|r| (1, Some(r.pid))),
        );
        let mut targets = vec![];
        let mut old = false;
        for (n, pid) in keys {
            let (current, checked) =
                probe_target(self.state, self.wid, self.slug, n, pid, self.lang).await?;
            old |= !checked;
            targets.push((
                pid.map_or_else(|| n.to_string(), |p| format!("p{p}")),
                current,
            ));
        }
        if targets.iter().any(|(_, v)| v != "none") {
            return Err(self.question(targets, old));
        }
        Ok(())
    }
    fn question(&self, targets: Vec<(String, String)>, old: bool) -> ApiError {
        let w = match try_worker(self.store(), self.wid) {
            Ok(w) => w,
            Err(e) => return e,
        };
        let name = w
            .as_ref()
            .map(|w| w.name.clone())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                tr(
                    self.lang,
                    "api.confirm_targets.worker",
                    json!({"id":self.wid}),
                )
            });
        let mut message = tr(
            self.lang,
            "api.confirm_targets.question",
            json!({"slug":self.slug,"name":name}),
        );
        let mut lines = vec![];
        let mut expected = json!({});
        for (key, id) in targets {
            if id != "none" {
                lines.push(tr(
                    self.lang,
                    if key.starts_with('p') {
                        "api.confirm_targets.proxied"
                    } else {
                        "api.confirm_targets.instance"
                    },
                    json!({"key":key,"id":id.chars().take(12).collect::<String>()}),
                ));
            }
            expected[key] = json!(id);
        }
        message.push_str(&format!("\n\n{}", lines.join("\n")));
        if old {
            for key in [
                "api.confirm_targets.old",
                if w.is_some_and(|w| w.is_desktop()) {
                    "api.confirm_targets.update_desktop"
                } else {
                    "api.confirm_targets.update_worker"
                },
            ] {
                message.push_str(&format!("\n\n{}", tr(self.lang, key, Value::Null)));
            }
        }
        ApiError::new(
            StatusCode::CONFLICT,
            json!({"error":"confirm_deploy_targets","message":message,"expected_containers":expected}),
        )
    }
    async fn send(
        &self,
        p: &Proxy,
        earner: &Value,
        expected: &str,
        acks: &Value,
        refresh: bool,
        approve: bool,
    ) -> Result<Value, ApiError> {
        self.runtime()?;
        let mut body = json!({"earner":earner,"proxy":p.spec()});
        if refresh {
            body["only_if_running"] = json!(true)
        }
        if !rows(acks).is_empty() {
            body["acknowledged"] = acks.clone()
        }
        send_worker_deploy_locked(
            self.state,
            self.wid,
            self.slug,
            &body,
            expected,
            self.lang,
            Some(p),
            approve,
        )
        .await
    }
    async fn rebuild(
        &self,
        row: &CopyRow,
        record: &Value,
        expected: &Value,
        approve: bool,
    ) -> Result<(), ApiError> {
        let pid = row.pid;
        let lang = self.lang;
        let err = |why: String| ApiError::new(StatusCode::CONFLICT, why);
        if let Some(why) = route_refusal(self.svc, false, lang) {
            return Err(err(why));
        }
        let missing: Vec<_> = route_acknowledgements(self.svc)
            .into_iter()
            .filter(|a| !rows(&row.acks).iter().any(|v| v == a))
            .collect();
        if !missing.is_empty() {
            return Err(err(format!(
                "it now needs an acknowledgement it does not have ({}); add it again",
                missing.join(", ")
            )));
        }
        let w = try_worker(self.store(), self.wid)?;
        let features = w.as_ref().map(WorkerRecord::features).unwrap_or_default();
        if !features.iter().any(|f| f == "proxied_if_running") {
            return Err(self.conflict("api.worker_too_old_rebuild_without"));
        }
        let _deploy_lock =
            crate::deployment_forget::acquire_deploy_lock_waiting(self.slug, Some(self.wid))
                .await
                .map_err(|_| internal("deploy lock poisoned"))?;
        let _copy_lock = super::routed::copy_lock(pid, self.wid, self.slug).await;
        let p = proxy(self.store(), pid, lang)?;
        if p.definition["kind"] == "wireguard" && !features.iter().any(|f| f == "proxy_wireguard") {
            return Err(self.conflict("api.worker_too_old_wireguard"));
        }
        let earner = self.earner(record, pid, w.as_ref())?;
        if self.record()?.as_ref().and_then(route_of_spec) == Some(pid) {
            return Ok(());
        }
        let current = self
            .copies(record, false)?
            .into_iter()
            .find(|r| r.pid == pid && !r.removing)
            .ok_or_else(|| self.conflict("api.removed_meanwhile"))?;
        if current.stopped || !text(&p.state["capped_at"]).is_empty() {
            return Err(self.conflict("api.proxy_reached_traffic_cap_2"));
        }
        for (key, value) in deployment::identifiers(self.svc, &earner["env"], true) {
            let names = self.others(&key, &value)?;
            if !names.is_empty() {
                return Err(err(tr(
                    lang,
                    "api.new_device_id_already_runs",
                    json!({"value":names.join(", ")}),
                )));
            }
        }
        let approved = expected[format!("p{pid}")].as_str().unwrap_or("none");
        if approved == "none" {
            return Err(self.conflict("api.current_container_needs_replacement_approval"));
        }
        self.wireguard(&p, record)?;
        self.send(&p, &earner, approved, &row.acks, true, approve)
            .await?;
        self.settle(pid, record, &earner)?;
        self.link(&earner["env"], true).await;
        Ok(())
    }
    async fn refresh(
        &self,
        record: &Value,
        pending: bool,
        expected: &Value,
        approve: bool,
    ) -> Vec<String> {
        let lookup = || -> Result<_, ApiError> {
            let copies = self.copies(record, pending)?;
            if !pending {
                for row in &copies {
                    self.store().with_connection(|c|c.execute("UPDATE proxied_copies SET rename_pending=1 WHERE proxy_id=? AND worker_id=? AND slug=?",params![row.pid,self.wid,self.slug])).map_err(internal)?;
                }
            }
            let worker = try_workers(self.store())
                .map_err(internal)?
                .into_iter()
                .find(|w| w.id == self.wid);
            Ok((copies, worker))
        };
        let Ok((copies, worker)) = lookup() else {
            return vec!["proxied copies on this box: could not be looked up, so some may keep their old device name or id".into()];
        };
        let entries = worker
            .as_ref()
            .filter(|w| {
                w.status == "online"
                    && !w.is_android()
                    && w.system_info["docker_available"] == true
                    && w.system_info["proxied_listed"] != false
                    && w.features().iter().any(|f| f == "proxy_tunnel")
            })
            .map(|w| rows(&w.system_info["proxied"]))
            .unwrap_or_default();
        let mut notes = vec![];
        for row in copies {
            let label = format!("proxied copy p{}", row.pid);
            let entry = entries
                .iter()
                .find(|e| e["proxy_id"] == row.pid && e["slug"] == self.slug)
                .unwrap_or(&Value::Null);
            let held = entry["held"].as_bool();
            if row.removing
                || row.stopped
                || held == Some(true)
                || (held == Some(false)
                    && !matches!(entry["status"].as_str(), Some("running" | "restarting")))
            {
                notes.push(format!("{label}: stopped, so it keeps its old device name or id; add it again to change it"));
            } else if held.is_none() {
                notes.push(format!("{label}: its box did not report it, so it keeps its old device name or id; add it again"));
            } else if let Err(e) = self.rebuild(&row, record, expected, approve).await {
                let why = e
                    .detail
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| e.detail.to_string());
                notes.push(format!("{label}: keeps its old device name or id ({why})"));
            }
        }
        notes
    }
}
pub(super) fn rebuild_target_keys(
    store: &ServerStore,
    wid: i64,
    slug: &str,
    route: Option<i64>,
) -> Result<Vec<String>, ApiError> {
    store
        .with_connection(|c| -> rusqlite::Result<Vec<String>> {
            let mut s = c.prepare(
                "SELECT proxy_id, removing_since, stopped_by_cap FROM proxied_copies \
                 WHERE worker_id=? AND slug=? ORDER BY proxy_id",
            )?;
            let rows = s
                .query_map(params![wid, slug], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?
                            .is_some_and(|v| !v.is_empty()),
                        r.get::<_, bool>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter(|(pid, removing, stopped)| Some(*pid) != route && !*removing && !*stopped)
                .map(|(pid, _, _)| format!("p{pid}"))
                .collect())
        })
        .map_err(internal)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn refresh_proxied_copies(
    state: &ActionState,
    slug: &str,
    wid: i64,
    lang: &str,
    svc: &Value,
    record: &Value,
    expected: &Value,
    approve: bool,
) -> Vec<String> {
    Target {
        state,
        slug,
        wid,
        lang,
        svc,
    }
    .refresh(record, false, expected, approve)
    .await
}

pub(super) async fn rename(
    ip: Extension<ClientIp>,
    state: State<ActionState>,
    slug: Path<String>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    actor: Extension<Principal>,
    bytes: Bytes,
) -> Reply {
    crate::detached::spawn(rename_inner(ip, state, slug, headers, uri, actor, bytes))
        .await
        .unwrap_or_else(|_| Err(internal("task panicked")))
}

async fn rename_inner(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Extension(actor): Extension<Principal>,
    bytes: Bytes,
) -> Reply {
    let lang = resolve_locale(&headers);
    crate::worker_proxy::validate_slug(&slug, lang)?;
    let mut errs = Vec::new();
    let wid_opt = collect_422(query_id(&uri), &mut errs)?;
    let body = collect_422(
        model(&headers, &bytes, false, crate::worker_routes::DEPLOY_FIELDS),
        &mut errs,
    )?;
    if !errs.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(errs),
        ));
    }
    let body = body.expect("validated body");
    let wid = crate::worker_proxy::resolve_worker_id_for(
        &state.store,
        wid_opt.expect("validated worker_id"),
        lang,
    )?;
    let svc = service(&state.store, &slug, lang)?;
    let _claim = state.claim(&slug).await;
    let t = Target {
        state: &state,
        slug: &slug,
        wid,
        lang,
        svc: &svc,
    };
    let record = t
        .record()?
        .filter(|r| r != &json!({}))
        .ok_or_else(|| t.conflict("api.not_deployed_worker"))?;
    if body["replace_existing"] == true && body["expected_containers"].is_null() {
        t.confirm(&record, true).await?
    }
    let approve = deployment::Confirmation {
        state: &state,
        actor: Some(&actor),
        slug: &slug,
        svc: &svc,
        password: text(&body["step_up_password"]),
        ip: &ip,
        lang,
    }
    .check(text(&record["custom_image"]), false)
    .await?;
    let notes = t
        .refresh(&record, true, &body["expected_containers"], approve)
        .await;
    Ok(Json(
        json!({"status":"renamed","kept_from_previous_deployment":notes}),
    ))
}

pub(super) async fn add(
    ip: Extension<ClientIp>,
    state: State<ActionState>,
    raw: Path<String>,
    headers: HeaderMap,
    actor: Extension<Principal>,
    bytes: Bytes,
) -> Reply {
    crate::detached::spawn(add_inner(ip, state, raw, headers, actor, bytes))
        .await
        .unwrap_or_else(|_| Err(internal("task panicked")))
}

async fn add_inner(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    Extension(actor): Extension<Principal>,
    bytes: Bytes,
) -> Reply {
    let mut errs = Vec::new();
    let pid = collect_422(integer(&raw, "path", "proxy_id"), &mut errs)?;
    let body = collect_422(
        model(
            &headers,
            &bytes,
            true,
            &[
                Field::RequiredInteger("worker_id"),
                Field::RequiredString("slug"),
                Field::StringMap("expected_containers"),
                Field::Strings("acknowledged"),
                Field::String("step_up_password"),
            ],
        ),
        &mut errs,
    )?;
    if !errs.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(errs),
        ));
    }
    let pid = pid.expect("validated proxy_id");
    let body = body.expect("validated body");
    let lang = resolve_locale(&headers);
    let wid = body["worker_id"].as_i64().unwrap();
    let slug = text(&body["slug"]);
    let _claim = state.claim(slug).await;
    let store = &state.store;
    let p = proxy(store, pid, lang)?;
    if !text(&p.state["capped_at"]).is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            p.state["cap_reason"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| tr(lang, "api.proxy_reached_traffic_cap", Value::Null)),
        ));
    }
    let svc = service(store, slug, lang)?;
    let t = Target {
        state: &state,
        wid,
        slug,
        svc: &svc,
        lang,
    };
    if is_undeployable(svc["status"].as_str()) {
        return Err(t.conflict("api.service_no_longer_available_deployment_2"));
    }
    let w = try_workers(store)
        .map_err(internal)?
        .into_iter()
        .find(|w| w.id == wid);
    let features = w.as_ref().map(WorkerRecord::features).unwrap_or_default();
    let has = |name: &str| features.iter().any(|s| s == name);
    if w.as_ref().is_some_and(WorkerRecord::is_desktop)
        && rows(&svc["docker"]["env"])
            .iter()
            .any(|f| f["seed_file"].is_object())
    {
        return Err(t.conflict("api.runs_only_machine_holds_wallet"));
    }
    if let Some(why) = route_refusal(&svc, false, lang) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, why));
    }
    if route_udp(&svc["docker"]) && matches!(p.definition["kind"].as_str(), Some("socks5" | "http"))
    {
        return Err(t.error(StatusCode::BAD_REQUEST, "api.udp_needs_tailscale"));
    }
    let needs = route_acknowledgements(&svc);
    let missing: Vec<_> = needs
        .iter()
        .filter(|k| !rows(&body["acknowledged"]).iter().any(|v| v == k.as_str()))
        .collect();
    if !missing.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            json!({"error":"acknowledge_reduced_isolation","needs":missing,"message":tr(lang,"api.lowers_isolation_tick_each",json!({"name":t.name()}))}),
        ));
    }
    if !has("proxy_tunnel") {
        return Err(t.conflict("api.worker_too_old_run_copies"));
    }
    if p.definition["kind"] == "wireguard" && !has("proxy_wireguard") {
        return Err(t.conflict("api.worker_too_old_wireguard"));
    }
    if (!rows(&svc["docker"]["volumes"]).is_empty() || needs.iter().any(|n| n != "account_risk"))
        && !has("proxied_isolation")
    {
        return Err(t.conflict("api.worker_too_old_isolation"));
    }
    let record = t
        .record()?
        .filter(|r| r != &json!({}))
        .ok_or_else(|| t.conflict("api.deploy_worker_first_proxied_copy"))?;
    t.wireguard(&p, &record)?;
    if route_of_spec(&record) == Some(pid) {
        return Err(t.conflict("api.already_runs_through_proxy_worker"));
    }
    let earner = t.earner(&record, pid, w.as_ref())?;
    let approve = deployment::Confirmation {
        state: &state,
        actor: Some(&actor),
        slug,
        svc: &svc,
        password: text(&body["step_up_password"]),
        ip: &ip,
        lang,
    }
    .check(text(&record["custom_image"]), false)
    .await?;
    let acks = json!(needs);
    // Reserve the copy under the proxy lock, then release it immediately before waiting
    // on the deploy and per-copy locks (matching `app/main.py:10587-10610`) so edits to
    // the proxy never stall behind an unrelated deploy or slow worker call.
    let (existed, prior_removing_since, prior_stopped_by_cap) = {
        let _lock = state.proxies.lock(pid).await;
        let p = proxy(store, pid, lang)?;
        if !text(&p.state["capped_at"]).is_empty() {
            return Err(t.cap(&p));
        }
        t.wireguard(&p, &record)?;
        store
            .with_connection_mut(|c| -> rusqlite::Result<(bool, Option<String>, bool)> {
                use rusqlite::OptionalExtension as _;
                let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let prior: Option<(Option<String>, bool)> = tx
                    .query_row(
                        "SELECT removing_since, stopped_by_cap FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=?",
                        params![pid, wid, slug],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let existed = prior.is_some();
                let (prior_removing, prior_stopped) = match prior {
                    Some((rem, stopped)) => (rem.filter(|s| !s.is_empty()), stopped),
                    None => (None, false),
                };
                tx.execute(
                    "INSERT INTO proxied_copies(proxy_id,worker_id,slug,acknowledged,runs_alone) VALUES(?,?,?,?,?) ON CONFLICT(proxy_id,worker_id,slug) DO UPDATE SET stopped_by_cap=0,removing_since=NULL,acknowledged=excluded.acknowledged,runs_alone=excluded.runs_alone",
                    params![pid, wid, slug, acks.to_string(), spec::alone(&record)],
                )?;
                tx.commit()?;
                Ok((existed, prior_removing, prior_stopped))
            })
            .map_err(internal)?
    };
    let _deploy_lock = crate::deployment_forget::acquire_deploy_lock_waiting(slug, Some(wid))
        .await
        .map_err(|_| internal("deploy lock poisoned"))?;
    let _copy_lock = super::routed::copy_lock(pid, wid, slug).await;
    let removal_confirmed = super::routed::take_removal_confirmed(pid, wid, slug);
    let undo = || -> Result<(), ApiError> {
        if removal_confirmed {
            super::routed::finish_confirmed_copy_removal(store, pid, wid, slug)
                .map_err(internal)?;
        } else if !existed {
            store
                .with_connection(|c| {
                    c.execute(
                        "DELETE FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=?",
                        params![pid, wid, slug],
                    )
                })
                .map_err(internal)?;
        } else if let Some(ts) = prior_removing_since.as_deref() {
            store
                .with_connection(|c| {
                    c.execute(
                        "UPDATE proxied_copies SET removing_since=?, stopped_by_cap=max(stopped_by_cap,?) WHERE proxy_id=? AND worker_id=? AND slug=?",
                        params![ts, prior_stopped_by_cap, pid, wid, slug],
                    )
                })
                .map_err(internal)?;
        }
        Ok(())
    };
    let current = t
        .copies(&record, false)?
        .into_iter()
        .find(|r| r.pid == pid && !r.removing)
        .ok_or_else(|| t.conflict("api.copy_removed_meanwhile_add_again"))?;
    let p = proxy(store, pid, lang)?;
    if t.record()?.as_ref().and_then(route_of_spec) == Some(pid) {
        return Err(t.conflict("api.already_runs_through_proxy_worker"));
    }
    if current.stopped || !text(&p.state["capped_at"]).is_empty() {
        undo()?;
        return Err(t.cap(&p));
    }
    let key = format!("p{pid}");
    let expected = body["expected_containers"][&key].as_str().unwrap_or("none");
    let result = match t.send(&p, &earner, expected, &acks, false, approve).await {
        Ok(v) => v,
        Err(e) => {
            if !e.outcome_unknown {
                undo()?
            }
            if body["expected_containers"].is_null()
                && e.error_code() == Some("deploy_target_changed")
                && let Some(id) = e.detail["current_container"]
                    .as_str()
                    .filter(|v| !v.is_empty() && *v != "none")
            {
                return Err(t.question(vec![(key, id.into())], false));
            }
            return Err(e);
        }
    };
    t.settle(pid, &record, &earner)?;
    let mut response = t.response(pid, &result)?;
    let session = actor.method == AuthMethod::Session && actor.uid > 0;
    add_device_step(
        t.state,
        t.slug,
        t.svc,
        &earner["env"],
        session,
        &mut response,
    )
    .await;
    Ok(Json(response))
}
/// Every deploy answer ends here: what the owner must still do for the device, and whether
/// the service is in use, which decides if the account link shows.
pub(super) async fn add_device_step(
    state: &ActionState,
    slug: &str,
    svc: &Value,
    env: &Value,
    session: bool,
    response: &mut Value,
) {
    if let Some(step) = spec::device_step(&state.store, slug, svc, env, session).await {
        response["device_link"] = step;
    }
    crate::eligibility::stamp_in_use(
        &state.store,
        &state.rates.snapshot(),
        load_catalog(),
        slug,
        response,
    );
}
pub(super) fn record(
    state: &ActionState,
    wid: i64,
    slug: &str,
    svc: &Value,
) -> Result<Option<Value>, ApiError> {
    Target {
        state,
        slug,
        wid,
        svc,
        lang: "en",
    }
    .record()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_store_server::OpenOptions;

    #[tokio::test]
    async fn copy_add_waits_for_proxy_lock_before_reserving_row() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        let (wid, pid) = (201i64, 201i64);
        let def_enc = store
            .fernet()
            .encrypt_value(
                &json!({
                    "name": "Lock Test Proxy",
                    "kind": "socks5",
                    "host": "198.51.100.10",
                    "port": 1080,
                    "username": "",
                    "password": "",
                    "auth_key": "",
                    "wg_config": "",
                    "exit_node": "",
                    "login_server": "",
                    "rotating": false,
                    "cap_gb": null,
                    "cap_threshold_pct": 90,
                    "reset_day": null
                })
                .to_string(),
            )
            .unwrap();
        let spec_enc = store
            .fernet()
            .encrypt_value(
                &json!({
                    "image": "honeygain/honeygain",
                    "env": {"HONEYGAIN_EMAIL": "fixture@example.com"},
                    "instances": 1
                })
                .to_string(),
            )
            .unwrap();
        let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        sock.connect("192.0.2.1:9").unwrap();
        let local_ip = sock.local_addr().unwrap().ip();
        let listener = tokio::net::TcpListener::bind((local_ip, 0)).await.unwrap();
        let worker_addr = listener.local_addr().unwrap();
        let worker_router = axum::Router::new().fallback(|m: axum::http::Method| async move {
            if m == axum::http::Method::GET {
                Json(json!({"proxied_only": false, "expected_container": "none"}))
            } else {
                Json(json!({"status": "ok", "container_id": "d".repeat(64), "containers": ["earner"]}))
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, worker_router).await;
        });

        let key_enc = store.fernet().encrypt_value("fixture-worker-key").unwrap();
        store
            .with_connection(|c| -> rusqlite::Result<()> {
                c.execute(
                    "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info, api_key_enc, key_confirmed)
                     VALUES (?1, 'box-lock', ?2, 'cid-box-lock', 'online', datetime('now'), ?3, ?4, 1)",
                    params![
                        wid,
                        format!("http://{worker_addr}"),
                        json!({
                            "docker_available": true,
                            "containers_listed": true,
                            "proxied_listed": true,
                            "features": ["proxy_tunnel", "proxied_isolation", "proxied_if_running"],
                            "proxied": []
                        })
                        .to_string(),
                        key_enc,
                    ],
                )?;
                c.execute(
                    "INSERT INTO proxies (id, definition_encrypted, state) VALUES (?1, ?2, '{}')",
                    params![pid, def_enc],
                )?;
                c.execute(
                    "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('honeygain', ?1, ?2)",
                    params![wid, spec_enc],
                )?;
                Ok(())
            })
            .unwrap();

        let auth = Arc::new(
            AuthState::new(
                store.clone(),
                cashpilot_config::secrets::Secret::new("fixture-secret-key"),
                cashpilot_server_auth::BearerKeys::default(),
                0.0,
                cashpilot_server_auth::SecureCookiePolicy::Never,
                false,
            )
            .unwrap(),
        );
        let state = ActionState::new(auth, None);
        let proxy_guard = state.proxies.lock(pid).await;

        let state_task = state.clone();
        let actor = Principal {
            uid: 1,
            username: "owner".into(),
            role: cashpilot_server_auth::Role::Owner,
            method: AuthMethod::Session,
        };
        let body = json!({
            "worker_id": wid,
            "slug": "honeygain",
            "acknowledged": ["account_risk", "reduced_isolation"]
        })
        .to_string();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        );
        let add_task = tokio::spawn(async move {
            add_inner(
                Extension(ClientIp("127.0.0.1".into())),
                State(state_task),
                Path(pid.to_string()),
                headers,
                Extension(actor),
                Bytes::from(body),
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(120)).await;
        let count_while_locked: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id = ?1",
                    [pid],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            count_while_locked, 0,
            "copy add must wait for proxy lock before reserving proxied_copies"
        );

        drop(proxy_guard);
        let res = tokio::time::timeout(Duration::from_secs(5), add_task)
            .await
            .expect("copy add must finish after proxy lock is released")
            .unwrap();
        assert!(
            res.is_ok(),
            "copy add must succeed after lock release: {res:?}"
        );
        let count_after: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id = ?1",
                    [pid],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            count_after, 1,
            "copy add must save its proxied_copies row once proxy lock is released"
        );
    }
}

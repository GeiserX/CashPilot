//! Deploy and remove a service whose only container is a proxy copy.
use super::deployment::{Hold, internal, rows, text};
use super::*;
use rusqlite::params;

pub(crate) struct Proxy {
    pub id: i64,
    pub definition: Value,
    pub state: Value,
}
pub(crate) fn proxy(store: &ServerStore, id: i64, lang: &str) -> Result<Proxy, ApiError> {
    use rusqlite::OptionalExtension;
    let row = store
        .with_connection(|c| {
            c.query_row(
                "SELECT definition_encrypted,state FROM proxies WHERE id=?",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        })
        .map_err(internal)?;
    let missing = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            tr(lang, "api.no_such_proxy", Value::Null),
        )
    };
    let (enc, raw) = row.ok_or_else(missing)?;
    let definition = store
        .fernet()
        .decrypt_value(&enc)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .ok_or_else(missing)?;
    let state = serde_json::from_str::<Value>(&raw)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    Ok(Proxy {
        id,
        definition,
        state,
    })
}
impl Proxy {
    pub(crate) fn spec(&self) -> Value {
        let d = &self.definition;
        let secret = |k: &str| d[k].as_str().filter(|s| !s.is_empty());
        json!({"kind":d["kind"],"host":text(&d["host"]),"port":d["port"].as_i64().unwrap_or_default(),
            "username":secret("username"),"password":secret("password"),"auth_key":secret("auth_key"),
            "exit_node":text(&d["exit_node"]),"login_server":text(&d["login_server"]),"wg_config":secret("wg_config")})
    }
    pub(crate) fn check_cap(&self, lang: &str) -> Result<(), ApiError> {
        if !text(&self.state["capped_at"]).is_empty() {
            let reason = text(&self.state["cap_reason"]);
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                if reason.is_empty() {
                    tr(lang, "api.proxy_reached_cap", Value::Null)
                } else {
                    reason.into()
                },
            ));
        }
        Ok(())
    }
    pub(crate) fn mask(&self, mut err: ApiError) -> ApiError {
        if !err.worker_text
            || matches!(
                err.error_code(),
                Some(
                    "deploy_target_changed"
                        | "confirm_proxy_start_targets"
                        | "proxied_copy_stopped"
                )
            )
        {
            return err;
        }
        let mut secrets: Vec<_> = ["username", "password", "auth_key", "wg_config"]
            .iter()
            .filter_map(|k| self.definition[k].as_str().filter(|s| !s.is_empty()))
            .collect();
        let keys = Regex::new(r"(?im)^\s*(?:PrivateKey|PresharedKey)\s*=\s*([A-Za-z0-9+/=]{16,})")
            .unwrap();
        secrets.extend(
            keys.captures_iter(text(&self.definition["wg_config"]))
                .filter_map(|c| c.get(1).map(|m| m.as_str())),
        );
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        mask(&mut err.detail, &secrets);
        err
    }
}
fn mask(v: &mut Value, secrets: &[&str]) {
    match v {
        Value::Object(o) => {
            for (k, val) in o {
                if k == "error" {
                    continue;
                }
                if k == "needs"
                    && let Some(items) = val.as_array_mut()
                {
                    for item in items {
                        if secrets.contains(&text(item)) {
                            *item = json!("***")
                        }
                    }
                } else {
                    mask(val, secrets)
                }
            }
        }
        Value::Array(a) => {
            for item in a {
                mask(item, secrets)
            }
        }
        Value::String(s) => {
            for &secret in secrets {
                let quoted: String = secret
                    .bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect();
                *s = s.replace(secret, "***").replace(&quoted, "***");
            }
        }
        _ => {}
    }
}

pub(super) struct Route {
    pub proxy: Proxy,
    pub acks: Vec<String>,
    pub redeploy: bool,
}
#[allow(clippy::too_many_arguments)]
pub(super) fn check(
    store: &ServerStore,
    worker: Option<&WorkerRecord>,
    svc: &Value,
    body: &DeployRequest,
    recorded: Option<&Value>,
    instances: i64,
    lang: &str,
) -> Result<Option<Route>, ApiError> {
    let old = recorded.and_then(route_of_spec);
    let Some(pid) = body.route.or(old).filter(|&r| r > 0) else {
        return Ok(None);
    };
    let slug = text(&svc["slug"]);
    let name = text(&svc["name"]);
    let fail = |code, key| ApiError::new(code, tr(lang, key, json!({"name":name})));
    if let Some(reason) = route_refusal(svc, true, lang) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, reason));
    }
    let kept = body.route.is_none();
    let mut acks = body.route_acknowledged.clone().unwrap_or_default();
    if old == Some(pid)
        && (kept || body.route_acknowledged.is_none())
        && let Some(record) = recorded
    {
        acks.extend(
            rows(&record["route"]["acknowledged"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    acks.sort();
    acks.dedup();
    let needs = route_acknowledgements(svc);
    let missing: Vec<_> = needs.iter().filter(|n| !acks.contains(n)).collect();
    if !missing.is_empty() {
        let key = if kept {
            "api.route_kept_needs_tick"
        } else {
            "api.lowers_isolation_tick_each"
        };
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            json!({"error":"acknowledge_reduced_isolation","needs":missing,"message":tr(lang,key,json!({"name":name}))}),
        ));
    }
    if ["-next", "-moving"]
        .iter()
        .any(|suffix| format!("-{slug}").ends_with(suffix))
    {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "api.has_id_ending_next_moving",
        ));
    }
    if instances != 1 {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "api.runs_once_per_worker_through",
        ));
    }
    if worker.is_some_and(WorkerRecord::is_desktop) {
        return Err(fail(
            StatusCode::CONFLICT,
            "api.cashpilot_desktop_adds_copies_run",
        ));
    }
    if old.is_some_and(|r| r != pid) {
        return Err(fail(
            StatusCode::CONFLICT,
            "api.runs_through_another_proxy_worker",
        ));
    }
    if worker
        .and_then(|w| serde_json::from_str::<Vec<Value>>(&w.containers_raw).ok())
        .is_some_and(|list| list.iter().any(|row| row["slug"] == slug))
    {
        return Err(fail(StatusCode::CONFLICT, "api.already_runs_worker_s_own"));
    }
    let proxy = proxy(store, pid, lang)?;
    proxy.check_cap(lang)?;
    let kind = text(&proxy.definition["kind"]);
    if route_udp(&svc["docker"]) && matches!(kind, "socks5" | "http") {
        return Err(fail(StatusCode::BAD_REQUEST, "api.udp_needs_tailscale"));
    }
    let features = worker.map(WorkerRecord::features).unwrap_or_default();
    let has = |f| features.iter().any(|s| s == f);
    if !has("route_at_deploy") {
        return Err(fail(
            StatusCode::CONFLICT,
            "api.worker_too_old_deploy_service",
        ));
    }
    if kind == "wireguard" && !has("proxy_wireguard") {
        return Err(fail(StatusCode::CONFLICT, "api.worker_too_old_wireguard"));
    }
    if (!rows(&svc["docker"]["volumes"]).is_empty() || needs.iter().any(|n| n != "account_risk"))
        && !has("proxied_isolation")
    {
        return Err(fail(StatusCode::CONFLICT, "api.worker_too_old_isolation"));
    }
    if kind=="wireguard"&&store.with_connection(|c|c.query_row("SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=? AND (worker_id!=? OR slug!=?))",params![pid,worker.map(|w|w.id),slug],|r|r.get::<_,bool>(0))).map_err(internal)?{
        return Err(ApiError::new(StatusCode::CONFLICT,tr(lang,"api.wireguard_one_tunnel",json!({"name":name,"proxy":proxy.definition["name"]}))))
    }
    Ok(Some(Route {
        proxy,
        acks,
        redeploy: old == Some(pid),
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn deploy(
    state: &ActionState,
    route: Route,
    wid: i64,
    slug: &str,
    svc: &Value,
    mut spec: Value,
    expected: &str,
    expected_map: &Value,
    rename_copies: bool,
    lang: &str,
    approve: bool,
    mut divergence: Vec<String>,
    session: bool,
) -> Result<Value, ApiError> {
    let pid = route.proxy.id;
    let _proxy_lock = state.proxies.lock(pid).await;
    let _deploy_lock = crate::deployment_forget::acquire_deploy_lock_waiting(slug, Some(wid))
        .await
        .map_err(|_| internal("deploy lock poisoned"))?;
    let _copy_lock = copy_lock(pid, wid, slug).await;
    let p = proxy(&state.store, pid, lang)?;
    p.check_cap(lang)?;
    if p.definition["kind"] == "wireguard"
        && state
            .store
            .with_connection(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=? AND (worker_id!=? OR slug!=?))",
                    params![pid, wid, slug],
                    |r| r.get::<_, bool>(0),
                )
            })
            .map_err(internal)?
    {
        let name = load_catalog()
            .get(slug)
            .and_then(|s| s.data()["name"].as_str())
            .unwrap_or(slug);
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                lang,
                "api.wireguard_one_tunnel",
                json!({"name": name, "proxy": p.definition["name"]}),
            ),
        ));
    }
    let _tunnel = if p.definition["kind"] == "wireguard" {
        Some(test_tunnel(pid, lang)?)
    } else {
        None
    };
    let existing=state.store.with_connection_mut(|c|->Result<bool,ApiError>{
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(internal)?;
        let existing=tx.query_row("SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=?)",params![pid,wid,slug],|r|r.get(0)).map_err(internal)?;
        tx.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,acknowledged,runs_alone) VALUES(?,?,?,?,1) ON CONFLICT(proxy_id,worker_id,slug) DO UPDATE SET stopped_by_cap=0,removing_since=NULL,acknowledged=excluded.acknowledged,runs_alone=1",params![pid,wid,slug,json!(route.acks).to_string()]).map_err(internal)?;
        let state_raw: String = tx.query_row("SELECT COALESCE(state, '{}') FROM proxies WHERE id=?", [pid], |r| r.get(0)).map_err(internal)?;
        let fresh_state = serde_json::from_str::<Value>(&state_raw).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
        Proxy { id: pid, definition: p.definition.clone(), state: fresh_state }.check_cap(lang)?;
        tx.commit().map_err(internal)?;Ok(existing)
    })?;
    drop(_tunnel);
    drop(_proxy_lock);
    let undo = || {
        if !existing {
            state
                .store
                .with_connection(|c| {
                    c.execute(
                        "DELETE FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=?",
                        params![pid, wid, slug],
                    )
                })
                .map_err(internal)?;
        }
        Ok::<_, ApiError>(())
    };
    let hold = match Hold::reserve(&state.store, slug, wid, 1, &spec["env"], lang) {
        Ok(h) => h,
        Err(e) => {
            undo()?;
            return Err(e);
        }
    };
    let mut earner = json!({"image":spec["image"],"env":spec["env"],"cap_add":spec["cap_add"],"labels":spec.get("labels").cloned().unwrap_or_else(||json!({}))});
    for k in ["volumes", "devices", "resources", "command", "moved_mounts"] {
        if !spec[k].is_null() && spec[k] != json!({}) && spec[k] != json!([]) && spec[k] != "" {
            earner[k] = spec[k].clone()
        }
    }
    if let Some(obj) = spec.as_object_mut() {
        obj.remove("moved_mounts");
    }
    let mut body = json!({"earner":earner,"proxy":p.spec(),"routed":true});
    spec["route"] = json!({"proxy_id":pid});
    if !route.acks.is_empty() {
        spec["route"]["acknowledged"] = json!(route.acks);
        body["acknowledged"] = json!(route.acks);
    }
    let response =
        send_worker_deploy_locked(state, wid, slug, &body, expected, lang, Some(&p), approve).await;
    let result = match response {
        Ok(r) => r,
        Err(e) => {
            if e.outcome_unknown || e.error_code() == Some("routed_copy_may_exist") {
                if !route.redeploy {
                    super::save_records(&state.store, slug, wid, "remote", &spec, rename_copies)?;
                }
            } else {
                hold.finish(false)?;
                undo()?;
            }
            return Err(e);
        }
    };
    let cid = result["container_id"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or("remote");
    super::save_records(&state.store, slug, wid, cid, &spec, rename_copies)?;
    state.store.with_connection(|c|c.execute("UPDATE proxied_copies SET rename_pending=0 WHERE proxy_id=? AND worker_id=? AND slug=?",params![pid,wid,slug])).map_err(internal)?;
    hold.finish(true)?;
    let which = super::report::Which::Proxied(pid);
    let image = text(&body["earner"]["image"]);
    super::report::deployed(&state.store, wid, slug, which, image, &result);
    record_health_event_best_effort(
        &state.store,
        slug,
        "start",
        &format!("deployed to worker {wid} through proxy {pid}"),
        wid,
        1,
    );
    drop(_copy_lock);
    drop(_deploy_lock);
    if rename_copies {
        divergence.extend(
            super::copies::refresh_proxied_copies(
                state,
                slug,
                wid,
                lang,
                svc,
                &spec,
                expected_map,
                approve,
            )
            .await,
        );
    }
    crate::metrics_bridge::record_container_lifecycle(&state.store, "deploy", slug);
    super::spawn_collection(&state.scheduler);
    let mut out = json!({"status":"deployed","container_id":cid,"route":{"proxy_id":pid,"name":text(&p.definition["name"]),"exit_ip":crate::fleet_bridge::public_ipv4(result["exit"].get("ip")),"country":result["exit"]["country"].as_str().filter(|s|!s.is_empty())}});
    super::copies::add_device_step(state, slug, svc, &spec["env"], session, &mut out).await;
    if !divergence.is_empty() {
        out["kept_from_previous_deployment"] = json!(divergence);
    }
    Ok(out)
}

/// The proxies `slug` is routed through on this box, by its last heartbeat
/// (`app/main.py:_routes_on`).
pub(super) fn reported(worker: &WorkerRecord, slug: &str) -> Vec<i64> {
    let mut found: Vec<i64> = rows(&worker.system_info["proxied"])
        .iter()
        .filter(|e| {
            e["routed"] == true
                && e.as_object()
                    .map(crate::placement::container_slug)
                    .as_deref()
                    == Some(slug)
        })
        .filter_map(|e| e["proxy_id"].as_i64())
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// `left`: a service leaves its proxies for the box's own IP. A copy the box took away is added
/// there at once, so a later error can still name it.
pub(crate) async fn remove_copy(
    state: &ActionState,
    pid: i64,
    wid: i64,
    slug: &str,
    lang: &str,
    left: Option<&mut Vec<i64>>,
) -> Result<Value, ApiError> {
    let leaving = left.is_some();
    let _copy_lock = copy_lock(pid, wid, slug).await;
    let p = match proxy(&state.store, pid, lang) {
        Ok(p) => Some(p),
        // A box can still run a copy through a proxy this server has no record of.
        Err(e) if leaving && e.status == StatusCode::NOT_FOUND => None,
        Err(e) => return Err(e),
    };
    let worker = load_worker(&state.store, wid);
    let mark = |pending: bool| {
        state.store.with_connection(|c|c.execute("UPDATE proxied_copies SET removing_since=CASE WHEN ? THEN coalesce(removing_since,datetime('now')) ELSE NULL END WHERE proxy_id=? AND worker_id=? AND slug=?",params![pending,pid,wid,slug])).map_err(internal)
    };
    let result = if worker.is_some() {
        if !leaving {
            mark(true)?;
        }
        match proxy_to_worker(
            &state.store,
            state.fleet_key.as_ref(),
            wid,
            Method::DELETE,
            &format!("/api/proxied/{slug}/{pid}"),
            None,
            None,
            None,
            lang,
            Duration::from_secs(90),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                let e = match &p {
                    Some(p) => p.mask(e),
                    None => e,
                };
                if e.is_malformed_worker_json() {
                    return Err(e);
                }
                if leaving {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        tr(
                            lang,
                            "api.copy_through_proxy_could_not",
                            json!({"slug":slug,"proxy_id":pid,"detail":e.detail}),
                        ),
                    ));
                }
                if is_copy_removal_pending(e.status, e.is_worker_key_refusal()) {
                    return Ok(
                        json!({"status":"removing","note":tr(lang,"api.worker_has_not_confirmed_yet",Value::Null)}),
                    );
                }
                state.store.with_connection_mut(|c|->rusqlite::Result<()>{
                    let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    tx.execute("UPDATE proxied_copies SET removing_since=NULL WHERE proxy_id=? AND worker_id=? AND slug=?",params![pid,wid,slug])?;
                    removal::forget_unkept(&tx,&state.store,wid,slug)?;
                    tx.commit()
                }).map_err(internal)?;
                return Err(e);
            }
        }
    } else {
        json!({"status":"removed","containers":[],"note":tr(lang,"api.worker_no_longer_exists_only",Value::Null)})
    };
    if let Some(left) = left {
        left.push(pid);
    }
    state.store.with_connection_mut(|c|->rusqlite::Result<()>{
        let tx=c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=?",params![pid,wid,slug])?;
        if !leaving {
            removal::forget_unkept(&tx,&state.store,wid,slug)?;
        }
        removal::drop_links(&tx,&state.store,pid,slug)?;
        tx.execute("UPDATE device_identities SET status='retired',retired_at=datetime('now') WHERE worker_id=? AND slug=? AND instance=? AND kind!='backup' AND status='active'",params![wid,slug,format!("p{pid}")])?;
        if let Some(mut w)=worker&&let Some(entries)=w.system_info["proxied"].as_array_mut(){
            let count=entries.len();
            entries.retain(|e| {
                let name=if text(&e["slug"]).is_empty(){&e["service"]}else{&e["slug"]};
                e["proxy_id"]!=pid||name!=slug
            });
            if entries.len()!=count{
                tx.execute("UPDATE workers SET system_info=? WHERE id=? AND system_info=?",params![w.system_info.to_string(),wid,w.system_info_raw])?;
            }
        }
        tx.commit()
    }).map_err(internal)?;
    Ok(result)
}
pub(super) async fn remove_all(
    state: &ActionState,
    route: i64,
    wid: i64,
    slug: &str,
    lang: &str,
) -> Result<Value, ApiError> {
    let pids=state.store.with_connection(|c|->rusqlite::Result<Vec<i64>>{
        let mut stmt=c.prepare("SELECT proxy_id FROM proxied_copies WHERE worker_id=? AND slug=? ORDER BY proxy_id=?,proxy_id")?;
        stmt.query_map(params![wid,slug,route],|r|r.get(0))?.collect()
    }).map_err(internal)?;
    let mut pending = false;
    let mut removed = Vec::new();
    for pid in pids {
        let result = remove_copy(state, pid, wid, slug, lang, None).await?;
        if result["status"] == "removing" {
            pending = true
        } else {
            removed.extend_from_slice(rows(&result["containers"]))
        }
    }
    if pending {
        Ok(
            json!({"status":"removing","containers":removed,"note":tr(lang,"api.worker_has_not_confirmed_yet",Value::Null)}),
        )
    } else {
        Ok(json!({"status":"removed","containers":removed}))
    }
}

// The same WireGuard peer cannot run a test tunnel alongside a real copy.
static TESTING: std::sync::LazyLock<std::sync::Mutex<HashSet<i64>>> =
    std::sync::LazyLock::new(Default::default);
pub(crate) struct TestTunnel(i64);
impl Drop for TestTunnel {
    fn drop(&mut self) {
        TESTING.lock().unwrap().remove(&self.0);
    }
}
pub(crate) fn test_tunnel(pid: i64, lang: &str) -> Result<TestTunnel, ApiError> {
    if !TESTING.lock().unwrap().insert(pid) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(lang, "api.wireguard_test_running", Value::Null),
        ));
    }
    Ok(TestTunnel(pid))
}

pub(crate) fn is_copy_removal_pending(status: StatusCode, is_key_refusal: bool) -> bool {
    matches!(status.as_u16(), 503 | 504) && !is_key_refusal
}

/// Per-(proxy, worker, service) lock matching 3.x `_proxy_copy_lock`.
///
/// Shares the single process-wide lock map with `cashpilot_server_jobs::fleet_state::proxied_copy_lock`
/// so Stop, Start, Restart, remove, move, deploy, and automatic restarts of proxied copies serialize on one mutex.
/// Lock order: see `action_routes::ActionState::claim`.
pub(crate) async fn copy_lock(pid: i64, wid: i64, slug: &str) -> tokio::sync::OwnedMutexGuard<()> {
    cashpilot_server_jobs::fleet_state::proxied_copy_lock(pid, wid, slug)
        .lock_owned()
        .await
}

fn copy_removals_running() -> &'static std::sync::Mutex<HashSet<(i64, i64, String)>> {
    static RUNNING: OnceLock<std::sync::Mutex<HashSet<(i64, i64, String)>>> = OnceLock::new();
    RUNNING.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

fn confirmed_copy_removals() -> &'static std::sync::Mutex<HashSet<(i64, i64, String)>> {
    static CONFIRMED: OnceLock<std::sync::Mutex<HashSet<(i64, i64, String)>>> = OnceLock::new();
    CONFIRMED.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

pub(super) fn take_removal_confirmed(pid: i64, wid: i64, slug: &str) -> bool {
    confirmed_copy_removals()
        .lock()
        .map(|mut set| set.remove(&(pid, wid, slug.to_owned())))
        .unwrap_or(false)
}

struct RunningGuard((i64, i64, String));
impl Drop for RunningGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = copy_removals_running().lock() {
            set.remove(&self.0);
        }
    }
}

fn finish_copy_removal(store: &ServerStore, pid: i64, wid: i64, slug: &str) {
    if let Err(e) = finish_copy_removal_inner(store, pid, wid, slug, true) {
        // The row keeps `removing_since`, so the next heartbeat tries again.
        eprintln!(
            "Could not record the removal of {slug} through proxy {pid} on worker {wid}: {e}"
        );
    }
}

/// Clean up after a removal the worker confirmed while a new add was waiting. On a database
/// error the confirmation is kept, so a later refused add can still finish the clean-up.
pub(super) fn finish_confirmed_copy_removal(
    store: &ServerStore,
    pid: i64,
    wid: i64,
    slug: &str,
) -> rusqlite::Result<()> {
    finish_copy_removal_inner(store, pid, wid, slug, false).inspect_err(|_| {
        if let Ok(mut set) = confirmed_copy_removals().lock() {
            set.insert((pid, wid, slug.to_owned()));
        }
    })
}

fn finish_copy_removal_inner(
    store: &ServerStore,
    pid: i64,
    wid: i64,
    slug: &str,
    require_removing: bool,
) -> rusqlite::Result<()> {
    let worker = load_worker(store, wid);
    store.with_connection_mut(|c| -> rusqlite::Result<()> {
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let deleted = if require_removing {
            tx.execute(
                "DELETE FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=? AND removing_since IS NOT NULL",
                params![pid, wid, slug],
            )?
        } else {
            tx.execute(
                "DELETE FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=?",
                params![pid, wid, slug],
            )?
        };
        if deleted == 0 {
            if require_removing
                && let Ok(mut set) = confirmed_copy_removals().lock()
            {
                set.insert((pid, wid, slug.to_owned()));
            }
            return tx.commit();
        }
        removal::forget_unkept(&tx, store, wid, slug)?;
        removal::drop_links(&tx, store, pid, slug)?;
        tx.execute(
            "UPDATE device_identities SET status='retired',retired_at=datetime('now')              WHERE worker_id=? AND slug=? AND instance=? AND kind!='backup' AND status='active'",
            params![wid, slug, format!("p{pid}")],
        )?;
        if let Some(mut w) = worker
            && let Some(entries) = w.system_info["proxied"].as_array_mut()
        {
            let count = entries.len();
            entries.retain(|e| {
                let name = if text(&e["slug"]).is_empty() {
                    &e["service"]
                } else {
                    &e["slug"]
                };
                e["proxy_id"] != pid || name != slug
            });
            if entries.len() != count {
                tx.execute(
                    "UPDATE workers SET system_info=? WHERE id=? AND system_info=?",
                    params![w.system_info.to_string(), wid, w.system_info_raw],
                )?;
            }
        }
        tx.commit()
    })
}

/// On a heartbeat: resume this worker's pending proxied copy removals (`app/main.py:10796-10863`, `16189`).
/// Never allowed to reject a heartbeat.
pub(crate) fn queue_copy_removals(
    store: Arc<ServerStore>,
    fleet_key: Option<Secret>,
    worker_id: i64,
) {
    let Ok(pending_rows) = store.with_connection(|c| -> rusqlite::Result<Vec<(i64, i64, String)>> {
        let mut stmt = c.prepare(
            "SELECT proxy_id, worker_id, slug FROM proxied_copies              WHERE worker_id = ?1 AND removing_since IS NOT NULL              ORDER BY proxy_id, slug",
        )?;
        let rows = stmt
            .query_map([worker_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }) else {
        return;
    };
    if pending_rows.is_empty() {
        return;
    }
    let to_run: Vec<(i64, i64, String)> = {
        let Ok(mut set) = copy_removals_running().lock() else {
            return;
        };
        pending_rows
            .into_iter()
            .filter(|key| set.insert(key.clone()))
            .collect()
    };
    if to_run.is_empty() {
        return;
    }
    tokio::spawn(async move {
        for key in to_run {
            let _guard = RunningGuard(key.clone());
            let (pid, wid, slug) = key;
            let _copy_lock = copy_lock(pid, wid, &slug).await;
            let still_pending = store
                .with_connection(|c| {
                    c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug=?3 AND removing_since IS NOT NULL)",
                        params![pid, wid, &slug],
                        |r| r.get::<_, bool>(0),
                    )
                })
                .unwrap_or(false);
            if !still_pending {
                continue;
            }
            let proxy_exists = store
                .with_connection(|c| {
                    c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM proxies WHERE id=?1)",
                        [pid],
                        |r| r.get::<_, bool>(0),
                    )
                })
                .unwrap_or(false);
            if !proxy_exists {
                finish_copy_removal(&store, pid, wid, &slug);
                continue;
            }
            if crate::worker_proxy::validate_slug(&slug, "en").is_err() {
                continue;
            }
            match proxy_to_worker(
                &store,
                fleet_key.as_ref(),
                wid,
                Method::DELETE,
                &format!("/api/proxied/{slug}/{pid}"),
                None,
                None,
                None,
                "en",
                Duration::from_secs(90),
            )
            .await
            {
                Ok(_) => {
                    finish_copy_removal(&store, pid, wid, &slug);
                    eprintln!("{}", format_retry_log(wid, &slug, pid, None, false));
                }
                Err(e) => {
                    if is_copy_removal_pending(e.status, e.is_worker_key_refusal()) {
                        eprintln!(
                            "{}",
                            format_retry_log(wid, &slug, pid, Some(e.status.as_u16()), true)
                        );
                        continue;
                    }
                    eprintln!(
                        "{}",
                        format_retry_log(wid, &slug, pid, Some(e.status.as_u16()), false)
                    );
                    let _ = store.with_connection_mut(|c| -> rusqlite::Result<()> {
                        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                        tx.execute(
                            "UPDATE proxied_copies SET removing_since=NULL WHERE proxy_id=? AND worker_id=? AND slug=?",
                            params![pid, wid, &slug],
                        )?;
                        removal::forget_unkept(&tx, &store, wid, &slug)?;
                        tx.commit()
                    });
                }
            }
        }
    });
}

fn format_retry_log(wid: i64, slug: &str, pid: i64, status: Option<u16>, pending: bool) -> String {
    match status {
        None => format!("Worker {wid} confirmed pending removal of {slug} through proxy {pid}"),
        Some(code) if pending => format!(
            "Worker {wid} has not confirmed removal of {slug} through proxy {pid} (HTTP {code}); next heartbeat will retry"
        ),
        Some(code) => format!(
            "Worker {wid} refused removal of {slug} through proxy {pid} (HTTP {code}); clearing pending state"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn matches_3x_copy_removal_pending_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/copy_removal_retry.json");
        let raw = std::fs::read_to_string(&path).expect("copy_removal_retry.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let status = StatusCode::from_u16(case["status"].as_u64().unwrap() as u16).unwrap();
            let detail = case["detail"].as_str().unwrap_or("");
            let is_key_refusal = detail == tr("en", "api.worker_refused_our_key", Value::Null);
            let got = is_copy_removal_pending(status, is_key_refusal);
            assert_eq!(
                got,
                case["expected_pending"].as_bool().unwrap(),
                "case {name}"
            );
        }
    }

    /// Such ids are older than the rule that refuses them, and a tunnel of that name would read as
    /// one that waits or moves.
    #[test]
    fn an_id_that_ends_like_a_staged_tunnel_gets_no_route() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let body = DeployRequest {
            route: Some(3),
            ..Default::default()
        };
        for slug in ["custom-foo-next", "custom-moving"] {
            let svc = json!({"slug": slug, "name": "Foo"});
            let Err(refused) = check(&store, None, &svc, &body, None, 1, "en") else {
                panic!("{slug} got a route");
            };
            assert_eq!(refused.status, StatusCode::BAD_REQUEST);
            assert!(
                text(&refused.detail).contains("'-next' or '-moving'"),
                "{}",
                refused.detail
            );
        }
    }

    /// A proxy login "admin" must not turn the key "net_admin" into one the form does not know.
    #[test]
    fn a_short_proxy_login_does_not_mask_the_tick_keys() {
        let mut detail = json!({
            "error": "acknowledge_reduced_isolation",
            "needs": ["net_admin"],
            "message": "user admin: tick net_admin",
        });
        mask(&mut detail, &["admin"]);
        assert_eq!(
            detail,
            json!({
                "error": "acknowledge_reduced_isolation",
                "needs": ["net_admin"],
                "message": "user ***: tick net_***",
            })
        );
    }

    #[test]
    fn heartbeat_retry_log_lines() {
        let ok = format_retry_log(1, "honeygain", 7, None, false);
        assert!(ok.contains("confirmed pending removal of honeygain through proxy 7"));
        let retry = format_retry_log(1, "honeygain", 7, Some(503), true);
        assert!(retry.contains("HTTP 503") && retry.contains("next heartbeat will retry"));
        let refused = format_retry_log(1, "honeygain", 7, Some(404), false);
        assert!(refused.contains("HTTP 404") && refused.contains("clearing pending state"));
    }

    #[test]
    fn finish_copy_removal_skips_cleanup_when_row_was_readded() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        let enc = store.fernet().encrypt_value("fixture-id").unwrap();
        store
            .with_connection(|c| -> rusqlite::Result<()> {
                c.execute(
                    "INSERT INTO proxied_copies (proxy_id, worker_id, slug, removing_since, acknowledged)
                     VALUES (10, 20, 'honeygain', NULL, '[]')",
                    [],
                )?;
                c.execute(
                    "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source, status)
                     VALUES ('honeygain', 20, 'p10', 'device_id', 'dev', ?1, 'worker', 'active')",
                    [&enc],
                )?;
                Ok(())
            })
            .unwrap();

        finish_copy_removal(&store, 10, 20, "honeygain");

        let (copy_count, id_status): (i64, String) = store
            .with_connection(|c| {
                let cc = c.query_row(
                    "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id=10 AND worker_id=20 AND slug='honeygain'",
                    [],
                    |r| r.get(0),
                )?;
                let st = c.query_row(
                    "SELECT status FROM device_identities WHERE worker_id=20 AND slug='honeygain' AND instance='p10'",
                    [],
                    |r| r.get(0),
                )?;
                Ok::<_, rusqlite::Error>((cc, st))
            })
            .unwrap();
        assert_eq!(copy_count, 1, "re-added copy row must not be deleted");
        assert_eq!(
            id_status, "active",
            "device identity must not be retired when copy row was kept"
        );
        // First take returns true and clears the stored confirmation; second take returns false.
        assert!(
            take_removal_confirmed(10, 20, "honeygain"),
            "first take must observe confirmed removal"
        );
        assert!(
            !take_removal_confirmed(10, 20, "honeygain"),
            "old removal confirmation must be cleared after first take"
        );
    }

    #[test]
    fn confirmed_removal_cleanup_reports_db_error_and_keeps_the_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        store
            .with_connection(|c| {
                c.execute_batch(
                    "INSERT INTO proxied_copies (proxy_id, worker_id, slug, removing_since, acknowledged)
                     VALUES (11, 21, 'honeygain', NULL, '[]');
                     CREATE TRIGGER no_delete BEFORE DELETE ON proxied_copies
                     BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
                )
            })
            .unwrap();

        assert!(finish_confirmed_copy_removal(&store, 11, 21, "honeygain").is_err());
        assert!(
            take_removal_confirmed(11, 21, "honeygain"),
            "a failed clean-up must keep the confirmation"
        );

        store
            .with_connection(|c| c.execute_batch("DROP TRIGGER no_delete"))
            .unwrap();
        finish_confirmed_copy_removal(&store, 11, 21, "honeygain").unwrap();
        assert!(!take_removal_confirmed(11, 21, "honeygain"));
        let left: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id=11",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(left, 0);
    }
}

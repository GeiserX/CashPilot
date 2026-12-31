//! Proxy lifecycle requests using the same encrypted proxy record as routed deploys.
use super::*;
use crate::action_routes::{
    ActionState,
    routed::{self, Proxy, proxy},
};
use axum::routing::delete;
use chrono::{SecondsFormat, Utc};
use rusqlite::params;

#[derive(Default)]
pub(crate) struct Locks(Mutex<HashMap<i64, std::sync::Weak<tokio::sync::Mutex<()>>>>);
impl Locks {
    pub(crate) async fn lock(&self, id: i64) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.0.lock().unwrap();
            locks.retain(|_, x| x.strong_count() > 0);
            let lock = locks
                .get(&id)
                .and_then(std::sync::Weak::upgrade)
                .unwrap_or_default();
            locks.insert(id, Arc::downgrade(&lock));
            lock
        };
        lock.lock_owned().await
    }
}
pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/api/proxies/{proxy_id}",
            axum::routing::patch(super::proxy_edit::edit),
        )
        .route("/api/proxies/{proxy_id}/test", post(test))
        .route("/api/proxies/{proxy_id}/reset-usage", post(reset))
        .route(
            "/api/proxies/{proxy_id}/copies/{worker_id}/{slug}/{command}",
            post(command),
        )
        .route(
            "/api/proxies/{proxy_id}/copies/{worker_id}/{slug}",
            delete(remove),
        )
}
fn parse(id: &str) -> Result<i64, ApiError> {
    integer(id, "path", "proxy_id")
}
fn check_kind(p: &Proxy, features: &[String], lang: &str) -> Result<(), ApiError> {
    if p.definition["kind"] == "wireguard" && !features.iter().any(|s| s == "proxy_wireguard") {
        return Err(error(
            StatusCode::CONFLICT,
            lang,
            "api.worker_too_old_wireguard",
        ));
    }
    Ok(())
}
fn change_state(
    store: &ServerStore,
    id: i64,
    change: impl FnOnce(&mut Value),
) -> Result<(), ApiError> {
    store
        .with_connection_mut(|c| -> rusqlite::Result<()> {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let raw = tx.query_row("SELECT state FROM proxies WHERE id=?", [id], |r| {
                r.get::<_, String>(0)
            })?;
            let mut state = decoded(&raw);
            if !state.is_object() {
                state = json!({})
            }
            change(&mut state);
            tx.execute(
                "UPDATE proxies SET state=? WHERE id=?",
                params![state.to_string(), id],
            )?;
            tx.commit()
        })
        .map_err(internal)
}
async fn test(
    State(api): State<Shared>,
    Path(raw): Path<String>,
    checks: Option<axum::Extension<Arc<crate::ip_checks::Checks>>>,
    headers: HeaderMap,
    uri: Uri,
) -> Reply {
    crate::detached::spawn(test_inner(api, raw, checks.map(|e| e.0), headers, uri))
        .await
        .map_err(internal)?
}
async fn test_inner(
    api: Shared,
    raw: String,
    checks: Option<Arc<crate::ip_checks::Checks>>,
    headers: HeaderMap,
    uri: Uri,
) -> Reply {
    let lang = resolve_locale(&headers);
    let mut errs = Vec::new();
    let id = collect_422(parse(&raw), &mut errs)?;
    let worker = collect_422(query_id(&uri), &mut errs)?;
    if !errs.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(errs),
        ));
    }
    let id = id.expect("validated proxy_id");
    let worker = worker.expect("validated worker_id");
    let store = api.store();
    let p = proxy(store, id, lang)?;
    let wid = crate::worker_proxy::resolve_worker_id_for(store, worker, lang)?;
    let worker = load_worker(store, wid);
    let features = worker
        .as_ref()
        .map(WorkerRecord::features)
        .unwrap_or_default();
    if !features.iter().any(|s| s == "proxy_tunnel") {
        return Err(error(
            StatusCode::CONFLICT,
            lang,
            "api.worker_too_old_run_copies",
        ));
    }
    check_kind(&p, &features, lang)?;
    let name = worker
        .map(|w| w.name)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("worker {wid}"));
    let guard = if p.definition["kind"] == "wireguard" {
        let guard = routed::test_tunnel(id, lang)?;
        if store
            .with_connection(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=?)",
                    [id],
                    |r| r.get::<_, bool>(0),
                )
            })
            .map_err(internal)?
        {
            return Err(error(
                StatusCode::CONFLICT,
                lang,
                "api.wireguard_test_in_use",
            ));
        }
        Some(guard)
    } else {
        None
    };
    let result = api
        .call(
            wid,
            Method::POST,
            "/api/proxy-test",
            Some(&json!({"proxy":p.spec()})),
            lang,
            90,
        )
        .await;
    if let Some(guard) = guard
        && result.as_ref().is_err_and(|e| e.status.is_server_error())
    {
        crate::detached::spawn(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(guard)
        });
    }
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, false);
    let result = match result {
        Ok(v) => v,
        Err(e) => {
            let e = p.mask(e);
            if e.is_malformed_worker_json() {
                return Err(e);
            }
            let msg = e
                .detail
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| e.detail.to_string());
            change_state(
                store,
                id,
                |s| s["last_test"] = json!({"ok":false,"at":now,"worker":name,"error":msg.chars().take(400).collect::<String>()}),
            )?;
            return Err(e);
        }
    };
    let ip = crate::fleet_bridge::public_ipv4(result.get("exit_ip"));
    let country = text(&result["country"]);
    change_state(store, id, |s| {
        s["last_exit_ip"] = json!(ip);
        s["last_test_exit_ip"] = json!(ip);
        s["last_country"] = json!(country);
        s["last_checked_at"] = json!(now);
        s["last_test"] = json!({"ok":true,"at":now,"worker":name,"error":""});
    })?;
    crate::ip_quality_queue::queue_proxy_test(checks.as_ref(), ip.as_deref());
    Ok(Json(
        json!({"exit_ip":ip,"country":country,"ms":result["ms"],"worker":name}),
    ))
}

async fn start(
    api: &WorkerApi,
    p: &Proxy,
    wid: i64,
    slug: &str,
    answers: &Value,
    by_cap: bool,
    lang: &str,
) -> Result<Value, ApiError> {
    let expected = &answers["expected_container"];
    if let Some(id) = expected.as_str()
        && id != "none"
        && (id.len() != 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
    {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            lang,
            "api.expected_full_docker_container_id",
        ));
    }
    check_kind(
        p,
        &load_worker(api.store(), wid)
            .map(|w| w.features())
            .unwrap_or_default(),
        lang,
    )?;
    let mut body = json!({"proxy":p.spec(),"expected_container":expected});
    if answers["expected_containers"].is_object() {
        body["expected_containers"] = answers["expected_containers"].clone();
        body["group_approval"] = answers["group_approval"].clone();
    }
    if by_cap {
        body["unless_tripped"] = json!(true)
    }
    let path = format!("/api/proxied/{slug}/{}/start", p.id);
    match api
        .call(
            wid,
            Method::POST,
            &format!("{path}-checked"),
            Some(&body),
            lang,
            90,
        )
        .await
    {
        Err(e)
            if e.status == StatusCode::METHOD_NOT_ALLOWED
                || (e.status == StatusCode::NOT_FOUND
                    && e.detail == crate::worker_proxy::worker_failure_text(404)) =>
        {
            api.call(
                wid,
                Method::POST,
                &path,
                Some(&json!({"proxy":body["proxy"]})),
                lang,
                90,
            )
            .await
            .map_err(|e| p.mask(e))
        }
        result => result.map_err(|e| p.mask(e)),
    }
}
fn clear_mark(store: &ServerStore, pid: i64, wid: i64, slug: &str) -> Result<(), ApiError> {
    store.with_connection(|c|c.execute("UPDATE proxied_copies SET stopped_by_cap=0 WHERE proxy_id=? AND worker_id=? AND slug=?",params![pid,wid,slug])).map_err(internal)?;
    Ok(())
}

/// True when `(pid, wid, slug)` is a routed service copy (keyed as `(slug, wid, 1)` by
/// `WindowedSignals`) rather than a non-routed proxied copy (`PROXIED_COPY_KEY + pid`).
fn is_routed_copy(store: &ServerStore, pid: i64, wid: i64, slug: &str) -> bool {
    if store
        .get_deployment_spec(slug, wid)
        .ok()
        .flatten()
        .and_then(|spec| {
            spec.get("route")
                .and_then(|r| r.get("proxy_id"))
                .and_then(Value::as_i64)
        })
        == Some(pid)
    {
        return true;
    }
    store
        .with_connection(|c| {
            c.query_row(
                "SELECT COALESCE(system_info, '{}') FROM workers WHERE id = ?1",
                [wid],
                |r| r.get::<_, String>(0),
            )
        })
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|info| info.get("proxied").and_then(Value::as_array).cloned())
        .is_some_and(|entries| {
            entries.iter().any(|e| {
                e.get("routed") == Some(&Value::Bool(true))
                    && e.get("proxy_id").and_then(Value::as_i64) == Some(pid)
                    && e.get("slug").and_then(Value::as_str) == Some(slug)
            })
        })
}
async fn command(
    State(api): State<Shared>,
    Path((pid, wid, slug, cmd)): Path<(String, String, String, String)>,
    fleet: Option<axum::Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let fleet = fleet.map(|axum::Extension(f)| f);
    crate::detached::spawn(command_inner(
        api, fleet, pid, wid, slug, cmd, headers, bytes,
    ))
    .await
    .map_err(internal)?
}
#[allow(clippy::too_many_arguments)]
async fn command_inner(
    api: Shared,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    pid: String,
    wid: String,
    slug: String,
    cmd: String,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let lang = resolve_locale(&headers);
    crate::worker_proxy::validate_slug(&slug, lang)?;
    let mut errs = Vec::new();
    let pid = collect_422(parse(&pid), &mut errs)?;
    let wid = collect_422(integer(&wid, "path", "worker_id"), &mut errs)?;
    let body = collect_422(
        model(
            &headers,
            &bytes,
            false,
            &[
                Field::String("expected_container"),
                Field::StringMap("expected_containers"),
                Field::String("group_approval"),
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
    let wid = wid.expect("validated worker_id");
    let body = body.expect("validated body");
    if !matches!(cmd.as_str(), "start" | "stop") {
        return Err(error(
            StatusCode::BAD_REQUEST,
            lang,
            "api.command_start_stop",
        ));
    }
    let routed_copy = cmd == "stop" && is_routed_copy(api.store(), pid, wid, &slug);
    let _direct_copy_lock = if routed_copy {
        Some(
            cashpilot_server_jobs::fleet_state::shared_copy_lock(&slug, wid, 1)
                .lock_owned()
                .await,
        )
    } else {
        None
    };
    let _copy_lock = crate::action_routes::routed::copy_lock(pid, wid, &slug).await;
    if cmd == "start"
        && api
            .store()
            .with_connection(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug=?3 AND COALESCE(removing_since, '') != '')",
                    params![pid, wid, slug],
                    |r| r.get::<_, bool>(0),
                )
            })
            .map_err(internal)?
    {
        return Err(error(StatusCode::CONFLICT, lang, "api.removed_meanwhile"));
    }
    let p = proxy(api.store(), pid, lang)?;
    let mut result = if cmd == "start" {
        p.check_cap(lang)?;
        match start(&api, &p, wid, &slug, &body, false, lang).await {
            Ok(v) => {
                if let Some(f) = &fleet {
                    f.clear_proxy_start_needs_approval(pid, wid, &slug);
                }
                v
            }
            Err(e) => {
                if body["expected_container"].is_null()
                    && body["expected_containers"].is_null()
                    && e.status == StatusCode::CONFLICT
                    && matches!(
                        e.error_code(),
                        Some("deploy_target_changed" | "confirm_proxy_start_targets")
                    )
                    && let Some(f) = &fleet
                {
                    f.record_proxy_start_needs_approval(pid, wid, &slug);
                }
                return Err(e);
            }
        }
    } else {
        let copy_key = if routed_copy {
            1
        } else {
            cashpilot_server_jobs::jobs::windowed_signals::PROXIED_COPY_KEY + pid
        };
        if let Some(f) = &fleet {
            let now_unix = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
            f.record_owner_stop(&slug, wid, copy_key, now_unix);
        }
        let out = api
            .call(
                wid,
                Method::POST,
                &format!("/api/proxied/{slug}/{pid}/stop"),
                None,
                lang,
                90,
            )
            .await
            .map_err(|e| p.mask(e))?;
        if let Some(f) = &fleet {
            // A heartbeat during a slow stop still says "running"; only a later one counts.
            let now_unix = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
            f.record_owner_stop(&slug, wid, copy_key, now_unix);
            f.clear_proxy_start_needs_approval(pid, wid, &slug);
        }
        out
    };
    crate::action_routes::report::confirmed(
        api.store(),
        wid,
        &slug,
        crate::action_routes::report::Which::Proxied(pid),
        &cmd,
    );
    clear_mark(api.store(), pid, wid, &slug)?;
    if let Some(reason) = crate::worker_proxy::reason(lang, &result["warning_wire"]) {
        result["warning"] = json!(reason);
    }
    Ok(Json(result))
}
async fn remove(
    State(api): State<Shared>,
    Path((pid, wid, slug)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    crate::detached::spawn(remove_inner(api, pid, wid, slug, headers))
        .await
        .map_err(internal)?
}
async fn remove_inner(
    api: Shared,
    pid: String,
    wid: String,
    slug: String,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let lang = resolve_locale(&headers);
    crate::worker_proxy::validate_slug(&slug, lang)?;
    let mut errs = Vec::new();
    let pid = collect_422(parse(&pid), &mut errs)?;
    let wid = collect_422(integer(&wid, "path", "worker_id"), &mut errs)?;
    if !errs.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(errs),
        ));
    }
    let pid = pid.expect("validated proxy_id");
    let wid = wid.expect("validated worker_id");
    let state = ActionState::new(api.auth.clone(), None);
    let result =
        routed::remove_copy(&state, pid, wid, &slug, resolve_locale(&headers), false).await?;
    let code = if result["status"] == "removing" {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((code, Json(result)).into_response())
}

async fn reset(
    State(api): State<Shared>,
    fleet: Option<axum::Extension<cashpilot_server_jobs::FleetHealthState>>,
    Path(raw): Path<String>,
    headers: HeaderMap,
) -> Reply {
    let fleet = fleet.map(|axum::Extension(f)| f);
    crate::detached::spawn(reset_inner(api, fleet, raw, headers))
        .await
        .map_err(internal)?
}
async fn reset_inner(
    api: Shared,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    raw: String,
    headers: HeaderMap,
) -> Reply {
    let id = parse(&raw)?;
    let lang = resolve_locale(&headers);
    {
        let _lock = api.proxies.lock(id).await;
        let store = api.store();
        proxy(store, id, lang)?;
        change_state(store, id, |s| {
            s["used_bytes"] = json!(0);
            s["period_start"] = json!(Utc::now().date_naive().to_string());
            if let Some(obj) = s.as_object_mut() {
                obj.remove("capped_at");
                obj.remove("cap_reason");
            }
        })?;
    }
    let started = release(&api, id, lang, fleet.as_ref()).await?;
    Ok(Json(json!({"status":"reset","started":started})))
}
pub(super) async fn release(
    api: &WorkerApi,
    id: i64,
    lang: &str,
    fleet: Option<&cashpilot_server_jobs::FleetHealthState>,
) -> Result<Vec<String>, ApiError> {
    let store = api.store();
    store
        .with_connection(|c| {
            c.execute(
                "DELETE FROM alerts WHERE kind='proxy_cap' AND subject=?",
                [id.to_string()],
            )
        })
        .map_err(internal)?;
    crate::proxy_caps::clear_unstopped(store, id);
    let copies=store.with_connection(|c|->rusqlite::Result<Vec<_>>{
        let mut stmt=c.prepare("SELECT worker_id,slug FROM proxied_copies WHERE proxy_id=? AND stopped_by_cap=1 AND removing_since IS NULL ORDER BY worker_id,slug")?;
        stmt.query_map([id],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?.collect()
    }).map_err(internal)?;
    let mut started = Vec::new();
    for (wid, slug) in copies {
        if crate::proxy_caps::cap_stop_in_flight(store, id, wid, &slug) {
            continue;
        }
        let Some(_start_guard) = crate::proxy_caps::try_begin_cap_start(store, id, wid, &slug)
        else {
            continue;
        };
        let _copy_lock = crate::action_routes::routed::copy_lock(id, wid, &slug).await;
        let still_pending: bool = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=? AND worker_id=? AND slug=? AND stopped_by_cap=1 AND removing_since IS NULL)",
                    params![id, wid, slug],
                    |r| r.get(0),
                )
            })
            .unwrap_or(false);
        if !still_pending {
            continue;
        }
        let p = proxy(store, id, lang)?;
        if p.check_cap(lang).is_err() {
            break;
        }
        match start(api, &p, wid, &slug, &Value::Null, true, lang).await {
            Ok(_) => {
                if let Some(f) = fleet {
                    f.clear_proxy_start_needs_approval(id, wid, &slug);
                }
                store
                    .with_connection_mut(|c| -> rusqlite::Result<()> {
                        use rusqlite::OptionalExtension as _;
                        let tx = c
                            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                        let state_raw: Option<String> = tx
                            .query_row("SELECT state FROM proxies WHERE id=?", [id], |r| r.get(0))
                            .optional()?;
                        let uncapped = state_raw
                            .map(|s| decoded(&s))
                            .is_some_and(|v| text(&v["capped_at"]).is_none());
                        if uncapped {
                            tx.execute(
                                "UPDATE proxied_copies SET stopped_by_cap=0 WHERE proxy_id=? AND worker_id=? AND slug=?",
                                params![id, wid, slug],
                            )?;
                        }
                        tx.commit()
                    })
                    .map_err(internal)?;
                started.push(format!("{slug} on worker {wid}"));
            }
            Err(e)
                if e.status == StatusCode::CONFLICT && e.error_code() == Some("tunnel_tripped") =>
            {
                clear_mark(store, id, wid, &slug)?
            }
            Err(e) => {
                if e.status == StatusCode::CONFLICT
                    && matches!(
                        e.error_code(),
                        Some("deploy_target_changed" | "confirm_proxy_start_targets")
                    )
                    && let Some(f) = fleet
                {
                    f.record_proxy_start_needs_approval(id, wid, &slug);
                }
            }
        }
    }
    Ok(started)
}

/// On a worker heartbeat: retry copies left `stopped_by_cap = 1` (and not being removed)
/// while their proxy is uncapped (`app/main.py:11201-11214, 11227-11258`).
/// Never blocks or rejects the heartbeat.
pub(crate) fn queue_cap_release_retries(
    store: Arc<ServerStore>,
    fleet_key: Option<cashpilot_config::secrets::Secret>,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    worker_id: i64,
    proxied: &[Value],
) {
    if proxied.is_empty() {
        return;
    }
    let mut stopped_reported: std::collections::BTreeSet<(i64, String)> =
        std::collections::BTreeSet::new();
    for entry in proxied {
        let Some(pid) = entry.get("proxy_id").and_then(Value::as_i64) else {
            continue;
        };
        // Its own status: a tunnel shared with another copy can still run.
        if crate::proxy_caps::earner_running(entry) {
            continue;
        }
        let slug = crate::s6a_support::container_slug(entry);
        if !slug.is_empty() {
            stopped_reported.insert((pid, slug));
        }
    }
    if stopped_reported.is_empty() {
        return;
    }

    let Ok(candidates) = store.with_connection(|c| -> rusqlite::Result<Vec<(i64, String)>> {
        let mut stmt = c.prepare(
            "SELECT pc.proxy_id, pc.slug, COALESCE(p.state, '{}')
             FROM proxied_copies pc
             JOIN proxies p ON p.id = pc.proxy_id
             WHERE pc.worker_id = ?1
               AND pc.stopped_by_cap = 1
               AND pc.removing_since IS NULL
             ORDER BY pc.proxy_id, pc.slug",
        )?;
        let rows = stmt
            .query_map([worker_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .filter(|(pid, slug, state_raw)| {
                let state = decoded(state_raw);
                text(&state["capped_at"]).is_none()
                    && stopped_reported.contains(&(*pid, slug.clone()))
            })
            .map(|(pid, slug, _)| (pid, slug))
            .collect())
    }) else {
        return;
    };
    if candidates.is_empty() {
        return;
    }

    let to_run: Vec<(i64, i64, String, crate::proxy_caps::CapStartGuard)> = candidates
        .into_iter()
        .filter_map(|(pid, slug)| {
            crate::proxy_caps::try_begin_cap_start(&store, pid, worker_id, &slug)
                .map(|guard| (pid, worker_id, slug, guard))
        })
        .collect();
    if to_run.is_empty() {
        return;
    }

    tokio::spawn(async move {
        for (pid, wid, slug, _guard) in to_run {
            if crate::worker_proxy::validate_slug(&slug, "en").is_err() {
                continue;
            }
            let _copy_lock = crate::action_routes::routed::copy_lock(pid, wid, &slug).await;
            let still_pending: bool = store
                .with_connection(|c| {
                    c.query_row(
                        "SELECT EXISTS(SELECT 1 FROM proxied_copies
                         WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3
                           AND stopped_by_cap = 1 AND removing_since IS NULL)",
                        params![pid, wid, &slug],
                        |r| r.get(0),
                    )
                })
                .unwrap_or(false);
            if !still_pending {
                continue;
            }
            let Ok(p) = proxy(&store, pid, "en") else {
                continue;
            };
            if p.check_cap("en").is_err() {
                continue;
            }
            let features = load_worker(&store, wid)
                .map(|w| w.features())
                .unwrap_or_default();
            if check_kind(&p, &features, "en").is_err() {
                continue;
            }
            let body = json!({
                "proxy": p.spec(),
                "expected_container": Value::Null,
                "unless_tripped": true,
            });
            let path = format!("/api/proxied/{slug}/{pid}/start");
            let call_res = match crate::worker_proxy::proxy_to_worker(
                &store,
                fleet_key.as_ref(),
                wid,
                Method::POST,
                &format!("{path}-checked"),
                None,
                Some(&body),
                None,
                "en",
                Duration::from_secs(90),
            )
            .await
            {
                Err(e)
                    if e.status == StatusCode::METHOD_NOT_ALLOWED
                        || (e.status == StatusCode::NOT_FOUND
                            && e.detail == crate::worker_proxy::worker_failure_text(404)) =>
                {
                    crate::worker_proxy::proxy_to_worker(
                        &store,
                        fleet_key.as_ref(),
                        wid,
                        Method::POST,
                        &path,
                        None,
                        Some(&json!({"proxy": body["proxy"]})),
                        None,
                        "en",
                        Duration::from_secs(90),
                    )
                    .await
                    .map_err(|e| p.mask(e))
                }
                res => res.map_err(|e| p.mask(e)),
            };
            match call_res {
                Ok(_) => {
                    if let Some(f) = fleet.as_ref() {
                        f.clear_proxy_start_needs_approval(pid, wid, &slug);
                    }
                    let _ = store.with_connection_mut(|c| -> rusqlite::Result<()> {
                        use rusqlite::OptionalExtension as _;
                        let tx =
                            c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                        let state_raw: Option<String> = tx
                            .query_row("SELECT state FROM proxies WHERE id = ?1", [pid], |r| {
                                r.get(0)
                            })
                            .optional()?;
                        let uncapped = state_raw
                            .map(|s| decoded(&s))
                            .is_some_and(|v| text(&v["capped_at"]).is_none());
                        if uncapped {
                            tx.execute(
                                "UPDATE proxied_copies SET stopped_by_cap = 0
                                 WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                                params![pid, wid, &slug],
                            )?;
                        }
                        tx.commit()
                    });
                }
                Err(e)
                    if e.status == StatusCode::CONFLICT
                        && e.error_code() == Some("tunnel_tripped") =>
                {
                    let _ = clear_mark(&store, pid, wid, &slug);
                }
                Err(e) => {
                    if e.status == StatusCode::CONFLICT
                        && matches!(
                            e.error_code(),
                            Some("deploy_target_changed" | "confirm_proxy_start_targets")
                        )
                        && let Some(f) = fleet.as_ref()
                    {
                        f.record_proxy_start_needs_approval(pid, wid, &slug);
                    }
                    eprintln!("{}", format_cap_retry_warning(&slug, pid, &p, e));
                }
            }
        }
    });
}

fn format_cap_retry_warning(slug: &str, pid: i64, p: &Proxy, err: ApiError) -> String {
    let masked = p.mask(err);
    let detail = masked
        .detail
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| masked.detail.to_string());
    format!("Could not restart {slug} through proxy {pid} after a reset: {detail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_retry_warning_omits_proxy_credentials() {
        let (login, typed) = ("fixture-proxy-user", "fixture-typed-by-owner");
        let p = Proxy {
            id: 7,
            definition: json!({
                "kind": "socks5",
                "host": "198.51.100.10",
                "port": 1080,
                "username": login,
                "password": typed,
                "auth_key": "",
                "wg_config": ""
            }),
            state: json!({}),
        };
        let mut err = ApiError::new(
            StatusCode::BAD_GATEWAY,
            json!(format!(
                "socks5://{login}:{typed}@198.51.100.10:1080 failed"
            )),
        );
        err.worker_text = true;
        let msg = format_cap_retry_warning("honeygain", 7, &p, err);
        assert!(msg.contains("Could not restart honeygain through proxy 7 after a reset:"));
        assert!(
            !msg.contains(typed) && !msg.contains(login),
            "warning must never contain proxy credentials: {msg}"
        );
    }
}

use super::*;
use crate::action_routes::restore::{RestoreWorkerInput, restore_deploy};
use crate::identities_routes::{
    backup_origin, backup_parse, backup_records, restore_preview_with_origin,
};
use crate::restore_uploads::{AcquireError, InflightGuard, ReadUploadError, UploadEntry};
use crate::s6a_support::Tr;
use crate::worker_proxy::{ACTION_RESTORE, APPROVAL_HEADER};
use axum::extract::ConnectInfo;
use base64::{Engine, engine::general_purpose::STANDARD};
use cashpilot_server_auth::Role;
use cashpilot_server_auth::client_ip;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::net::SocketAddr;

const REVEAL: &str = "reveal-wallet-seed";
const STEP_UP_ERRORS: &[&str] = &["step_up_required", "step_up_failed", "step_up_api_key"];

fn session(user: &Principal, lang: &str) -> Result<(), ApiError> {
    if user.method != AuthMethod::Session || user.uid <= 0 || user.role != Role::Owner {
        return Err(error(
            StatusCode::FORBIDDEN,
            lang,
            "api.sign_dashboard_owner_see_device",
        ));
    }
    Ok(())
}

fn worker_id_display(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(other) => other.to_string(),
    }
}

fn backup_name(origin: Option<&str>, here: Option<&str>) -> String {
    match (origin, here) {
        (Some(o), Some(h)) => format!("{o} {h}"),
        (None, Some(h)) => format!("{h} {h}"),
        (Some(o), None) => o.to_owned(),
        (None, None) => "backup file".to_owned(),
    }
}

fn record_backup_pending(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    sha256: &str,
    origin: Option<&str>,
) -> Result<i64, ApiError> {
    let sha = sha256.to_ascii_lowercase();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(internal("invalid backup hash"));
    }
    let encrypted = store.fernet().encrypt_value(&sha).map_err(internal)?;
    let eff_origin = match origin {
        Some(o) if !o.is_empty() => o.to_owned(),
        _ => {
            let mut salt = [0u8; 8];
            SystemRandom::new().fill(&mut salt).map_err(internal)?;
            format!("state:{worker_id}:file:{}", hex::encode(salt))
        }
    };
    let name = backup_name(Some(&eff_origin), None);
    store
        .with_connection(|c| -> rusqlite::Result<i64> {
            c.execute(
                "INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) \
                 VALUES(?,?,'1','backup',?,?,'pending')",
                rusqlite::params![slug, worker_id, name, encrypted],
            )?;
            Ok(c.last_insert_rowid())
        })
        .map_err(internal)
}

fn settle_backup_row(
    store: &ServerStore,
    row_id: i64,
    applied: bool,
    here: Option<&str>,
) -> Result<(), ApiError> {
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            if applied {
                use rusqlite::OptionalExtension;
                let existing: Option<String> = c
                    .query_row(
                        "SELECT name FROM device_identities WHERE id = ?1 AND kind = 'backup' AND source = 'pending'",
                        rusqlite::params![row_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let origin = existing
                    .as_deref()
                    .and_then(|n| backup_parse(n).0);
                let new_name = backup_name(origin.as_deref(), here);
                c.execute(
                    "UPDATE device_identities SET source = 'restore', name = ?1, last_seen = datetime('now') \
                     WHERE id = ?2 AND kind = 'backup' AND source = 'pending'",
                    rusqlite::params![new_name, row_id],
                )?;
            } else {
                c.execute(
                    "DELETE FROM device_identities WHERE id = ?1 AND kind = 'backup' AND source = 'pending'",
                    rusqlite::params![row_id],
                )?;
            }
            Ok(())
        })
        .map_err(internal)
}

pub(super) async fn restore(
    State(api): State<Shared>,
    Extension(user): Extension<Principal>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let lang = resolve_locale(&headers);
    session(&user, lang)?;
    let body = object(&bytes, lang)?;
    let upload_id = body.get("upload_id").and_then(Value::as_str).unwrap_or("");
    let (entry, inflight_guard) = match api.uploads.acquire_inflight(upload_id, user.uid) {
        Ok(pair) => pair,
        Err(AcquireError::NotFound) => {
            return Err(error(
                StatusCode::NOT_FOUND,
                lang,
                "api.backup_file_no_longer_here",
            ));
        }
        Err(AcquireError::Busy(entry)) => {
            let wid_val = body.get("worker_id");
            let wid_opt = wid_val.and_then(|v| (!v.is_boolean()).then(|| v.as_i64()).flatten());
            let sha_prefix = &entry.sha256[..entry.sha256.len().min(16)];
            let target = format!(
                "{}|worker {}|{}",
                entry.slug,
                worker_id_display(wid_val),
                sha_prefix
            );
            crate::net_earnings_routes::audit_done(
                api.store(),
                Some(&user),
                "restore",
                &target,
                "refused",
                wid_opt,
                "A backup is already being restored. Wait for that restore to end, then try again.",
            );
            return Err(error(StatusCode::CONFLICT, lang, "api.restore_in_flight"));
        }
    };
    let peer_addr = peer.map(|ci| ci.0.0);
    crate::detached::spawn(restore_inner(
        api,
        user,
        peer_addr,
        headers,
        body,
        entry,
        inflight_guard,
        lang,
    ))
    .await
    .map_err(internal)?
}

#[allow(clippy::too_many_arguments)]
async fn restore_inner(
    api: Shared,
    user: Principal,
    peer_addr: Option<SocketAddr>,
    headers: HeaderMap,
    body: Value,
    entry: UploadEntry,
    _inflight_guard: InflightGuard,
    lang: &'static str,
) -> Reply {
    let store = api.store();
    let wid_val = body.get("worker_id");
    let wid_opt = wid_val.and_then(|v| (!v.is_boolean()).then(|| v.as_i64()).flatten());
    let sha_prefix = &entry.sha256[..entry.sha256.len().min(16)];
    let target = format!(
        "{}|worker {}|{}",
        entry.slug,
        worker_id_display(wid_val),
        sha_prefix
    );
    let mut consumed = false;

    let outcome = restore_execute(
        &api,
        &user,
        peer_addr,
        &headers,
        &body,
        &entry,
        &target,
        lang,
        &mut consumed,
    )
    .await;

    if consumed {
        api.uploads.forget(&entry.id);
    }

    match outcome {
        Ok(resp) => Ok(Json(resp)),
        Err(err) => {
            let is_step_up = err
                .error_code()
                .is_some_and(|code| STEP_UP_ERRORS.contains(&code));
            if !is_step_up {
                let audit_outcome = if consumed { "failed" } else { "refused" };
                let msg = match &err.detail {
                    Value::String(s) => s.as_str(),
                    Value::Object(m) => m.get("message").and_then(Value::as_str).unwrap_or(""),
                    _ => "",
                };
                let truncated: String = msg.chars().take(300).collect();
                crate::net_earnings_routes::audit_done(
                    store,
                    Some(&user),
                    "restore",
                    &target,
                    audit_outcome,
                    wid_opt,
                    &truncated,
                );
            }
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn restore_execute(
    api: &Shared,
    user: &Principal,
    peer_addr: Option<SocketAddr>,
    headers: &HeaderMap,
    body: &Value,
    entry: &UploadEntry,
    target: &str,
    lang: &'static str,
    consumed: &mut bool,
) -> Result<Value, ApiError> {
    let store = api.store();
    let worker_id = body
        .get("worker_id")
        .and_then(|v| (!v.is_boolean()).then(|| v.as_i64()).flatten())
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, lang, "api.worker_id_must_number"))?;

    let (preview, origin) = restore_preview_with_origin(store, Tr(lang), &entry.id, entry)
        .map_err(|_| internal("restore preview failed"))?;

    let workers = preview
        .get("workers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let box_info = workers
        .iter()
        .find(|w| w.get("id").and_then(Value::as_i64) == Some(worker_id))
        .ok_or_else(|| error(StatusCode::NOT_FOUND, lang, "api.no_such_worker_cannot_run"))?;

    let live_ids: Vec<i64> = preview
        .get("live_ids")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let live_on: Vec<&str> = preview
        .get("live_on")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let elsewhere: Vec<&str> = live_ids
        .iter()
        .zip(live_on.iter())
        .filter(|(id, _)| **id != worker_id)
        .map(|(_, name)| *name)
        .collect();
    if !elsewhere.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                lang,
                "api.backup_s_identity_already_runs",
                json!({"elsewhere": elsewhere.join(", ")}),
            ),
        ));
    }

    let box_name = box_info.get("name").and_then(Value::as_str).unwrap_or("");
    let box_ok = box_info.get("ok").and_then(Value::as_bool) == Some(true);
    if !box_ok {
        let why = box_info.get("why").and_then(Value::as_str).unwrap_or("");
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                lang,
                "api.cannot_restore",
                json!({"name": box_name, "why": why}),
            ),
        ));
    }

    let box_plain_http = box_info.get("plain_http").and_then(Value::as_bool) == Some(true);
    let allow_plain_http = body.get("allow_plain_http") == Some(&Value::Bool(true));
    if box_plain_http && !allow_plain_http {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            json!({
                "error": "restore_plain_http",
                "message": tr(
                    lang,
                    "api.reached_over_plain_http_passphrase",
                    json!({"name": box_name}),
                ),
            }),
        ));
    }

    let service_name = preview
        .get("service")
        .and_then(Value::as_str)
        .unwrap_or(&entry.slug);
    let known = preview.get("known").and_then(Value::as_bool) == Some(true);
    if !known {
        let typed = body
            .get("confirm_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if typed != service_name.to_lowercase() && typed != entry.slug.to_lowercase() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "restore_confirm_required",
                    "message": tr(
                        lang,
                        "api.cashpilot_did_not_make_file",
                        json!({"service": service_name}),
                    ),
                }),
            ));
        }
    }

    let passphrase = body
        .get("passphrase")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            error(
                StatusCode::BAD_REQUEST,
                lang,
                "api.enter_passphrase_backup_made",
            )
        })?;

    let password = body
        .get("step_up_password")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::FORBIDDEN,
                json!({
                    "error": "step_up_required",
                    "message": tr(
                        lang,
                        "api.restoring_puts_node_identity_wallet",
                        json!({"service": service_name, "name": box_name}),
                    ),
                }),
            )
        })?;

    let ip =
        client_ip(headers, peer_addr, api.auth.trusted_proxy).unwrap_or_else(|| "unknown".into());
    crate::worker_proxy::verify_owner_step_up_password(
        &api.auth,
        Some(user),
        password,
        ACTION_RESTORE,
        target,
        &ip,
        lang,
    )
    .await?;

    *consumed = true;

    let bundle = api.uploads.read_verified(entry).map_err(|e| match e {
        ReadUploadError::Changed => error(
            StatusCode::CONFLICT,
            lang,
            "api.uploaded_file_changed_disk_choose",
        ),
    })?;
    let pending_id = record_backup_pending(
        store,
        &entry.slug,
        worker_id,
        &entry.sha256,
        origin.as_deref(),
    )?;
    let bundle_b64 = STANDARD.encode(&bundle);
    drop(bundle);

    let input = RestoreWorkerInput {
        sha256: entry.sha256.clone(),
        bundle_b64,
        passphrase: passphrase.to_owned(),
        allow_plain_http,
    };

    let worker_result = restore_deploy(
        store,
        api.auth.bearer.fleet.as_ref(),
        &entry.slug,
        worker_id,
        input,
        lang,
    )
    .await;

    let outcome = match worker_result {
        Ok(o) => o,
        Err(rw_err) => {
            let answered = rw_err.answered;
            let refused = !rw_err.err.outcome_unknown && !answered;
            if answered || refused {
                let landed = backup_origin(worker_id, rw_err.state_id.as_deref());
                let _ = settle_backup_row(store, pending_id, answered, landed.as_deref());
            }
            return Err(rw_err.err);
        }
    };

    let landed = backup_origin(worker_id, outcome.state_id.as_deref());
    match settle_backup_row(store, pending_id, true, landed.as_deref()) {
        Ok(()) => match backup_records(store, &entry.sha256, None, &BTreeSet::new()) {
            Ok(rows) => {
                for row in rows {
                    if row.source == "pending"
                        && row.worker_id == worker_id
                        && row.id != pending_id
                        && let Err(err) = settle_backup_row(store, row.id, false, None)
                    {
                        eprintln!(
                            "Could not record the restore of {} on worker {}: status {}",
                            entry.slug, worker_id, err.status
                        );
                    }
                }
            }
            Err(_) => {
                eprintln!(
                    "Could not record the restore of {} on worker {}",
                    entry.slug, worker_id
                );
            }
        },
        Err(err) => {
            eprintln!(
                "Could not record the restore of {} on worker {}: status {}",
                entry.slug, worker_id, err.status
            );
        }
    }

    let restored = &outcome.restored;
    let files_str = match restored.get("files") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => "None".to_owned(),
    };
    let started = restored.get("started").and_then(Value::as_bool) == Some(true);
    let mut audit_detail = format!(
        "{files_str} files; {}",
        if started {
            "started"
        } else {
            "waits for the LAN fence"
        }
    );
    if box_plain_http {
        audit_detail.push_str("; passphrase sent over plain HTTP, as the owner accepted");
    }
    crate::net_earnings_routes::audit_done(
        store,
        Some(user),
        "restore",
        target,
        "restored",
        Some(worker_id),
        &audit_detail,
    );

    let mut out = serde_json::Map::new();
    out.insert("status".into(), Value::String("restored".to_owned()));
    out.insert("service".into(), Value::String(service_name.to_owned()));
    out.insert("worker".into(), Value::String(box_name.to_owned()));
    if let Some(obj) = restored.as_object() {
        for (k, v) in obj {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

pub(super) async fn reveal(
    State(api): State<Shared>,
    Path(slug): Path<String>,
    Extension(user): Extension<Principal>,
    uri: Uri,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    crate::detached::spawn(reveal_inner(
        api,
        slug,
        user,
        uri,
        peer.map(|ci| ci.0.0),
        headers,
        bytes,
    ))
    .await
    .map_err(internal)?
}
async fn reveal_inner(
    api: Shared,
    slug: String,
    user: Principal,
    uri: Uri,
    peer_addr: Option<SocketAddr>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let lang = resolve_locale(&headers);
    let mut errs = Vec::new();
    let wid = collect_422(query_id(&uri), &mut errs)?.flatten();
    let body = collect_422(
        model(&headers, &bytes, true, &[Field::String("step_up_password")]),
        &mut errs,
    )?;
    if !errs.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(errs),
        ));
    }
    let body = body.expect("validated body");
    crate::worker_proxy::validate_slug(&slug, lang)?;
    session(&user, lang)?;
    let seed = load_catalog().get(&slug).is_some_and(|s| {
        rows(&s.data()["docker"]["env"])
            .iter()
            .any(|e| e["seed_file"].is_object() && text(&e["key"]).is_some())
    });
    if !seed {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            tr(lang, "api.keeps_no_wallet_seed", json!({"slug":slug})),
        ));
    }
    let store = api.store();
    let id = crate::worker_proxy::resolve_worker_id_for(store, wid, lang)?;
    let worker = load_worker(store, id)
        .filter(|w| w.features().iter().any(|v| v == "wallet_seed_file"))
        .ok_or_else(|| error(StatusCode::CONFLICT, lang, "api.worker_too_old_keep_seed"))?;
    let limit = || {
        error(
            StatusCode::TOO_MANY_REQUESTS,
            lang,
            "api.too_many_seed_reveals_try",
        )
    };
    {
        let mut history = api.reveals.lock().unwrap();
        let recent = history.entry(user.username.clone()).or_default();
        recent.retain(|t| t.elapsed() < Duration::from_secs(3600));
        if recent.len() >= 5 {
            return Err(limit());
        }
    }
    let Some(pw) = text(&body["step_up_password"]) else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            json!({"error":"step_up_required","message":tr(lang,"api.whoever_sees_seed_phrase_can",Value::Null)}),
        ));
    };
    let ip =
        client_ip(&headers, peer_addr, api.auth.trusted_proxy).unwrap_or_else(|| "unknown".into());
    crate::worker_proxy::verify_owner_step_up_password(
        &api.auth,
        Some(&user),
        pw,
        REVEAL,
        &format!("{slug}|{id}"),
        &ip,
        lang,
    )
    .await?;
    {
        let mut history = api.reveals.lock().unwrap();
        let recent = history.entry(user.username.clone()).or_default();
        if recent.len() >= 5 {
            return Err(limit());
        }
        recent.push(Instant::now());
    }
    let token = crate::worker_proxy::sign_for_worker_for(
        store,
        id,
        REVEAL,
        &format!("{slug}|{}", worker.client_id),
        lang,
    )?;
    let result = proxy_to_worker(
        store,
        api.auth.bearer.fleet.as_ref(),
        id,
        Method::POST,
        &format!("/api/containers/{slug}/wallet-seed"),
        None,
        None,
        Some(&[(APPROVAL_HEADER.into(), token)]),
        lang,
        Duration::from_secs(30),
    )
    .await?;
    let phrase = text(&result["phrase"]).ok_or_else(|| {
        error(
            StatusCode::BAD_GATEWAY,
            lang,
            "api.worker_did_not_return_seed",
        )
    })?;
    crate::worker_proxy::audit(
        store,
        Some(&user),
        "wallet_seed_reveal",
        &slug,
        "revealed",
        Some(id),
        "",
    )?;
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"phrase":phrase})),
    )
        .into_response())
}

pub(super) async fn export(
    api: State<Shared>,
    slug: Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    crate::detached::spawn(export_inner(api, slug, headers, bytes))
        .await
        .unwrap_or_else(|_| Err(internal("task panicked")))
}

async fn export_inner(
    State(api): State<Shared>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let lang = resolve_locale(&headers);
    crate::worker_proxy::validate_slug(&slug, lang)?;
    let body = object(&bytes, lang)?;
    let bad = |key| error(StatusCode::BAD_REQUEST, lang, key);
    if ["passphrase", "recipient_public_key"]
        .iter()
        .any(|k| !body[k].is_null() && !body[k].is_string())
    {
        return Err(bad("api.passphrase_public_key_must_text"));
    }
    let payload = match (
        text(&body["passphrase"]),
        text(&body["recipient_public_key"]),
    ) {
        (Some(p), None) => {
            let digest = Sha256::digest(p.as_bytes());
            let repeat = body["passphrase_repeat"].as_str().unwrap_or_default();
            if !constant_time_eq(&digest, &Sha256::digest(repeat.as_bytes())) {
                return Err(bad("api.two_passphrases_differ_type_again"));
            }
            json!({"passphrase":p})
        }
        (None, Some(key)) => json!({"recipient_public_key":key}),
        _ => return Err(bad("api.give_either_passphrase_recipient_public")),
    };
    if !load_catalog().get(&slug).is_some_and(|s| {
        rows(&s.data()["docker"]["critical_volumes"])
            .iter()
            .any(|v| text(&v["target"]).is_some())
    }) {
        return Err(error(
            StatusCode::NOT_FOUND,
            lang,
            "api.service_keeps_no_irreplaceable_state",
        ));
    }
    let id = body["worker_id"]
        .as_i64()
        .ok_or_else(|| bad("api.worker_id_must_number"))?;
    let worker = load_worker(api.store(), id)
        .filter(|w| {
            !w.is_android()
                && inventory(w)
                    .iter()
                    .any(|c| c["slug"] == slug && c["status"] != "missing")
        })
        .ok_or_else(|| error(StatusCode::NOT_FOUND, lang, "api.box_does_not_run_service"))?;
    let old = || error(StatusCode::CONFLICT, lang, "api.backup_worker_too_old");
    if !worker.features().iter().any(|v| v == "state_backup") {
        return Err(old());
    }
    let result = api
        .call(
            id,
            Method::POST,
            &format!("/api/containers/{slug}/backup"),
            Some(&payload),
            lang,
            180,
        )
        .await
        .map_err(|e| {
            if e.status == StatusCode::NOT_FOUND {
                old()
            } else {
                e
            }
        })?;
    let bundle = text(&result["bundle_b64"]).ok_or_else(|| {
        error(
            StatusCode::BAD_GATEWAY,
            lang,
            "api.worker_answered_without_backup",
        )
    })?;
    let archived = text(&result["state_id"]);
    let containers = decoded(&worker.containers_raw);
    let fingerprint = archived.or_else(|| {
        rows(&containers)
            .iter()
            .rev()
            .filter(|c| c["slug"] == slug)
            .find_map(|c| text(&c["state_id"]))
    });
    api.store().with_connection(|c|c.execute("INSERT INTO state_backups(slug,worker_id,state_id,method,confirmed_at)
        VALUES(?,?,?,'export',datetime('now')) ON CONFLICT(slug,worker_id) DO UPDATE SET state_id=excluded.state_id,method=excluded.method,confirmed_at=excluded.confirmed_at",
        rusqlite::params![slug,id,fingerprint])).map_err(internal)?;
    // The ledger is best effort and independent of the successful confirmation.
    if let Ok(bytes) = STANDARD.decode(bundle) {
        let digest = hex::encode(Sha256::digest(bytes));
        let _ = record_backup(api.store(), &slug, id, archived, &digest);
    }
    let safe = regex::Regex::new("[^A-Za-z0-9._-]+")
        .unwrap()
        .replace_all(&worker.name, "-");
    let name = safe.trim_matches('-');
    let name = if name.is_empty() {
        id.to_string()
    } else {
        name.to_owned()
    };
    let day = chrono::Utc::now().format("%Y%m%d").to_string();
    Ok(Json(
        json!({"filename":format!("cashpilot-{slug}-{name}-{day}.cpbackup"),"bundle_b64":bundle,"bytes":result["bytes"],"targets":rows(&result["targets"])}),
    ))
}

pub(super) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    #[allow(deprecated)]
    ring::constant_time::verify_slices_are_equal(a, b).is_ok()
}

fn record_backup(
    store: &ServerStore,
    slug: &str,
    id: i64,
    archived: Option<&str>,
    digest: &str,
) -> Result<(), ApiError> {
    let encrypted = store.fernet().encrypt_value(digest).map_err(internal)?;
    let here = archived
        .filter(|s| !s.contains(':') && !s.contains(char::is_whitespace))
        .map(|s| format!("state:{id}:{s}"));
    let mut salt = [0; 8];
    SystemRandom::new().fill(&mut salt).map_err(internal)?;
    store.with_connection(|c|->rusqlite::Result<()>{
        let mut stmt=c.prepare("SELECT worker_id,name FROM device_identities WHERE kind='backup' AND slug=? ORDER BY id")?;
        let history=stmt.query_map([slug],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?)))?;
        let mut lineage=None;
        for row in history{
            let (wid,name)=row?;
            let mut parts=name.split(' ');
            let Some(origin)=parts.next().filter(|s|s.starts_with("state:")) else{continue};
            let at=parts.next().filter(|s|s.starts_with("state:")&&parts.next().is_none());
            if here.is_some()&&at==here.as_deref(){lineage=Some(origin.to_owned());break}
            if wid==id{lineage=(at.is_none()||here.is_none()).then(||origin.to_owned());}
        }
        let origin=lineage.or_else(||here.clone()).unwrap_or_else(||format!("state:{id}:file:{}",hex::encode(salt)));
        let name=if let Some(at)=here{format!("{origin} {at}")}else{origin};
        c.execute("INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) VALUES(?,?,'1','backup',?,?,'export')",rusqlite::params![slug,id,name,encrypted])?;
        Ok(())
    }).map_err(internal)
}

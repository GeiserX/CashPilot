use super::*;
use crate::worker_proxy::APPROVAL_HEADER;
use axum::extract::ConnectInfo;
use base64::{Engine, engine::general_purpose::STANDARD};
use cashpilot_server_auth::Role;
use cashpilot_server_auth::client_ip;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;

const REVEAL: &str = "reveal-wallet-seed";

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

pub(super) async fn restore(
    Extension(user): Extension<Principal>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let lang = resolve_locale(&headers);
    session(&user, lang)?;
    object(&bytes, lang)?;
    // `identities_routes.rs` holds `UploadSlots` (header metadata and hash, not the file bytes),
    // and `/api/restore` does not read it yet, so an upload is followed by "no longer here"
    // and its slot stays used for up to 15 minutes.
    Err(error(
        StatusCode::NOT_FOUND,
        lang,
        "api.backup_file_no_longer_here",
    ))
}

pub(super) async fn reveal(
    State(api): State<Shared>,
    Path(slug): Path<String>,
    Extension(user): Extension<Principal>,
    Extension(WorkerId(wid)): Extension<WorkerId>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    crate::detached::spawn(reveal_inner(
        api,
        slug,
        user,
        wid,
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
    wid: Option<i64>,
    peer_addr: Option<SocketAddr>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let lang = resolve_locale(&headers);
    crate::worker_proxy::validate_slug(&slug, lang)?;
    session(&user, lang)?;
    let body = model(&headers, &bytes, true, &[Field::String("step_up_password")])?;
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

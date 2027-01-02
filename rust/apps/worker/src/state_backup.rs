//! `POST /api/containers/{slug}/backup` (`app/worker_api.py:3709`) and
//! `POST /api/containers/{slug}/backup/verify` (`:3762`): read a service's critical mounts
//! (`orchestrator.read_critical_state`), check them by the restore's rules
//! (`state_backup.split_archives`), and seal or verify them with `cashpilot_backup`, the
//! `.cpbackup` format 3.x and Desktop share. Encryption happens here, so only ciphertext
//! leaves the worker.

use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{
    Engine as _, alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD},
};
use cashpilot_backup::{OpenCredential, RecipientPrivateKey, SealTarget};
use cashpilot_worker_runtime::DockerError;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    guards::{self, Lookup, Work},
    i18n::t,
    lenient,
    state::WorkerState,
    tar::{self, Kind, Member},
};

/// The largest export (`orchestrator.MAX_BACKUP_BYTES`).
pub const MAX_BACKUP_BYTES: usize = 64 * 1024 * 1024;
/// The largest restore request read (`worker_api.MAX_RESTORE_BODY`): a bundle of the largest
/// export in base64, plus the deploy spec. Backup verify takes the same bundle, so it shares
/// the cap.
pub const MAX_RESTORE_BODY: usize = (MAX_BACKUP_BYTES + 1024 * 1024) * 4 / 3 + 256 * 1024;
/// The most file data a restore unpacks (`state_backup.MAX_ARCHIVE_BYTES`).
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// The most entries a restore accepts (`state_backup.MAX_ARCHIVE_ENTRIES`).
const MAX_ARCHIVE_ENTRIES: usize = 20_000;
/// The PAX records a restore accepts (`state_backup._PAX_FIELDS`).
const PAX_FIELDS: [&str; 11] = [
    "path",
    "linkpath",
    "size",
    "uid",
    "gid",
    "uname",
    "gname",
    "mtime",
    "atime",
    "ctime",
    "hdrcharset",
];
const LABEL_STATE_CREATED: &str = "cashpilot.state-created";
const NOT_BUNDLE: &str = "Not a CashPilotClub backup bundle.";
const COULD_NOT_READ: &str = "Could not read the data this service keeps on disk";

type Reply = (StatusCode, Json<Value>);

fn detail(status: StatusCode, detail: impl Into<Value>) -> Reply {
    (status, Json(json!({"detail": detail.into()})))
}

/// `base64.b64decode(s, validate=True)`: the strict alphabet, padding required, any trailing bits.
fn b64decode(text: &str) -> Option<Vec<u8>> {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
    );
    LENIENT.decode(text).ok()
}

/// Python's `repr` of a JSON value, as `f"{value!r}"` shows it.
fn py_repr(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".into(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.into(),
        Some(Value::String(s)) => format!("'{s}'"),
        Some(other) => other.to_string(),
    }
}

/// `state_backup.read_header`: the authenticated header, checked only for its magic and version.
pub(crate) fn read_header(bundle: &[u8]) -> Result<Map<String, Value>, String> {
    let len = bundle
        .get(..4)
        .map(|b| u32::from_be_bytes(b.try_into().expect("four bytes")) as usize)
        .ok_or(NOT_BUNDLE)?;
    if len == 0 || bundle.len() < 4 + len {
        return Err(NOT_BUNDLE.into());
    }
    let header: Map<String, Value> =
        serde_json::from_slice(&bundle[4..4 + len]).map_err(|_| NOT_BUNDLE)?;
    if header.get("magic").and_then(Value::as_str) != Some("CASHPILOT-BACKUP") {
        return Err(NOT_BUNDLE.into());
    }
    if header.get("version").and_then(Value::as_f64) != Some(1.0) {
        return Err(format!(
            "Unsupported bundle version {}.",
            py_repr(header.get("version"))
        ));
    }
    Ok(header)
}

fn is_hex_of(text: &str, bytes: usize) -> bool {
    let compact: String = text.split_whitespace().collect();
    compact.len() == bytes * 2 && compact.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `state_backup.open_bundle` with its 3.x error texts.
pub(crate) fn open_bundle(
    bundle: &[u8],
    passphrase: Option<&str>,
    recipient_private_key: Option<&str>,
) -> Result<Vec<u8>, String> {
    let header = read_header(bundle)?;
    let field = |k: &str| header.get(k).and_then(Value::as_str);
    if !field("salt").is_some_and(|s| s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || !field("nonce")
            .is_some_and(|s| s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("Bundle header is malformed.".into());
    }
    let opened = match field("mode") {
        Some("passphrase") => {
            let Some(pass) = passphrase.filter(|p| !p.is_empty()) else {
                return Err("This bundle needs the passphrase it was created with.".into());
            };
            cashpilot_backup::open_bundle(bundle, OpenCredential::Passphrase(pass))
        }
        Some("recipient") => {
            let Some(raw) = recipient_private_key.filter(|k| !k.is_empty()) else {
                return Err(
                    "This bundle needs the private key matching the recipient it was created for."
                        .into(),
                );
            };
            let compact: String = raw.split_whitespace().collect();
            let key = RecipientPrivateKey::from_hex(&compact).ok();
            match key {
                Some(key) if field("ephemeral_public_key").is_some_and(|e| is_hex_of(e, 32)) => {
                    cashpilot_backup::open_bundle(bundle, OpenCredential::RecipientPrivateKey(&key))
                }
                _ => {
                    return Err(
                        "Bundle header is malformed, or the private key is not valid X25519."
                            .into(),
                    );
                }
            }
        }
        _ => {
            return Err(format!(
                "Unknown bundle mode {}.",
                py_repr(header.get("mode"))
            ));
        }
    };
    opened.map_err(|err| match err {
        cashpilot_backup::BackupError::ChecksumMismatch => {
            "Bundle decrypted but its contents do not match the recorded checksum.".into()
        }
        cashpilot_backup::BackupError::InvalidKey(_) => {
            "Bundle's ephemeral public key is not a usable X25519 point, so it cannot be opened."
                .into()
        }
        cashpilot_backup::BackupError::MalformedHeader(_) => "Bundle header is malformed.".into(),
        _ => "Could not decrypt this bundle. Either the passphrase or key is wrong, or the file has been altered. There is no recovery path — that is the point of the design.".into(),
    })
}

fn clean(name: &str) -> String {
    name.split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Python's `repr` of a member name or link target.
fn quote(text: &str) -> String {
    crate::guards::py_repr(text)
}

/// `state_backup._unsafe_member`: which rule refuses `member`, or `None`.
fn unsafe_member(
    member: &Member,
    links: &BTreeSet<String>,
    files: &BTreeSet<String>,
    seen: &BTreeSet<String>,
) -> Option<String> {
    let name = &member.name;
    let q = quote(name);
    if let Some(bad) = name
        .chars()
        .chain(member.linkname.chars())
        .find(|c| (*c as u32) < 0x20 || *c as u32 == 0x7f)
    {
        return Some(format!(
            "{q} has the control character {} in its name or link target",
            quote(&bad.to_string())
        ));
    }
    if member.uid < 0 || member.gid < 0 {
        return Some(format!("{q} has a negative owner id"));
    }
    if !member.mtime.is_finite() || member.mtime.abs() >= 1e10 {
        return Some(format!("{q} has an invalid modification time"));
    }
    if member.kind == Kind::Sparse {
        return Some(format!(
            "{q} is a sparse file (refused: a few bytes in the file unpack to gigabytes)"
        ));
    }
    if let Some(extra) = member
        .pax
        .keys()
        .find(|k| !PAX_FIELDS.contains(&k.as_str()))
    {
        let short: String = extra.chars().take(80).collect();
        return Some(format!(
            "{q} carries the extended record {} (refused: only names, sizes, owners, modes and times are restored, never extended attributes such as file capabilities)",
            quote(&short)
        ));
    }
    if member.kind == Kind::Other {
        return Some(format!(
            "{q} is a device, pipe or other special entry, not a file, folder or link"
        ));
    }
    if name.starts_with(['/', '\\']) {
        return Some(format!("{q} is an absolute path"));
    }
    let parts: Vec<&str> = name
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return Some(format!("{q} leaves its folder"));
    }
    for depth in 1..parts.len() {
        if links.contains(&parts[..depth].join("/")) {
            return Some(format!("{q} is written through a link"));
        }
    }
    if seen.contains(&parts.join("/")) {
        return Some(format!("{q} appears twice (each path may appear once)"));
    }
    if matches!(member.kind, Kind::Symlink | Kind::Hardlink) {
        let target = &member.linkname;
        if target.is_empty()
            || target.starts_with(['/', '\\'])
            || target.split('/').any(|p| p == "..")
        {
            return Some(format!(
                "{q} links to {}, outside its folder",
                quote(target)
            ));
        }
        if member.kind == Kind::Hardlink {
            let cleaned = clean(target);
            if !files.contains(&cleaned) || cleaned.split('/').next() != Some(parts[0]) {
                return Some(format!(
                    "{q} hard-links to {}, which is not a file earlier in the same folder",
                    quote(target)
                ));
            }
        }
    }
    None
}

/// `state_backup.split_archives`'s checks: every entry the restore would refuse, refused now.
/// Returns each accepted entry's `(clean_name, kind_char, size)` so the restore route can
/// verify that both tar parsers agree on every entry before touching Docker.
pub fn check_archives(payload: &[u8]) -> Result<Vec<(String, char, u64)>, String> {
    let (mut links, mut files, mut seen) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut entries = Vec::new();
    let mut total: u64 = 0;
    let mut count: usize = 0;
    tar::each_member(
        payload,
        true,
        |mut member| {
            count += 1;
            if count > MAX_ARCHIVE_ENTRIES {
                return Err(format!(
                    "The backup holds more than {MAX_ARCHIVE_ENTRIES} entries and was not restored (entry cap). That is a data folder, not an identity: back it up at the disk level."
                ));
            }
            if member.after_global {
                return Err("The backup holds an unsafe entry and was not restored: the archive carries a PAX global header (refused: it would apply its records to every entry after it).".into());
            }
            if let Some(rest) = member.name.strip_prefix("./") {
                member.name = rest.to_owned();
            }
            if let Some(why) = unsafe_member(&member, &links, &files, &seen) {
                return Err(format!(
                    "The backup holds an unsafe entry and was not restored: {why}."
                ));
            }
            let name = clean(&member.name);
            seen.insert(name.clone());
            match member.kind {
                Kind::File => {
                    total += member.size;
                    if total > MAX_ARCHIVE_BYTES {
                        return Err(format!(
                            "The backup unpacks to more than {} MB and was not restored (size cap). No export is that large.",
                            MAX_ARCHIVE_BYTES / (1024 * 1024)
                        ));
                    }
                    tar::data(payload, &member)
                        .map_err(|e| format!("The backup's archive is damaged: {}", e.0))?;
                    files.insert(name.clone());
                    entries.push((name, '0', member.size));
                }
                Kind::Dir => {
                    entries.push((name, '5', 0));
                }
                Kind::Symlink => {
                    links.insert(name.clone());
                    entries.push((name, '2', 0));
                }
                Kind::Hardlink => {
                    links.insert(name.clone());
                    entries.push((name, '1', 0));
                }
                _ => {}
            }
            Ok(())
        },
        |e| format!("The backup's archive is damaged: {}", e.0),
    )?;
    Ok(entries)
}

/// Why `read_critical_state` refused, with the status 3.x answers.
type Refusal = Response;

fn refusal(status: StatusCode, text: impl Into<Value>) -> Refusal {
    detail(status, text).into_response()
}

/// `orchestrator._refuse_mid_restore(slug, "backup")`, from the restore record and helper
/// [`guards`] reads. The backup route answers a Docker error here as any other failed read
/// (`worker.could_not_read_service_s`), not as the start and deploy routes do.
async fn refuse_mid_restore(state: &WorkerState, slug: &str) -> Result<(), Refusal> {
    let params = json!({"slug": slug, "action": "backup"});
    if guards::is_restoring(state, slug) {
        return Err(refusal(
            StatusCode::CONFLICT,
            t("err.orchestrator.restore_running_box_not_try", params),
        ));
    }
    let marked = match guards::restore_marks_set(state) {
        Ok(marks) => marks.contains(slug),
        Err(err) => {
            eprintln!("Could not read the record of restores that did not finish: {err}");
            return Err(refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                t("err.orchestrator.worker_could_not_read_record", params),
            ));
        }
    };
    let helper = if marked {
        None
    } else {
        guards::restore_helper(state, slug)
            .await
            .map_err(|_| refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ))?
    };
    if marked || helper.is_some() {
        return Err(refusal(
            StatusCode::CONFLICT,
            t("err.orchestrator.restore_did_not_finish_data", params),
        ));
    }
    Ok(())
}

/// `orchestrator.state_id`: where the state lives, never what it holds.
pub(crate) async fn state_id(
    state: &WorkerState,
    container: &Value,
    targets: &[String],
) -> Option<String> {
    let mounts: std::collections::HashMap<String, &Value> = container["Mounts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|m| m.is_object())
        .map(|m| {
            (
                m["Destination"]
                    .as_str()
                    .unwrap_or("")
                    .trim_end_matches('/')
                    .to_owned(),
                m,
            )
        })
        .collect();
    let mut sorted: Vec<String> = targets
        .iter()
        .map(|t| t.trim_end_matches('/').to_owned())
        .collect();
    sorted.sort();
    let mut parts = Vec::new();
    for target in sorted {
        let Some(mount) = mounts.get(&target) else {
            parts.push(format!("{target}|container|{}", guards::id_of(container)));
            continue;
        };
        let kind = mount["Type"].as_str().unwrap_or("");
        if kind == "volume" {
            let name = mount["Name"].as_str().unwrap_or("");
            let attrs = state.docker.inspect_volume(name).await.ok()?;
            let created = attrs["Labels"][LABEL_STATE_CREATED]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| attrs["CreatedAt"].as_str())
                .unwrap_or("");
            parts.push(format!("{target}|volume|{name}|{created}"));
        } else {
            parts.push(format!(
                "{target}|{kind}|{}",
                mount["Source"].as_str().unwrap_or("")
            ));
        }
    }
    Some(hex::encode(Sha256::digest(parts.join("\n").as_bytes()))[..16].to_owned())
}

struct CancelOnDrop(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// `orchestrator.read_critical_state`: `(tar bytes, targets, state_id)`, the container paused
/// while it is read and unpaused on every path — including when the HTTP client disconnects
/// mid-read. The slug claim and route lock stay held inside the spawned task until unpause
/// completes.
async fn read_critical_state(
    state: &Arc<WorkerState>,
    slug: &str,
) -> Result<(Vec<u8>, Vec<String>, Option<String>), Refusal> {
    let held = guards::claim_slug(state, slug, Work::Operating, "backup")?;
    let targets: Vec<String> = guards::critical_volume_targets(state, slug)
        .map(|found| found.into_keys().collect())
        .unwrap_or_default();
    if targets.is_empty() {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            format!(
                "{slug} declares no critical_volumes, so there is no irreplaceable state to export. Adding a backup for a service whose state is re-downloadable would teach a false habit."
            ),
        ));
    }
    refuse_mid_restore(state, slug).await?;
    let route = guards::route_lock(state, slug);
    let Ok(route_guard) = route.try_lock_owned() else {
        return Err(refusal(
            StatusCode::CONFLICT,
            format!(
                "A deploy of {slug} is running, so it was not read for a backup. Try again once the deploy has finished."
            ),
        ));
    };

    if state.is_shutting_down() {
        return Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
    }
    let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let mut cancel_guard = CancelOnDrop(Some(cancel_tx));
    let cleanup_guard = state.register_cleanup_task(slug);
    let mut shutdown_rx = state.shutdown_rx();
    let state = state.clone();
    let slug = slug.to_owned();

    let locale = crate::i18n::current_locale();
    let handle = tokio::spawn(crate::i18n::with_locale(locale, async move {
        let _cleanup = cleanup_guard;
        let _held = held;
        let _route = route_guard;
        if cancel_rx.try_recv().is_ok() || *shutdown_rx.borrow() {
            return Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
        }
        let container = match guards::find_container(&state, &slug, 1).await {
            Ok(c) => c,
            Err(Lookup::Missing(msg)) => return Err(refusal(StatusCode::BAD_REQUEST, msg)),
            Err(Lookup::Docker(_)) => {
                return Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
            }
        };
        _cleanup.set_container_name(&guards::name_of(&container));
        if cancel_rx.try_recv().is_ok() || *shutdown_rx.borrow() {
            return Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
        }
        let cid = guards::id_of(&container).to_owned();
        let was_running = guards::status_of(&container) == "running";
        if was_running {
            let cname = guards::name_of(&container);
            _cleanup.set_pause_active(true);
            if let Err(err) = state.docker.pause_container(&cid).await {
                if matches!(
                    err,
                    DockerError::NotFound(_)
                        | DockerError::Api {
                            status: 400..=499,
                            ..
                        }
                ) {
                    _cleanup.set_pause_active(false);
                } else {
                    eprintln!(
                        "WARNING: pause of {cname} had an unknown outcome ({err}); attempting unpause in case Docker paused it"
                    );
                    if let Err(uerr) = state.docker.unpause_container(&cid).await {
                        eprintln!(
                            "CRITICAL: {slug} may still be PAUSED after pause failure ({err}) and unpause failed ({uerr}): docker unpause {cname}"
                        );
                    } else {
                        _cleanup.set_pause_active(false);
                    }
                }
                return Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
            }
        }
        let mut payload = Vec::new();
        let mut read = Vec::new();
        let mut failure: Option<Refusal> = None;
        let mut cancelled = false;
        for target in &targets {
            let left = MAX_BACKUP_BYTES.saturating_sub(payload.len());
            let read_res = tokio::select! {
                biased;
                _ = &mut cancel_rx => {
                    cancelled = true;
                    break;
                }
                _ = shutdown_rx.wait_for(|stop| *stop) => {
                    cancelled = true;
                    break;
                }
                res = state.docker.get_archive(&cid, target, left) => res,
            };
            match read_res {
                Ok(bytes) => {
                    payload.extend_from_slice(&bytes);
                    read.push(target.clone());
                }
                Err(DockerError::ResponseTooLarge { .. }) => {
                    failure = Some(refusal(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "{slug}'s state is larger than {} MB, too big to export here. That is a data folder, not an identity: Storj and Sia keep their whole storage folder there. Back up {target} at the disk level with your own tools, then use I have a backup.",
                            MAX_BACKUP_BYTES / (1024 * 1024)
                        ),
                    ));
                    break;
                }
                Err(err) => {
                    eprintln!("Backup read failed for {slug}: {err}");
                    failure = Some(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
                    break;
                }
            }
        }
        let fingerprint = if !cancelled && failure.is_none() {
            tokio::select! {
                biased;
                _ = &mut cancel_rx => {
                    cancelled = true;
                    None
                }
                _ = shutdown_rx.wait_for(|stop| *stop) => {
                    cancelled = true;
                    None
                }
                fp = state_id(&state, &container, &targets) => fp,
            }
        } else {
            None
        };
        if was_running {
            if let Err(err) = state.docker.unpause_container(&cid).await {
                eprintln!(
                    "CRITICAL: {slug} is still PAUSED — unpause failed ({err}). It is earning NOTHING until it is unpaused by hand: docker unpause {}",
                    guards::name_of(&container)
                );
                if failure.is_none() {
                    failure = Some(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
                }
            } else {
                _cleanup.set_pause_active(false);
            }
        }
        if cancelled {
            return Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ));
        }
        match failure {
            Some(refusal) => Err(refusal),
            None => Ok((payload, read, fingerprint)),
        }
    }));

    let outcome = handle
        .await
        .unwrap_or_else(|_| Err(refusal(StatusCode::INTERNAL_SERVER_ERROR, COULD_NOT_READ)));
    cancel_guard.0.take();
    outcome
}

fn body_object(body: &[u8], shape: &lenient::JsonShape) -> Result<Map<String, Value>, Response> {
    if body.trim_ascii().is_empty() {
        return Err(
            lenient::validation_error(json!(["body"]), "missing", "Field required").into_response(),
        );
    }
    let parsed = lenient::parse_body(body).map_err(IntoResponse::into_response)?;
    let value =
        lenient::pyjson_to_value_for_shape(&parsed, shape).map_err(IntoResponse::into_response)?;
    let Value::Object(obj) = value else {
        return Err(lenient::validation_error(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        )
        .into_response());
    };
    Ok(obj)
}

fn text<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub async fn api_backup(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    let obj = match body_object(&body, &lenient::BACKUP_SHAPE) {
        Ok(obj) => obj,
        Err(resp) => return resp,
    };
    let (payload, targets, fingerprint) = match read_critical_state(&state, &slug).await {
        Ok(read) => read,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(why) = check_archives(&payload) {
        return detail(StatusCode::BAD_REQUEST, why).into_response();
    }
    let passphrase = text(&obj, "passphrase");
    let recipient = text(&obj, "recipient_public_key");
    let target = match (passphrase, recipient) {
        (Some(p), None) => SealTarget::Passphrase(p),
        (None, Some(r)) => SealTarget::RecipientPublicKeyHex(r),
        _ => {
            return detail(
                StatusCode::BAD_REQUEST,
                "Provide exactly one of a passphrase or a recipient public key.",
            )
            .into_response();
        }
    };
    let compact: String;
    let target = match target {
        SealTarget::RecipientPublicKeyHex(r) => {
            compact = r.split_whitespace().collect();
            SealTarget::RecipientPublicKeyHex(&compact)
        }
        other => other,
    };
    let mut metadata = Map::new();
    metadata.insert("slug".into(), json!(slug));
    metadata.insert("targets".into(), json!(targets));
    metadata.insert("worker".into(), json!(state.worker_name()));
    let sealed = tokio::task::spawn_blocking({
        let payload = payload.clone();
        let target = match target {
            SealTarget::Passphrase(p) => (true, p.to_owned()),
            SealTarget::RecipientPublicKeyHex(r) => (false, r.to_owned()),
        };
        move || {
            let seal_target = if target.0 {
                SealTarget::Passphrase(&target.1)
            } else {
                SealTarget::RecipientPublicKeyHex(&target.1)
            };
            cashpilot_backup::seal(&payload, seal_target, metadata)
        }
    })
    .await;
    let bundle = match sealed {
        Ok(Ok(bundle)) => bundle,
        Ok(Err(err)) => {
            let why = match err {
                cashpilot_backup::BackupError::PassphraseTooShort => {
                    "Passphrase must be at least 12 characters. This is the only thing standing between a stolen bundle and a node identity."
                }
                cashpilot_backup::BackupError::InvalidKey(reason)
                    if reason.contains("low-order") =>
                {
                    "Recipient public key is not a usable X25519 point, so no shared key can be derived."
                }
                cashpilot_backup::BackupError::InvalidKey(_) => {
                    "Recipient public key must be 32 bytes of hex (an X25519 public key)."
                }
                _ => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
                        .into_response();
                }
            };
            return detail(StatusCode::BAD_REQUEST, why).into_response();
        }
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
    };
    Json(json!({
        "slug": slug,
        "targets": targets,
        "bytes": bundle.len(),
        "bundle_b64": STANDARD.encode(&bundle),
        "state_id": fingerprint,
    }))
    .into_response()
}

pub async fn api_backup_verify(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> Response {
    let obj = match body_object(&body, &lenient::VERIFY_SHAPE) {
        Ok(obj) => obj,
        Err(resp) => return resp,
    };
    let raw = obj.get("bundle_b64").and_then(Value::as_str).unwrap_or("");
    let Some(bundle) = b64decode(raw) else {
        return detail(StatusCode::BAD_REQUEST, "Bundle is not valid base64").into_response();
    };
    if read_header(&bundle).is_err() {
        return detail(
            StatusCode::BAD_REQUEST,
            "That file is not a CashPilotClub backup bundle",
        )
        .into_response();
    }
    let (payload, _targets, _state) = match read_critical_state(&state, &slug).await {
        Ok(read) => read,
        Err(refusal) => return refusal.into_response(),
    };
    let passphrase = text(&obj, "passphrase").map(str::to_owned);
    let private = text(&obj, "recipient_private_key").map(str::to_owned);
    let opened = tokio::task::spawn_blocking(move || {
        open_bundle(&bundle, passphrase.as_deref(), private.as_deref())
    })
    .await;
    let restored = match opened {
        Ok(Ok(restored)) => restored,
        Ok(Err(reason)) => {
            return Json(json!({"ok": false, "matches": false, "reason": reason})).into_response();
        }
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
    };
    let live = hex::encode(Sha256::digest(&payload));
    let backup = hex::encode(Sha256::digest(&restored));
    let matches = live == backup;
    Json(json!({
        "ok": true,
        "matches": matches,
        "backup_sha256": backup,
        "live_sha256": live,
        "reason": if matches {
            "This backup matches the state currently on disk."
        } else {
            "This backup opens correctly but no longer matches the live volume — it is out of date."
        },
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tar::write_ustar;

    #[test]
    fn safe_archives_pass_and_each_unsafe_entry_is_named() {
        let ok = write_ustar(&[
            ("anon", Kind::Dir, b"", "", 0o700),
            ("anon/keys", Kind::File, b"k", "", 0o600),
            ("anon/alias", Kind::Symlink, b"", "keys", 0o777),
        ]);
        assert!(check_archives(&ok).is_ok());
        type Entry<'a> = (&'a str, Kind, &'a [u8], &'a str, u32);
        let cases: [(&[Entry], &str); 5] = [
            (
                &[("/abs", Kind::File, b"x", "", 0o600)],
                "'/abs' is an absolute path",
            ),
            (
                &[("a/../b", Kind::File, b"x", "", 0o600)],
                "'a/../b' leaves its folder",
            ),
            (
                &[("a/l", Kind::Symlink, b"", "../x", 0o777)],
                "'a/l' links to '../x', outside its folder",
            ),
            (
                &[
                    ("a/f", Kind::File, b"x", "", 0o600),
                    ("a/f", Kind::File, b"y", "", 0o600),
                ],
                "'a/f' appears twice",
            ),
            (
                &[("a/p", Kind::Other, b"", "", 0o600)],
                "'a/p' is a device, pipe or other special entry",
            ),
        ];
        for (entries, expected) in cases {
            let err = check_archives(&write_ustar(entries)).unwrap_err();
            assert!(err.contains(expected), "{err}");
            assert!(err.starts_with("The backup holds an unsafe entry and was not restored: "));
        }
    }

    /// A file capability would give a restored program rights that the backup never had.
    #[test]
    fn a_file_capability_is_refused() {
        for (record, refused) in [
            ("38 SCHILY.xattr.security.capability=1\n", true),
            ("11 mtime=1\n", false),
        ] {
            let declared: usize = record.split_once(' ').unwrap().0.parse().unwrap();
            assert_eq!(declared, record.len());
            let mut payload = write_ustar(&[("rec", Kind::File, record.as_bytes(), "", 0o600)]);
            // Make it the extended header of the file after it.
            payload.truncate(1024);
            payload[156] = b'x';
            payload[148..156].copy_from_slice(b"        ");
            let sum: u32 = payload[..512].iter().map(|&b| u32::from(b)).sum();
            payload[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            payload.extend(write_ustar(&[("node/run", Kind::File, b"x", "", 0o700)]));
            match check_archives(&payload) {
                Err(err) => assert!(
                    refused && err.contains("'SCHILY.xattr.security.capability'"),
                    "{err}"
                ),
                Ok(_) => assert!(!refused, "{record}"),
            }
        }
    }

    #[test]
    fn a_header_check_names_the_version_the_way_python_does() {
        let mut bundle = Vec::new();
        let header = br#"{"magic":"CASHPILOT-BACKUP","version":"1"}"#;
        bundle.extend_from_slice(&(header.len() as u32).to_be_bytes());
        bundle.extend_from_slice(header);
        assert_eq!(
            read_header(&bundle).unwrap_err(),
            "Unsupported bundle version '1'."
        );
        assert_eq!(read_header(b"xx").unwrap_err(), NOT_BUNDLE);
    }
}

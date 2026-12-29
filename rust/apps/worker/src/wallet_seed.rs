//! `POST /api/containers/{slug}/wallet-seed` (`app/worker_api.py:3366`) and deploy-time
//! wallet seed preparation (`app/wallet_seed.py:prepare`, `:reveal`).

use std::{
    collections::BTreeMap,
    path::Path as FsPath,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use cashpilot_wallet_seed::{
    NOT_ROOT, PhraseProblem, add_phrase, check_phrase, normalize_phrase, runs_as_root,
};
use cashpilot_worker_runtime::{DockerClient, DockerError, MAX_RESPONSE_BYTES};
use regex::Regex;
use serde_json::{Value, json};

use crate::{
    guards::{self, Lookup},
    i18n::t,
    state::WorkerState,
    step_up, tar,
};

pub const FEATURE: &str = "wallet_seed_file";
pub const WRITE_DIR: &str = "/run/cashpilot-secret";
pub const MOUNT_NAME: &str = "wallet";
pub const LABEL_HELPER: &str = "cashpilot.wallet-helper";
pub const GENERATE_TIMEOUT: Duration = Duration::from_secs(60);

/// Error raised by `wallet_seed::prepare` before the running container is touched.
/// Never contains any word of a seed phrase.
#[derive(Debug, Clone)]
pub struct WalletSeedRefused {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

/// Format a BIP-39 phrase validation problem using 3.x's i18n strings (never repeating a word).
pub fn phrase_problem_i18n(phrase: &str, words: usize) -> Option<String> {
    match check_phrase(phrase, words)? {
        PhraseProblem::UnsupportedLength { expected } => Some(t(
            "err.wallet_seed.phrase_word_count",
            json!({"words": expected, "n": normalize_phrase(phrase).split_whitespace().count()}),
        )),
        PhraseProblem::WordCount { expected, actual } => Some(t(
            "err.wallet_seed.phrase_word_count",
            json!({"words": expected, "n": actual}),
        )),
        PhraseProblem::UnknownWords(unknown) => {
            let list = unknown
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            Some(t(
                "err.wallet_seed.not_bip39_words",
                json!({"n": unknown.len(), "list": list}),
            ))
        }
        PhraseProblem::InvalidChecksum => Some(t("err.wallet_seed.phrase_checksum", json!({}))),
    }
}

/// The env entry of `svc` whose value lives in a file (`wallet_seed.seed_var`).
pub fn seed_var(svc: Option<&Value>) -> Option<&Value> {
    svc?["docker"]["env"].as_array()?.iter().find(|var| {
        var["seed_file"].is_object() && var["key"].as_str().is_some_and(|k| !k.is_empty())
    })
}

/// `str(phrase or "")` folded the way hostd reads it (`wallet_seed.normalize`).
fn normalize(value: Option<&Value>) -> String {
    let text = match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(true)) => "True".to_owned(),
        Some(Value::Number(n)) if n.as_f64() != Some(0.0) => n.to_string(),
        _ => String::new(),
    };
    normalize_phrase(&text)
}

struct WalletError {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

/// The node's config file: its text and its mode.
struct ConfigFile<'a> {
    raw: &'a [u8],
    mode: u32,
}

/// The file in `archive`. When there is none, an empty one that only its owner can read.
fn config_file(archive: Option<&[u8]>) -> Result<ConfigFile<'_>, ()> {
    let none = ConfigFile {
        raw: b"",
        mode: 0o600,
    };
    let Some(archive) = archive else {
        return Ok(none);
    };
    let members = tar::members(archive, false).map_err(|_| ())?;
    let Some(member) = members.iter().find(|m| m.is_file()) else {
        return Ok(none);
    };
    Ok(ConfigFile {
        raw: tar::data(archive, member).map_err(|_| ())?,
        mode: member.mode & 0o7777,
    })
}

/// The phrase under `key` in the node's config file. Empty when it has none.
fn phrase_in(raw: &[u8], key: &str) -> Result<String, WalletError> {
    if raw.trim_ascii().is_empty() {
        return Ok(String::new());
    }
    let parsed = match serde_norway::from_slice::<serde_norway::Value>(raw) {
        Ok(v) => v,
        Err(_) => {
            return Err(WalletError {
                status: StatusCode::CONFLICT,
                code: "wallet_file_invalid",
                message: "The node's config file is not valid YAML, so CashPilotClub did not change it. Fix or remove it, then deploy again. Nothing was deployed.",
            });
        }
    };
    let serde_norway::Value::Mapping(map) = parsed else {
        return Err(WalletError {
            status: StatusCode::CONFLICT,
            code: "wallet_file_invalid",
            message: "The node's config file is not a YAML mapping, so CashPilotClub did not change it. Nothing was deployed.",
        });
    };
    let val_json = map
        .get(serde_norway::Value::String(key.to_owned()))
        .and_then(|v| serde_json::to_value(v).ok());
    Ok(normalize(val_json.as_ref()))
}

/// The phrase in the file `spec` names (`wallet_seed._read_file` and `_parse`).
fn phrase(archive: Option<&[u8]>, key: &str) -> Result<Result<String, WalletError>, ()> {
    config_file(archive).map(|file| phrase_in(file.raw, key))
}

fn mount_source_for_folder(volumes: &[(String, String, String)], folder: &str) -> Option<String> {
    let want = folder.trim_end_matches('/');
    volumes
        .iter()
        .find(|(_, target, _)| target.trim_end_matches('/') == want)
        .map(|(source, _, _)| source.clone())
}

async fn remove_named_helper(docker: &DockerClient, name: &str) {
    let _ = docker.remove_container(name, true).await;
}

async fn create_file_helper(
    docker: &DockerClient,
    image: &str,
    name: &str,
    source: &str,
) -> Result<String, DockerError> {
    remove_named_helper(docker, name).await;
    let kind = if source.starts_with('/') {
        "bind"
    } else {
        "volume"
    };
    let body = json!({
        "Image": image,
        "Cmd": ["true"],
        "Labels": { LABEL_HELPER: "file" },
        "HostConfig": {
            "NetworkMode": "none",
            "Mounts": [{
                "Type": kind,
                "Source": source,
                "Target": format!("{WRITE_DIR}/{MOUNT_NAME}"),
                "ReadOnly": false,
            }],
            "CapDrop": ["ALL"],
            "SecurityOpt": ["no-new-privileges:true"],
        }
    });
    docker.create_container(name, &body).await
}

async fn generate_seed(
    docker: &DockerClient,
    image: &str,
    name: &str,
    spec: &Value,
) -> Result<(String, Option<String>), WalletSeedRefused> {
    remove_named_helper(docker, name).await;
    let cmd: Vec<String> = spec
        .get("generate")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let body = json!({
        "Image": image,
        "Cmd": cmd,
        "Labels": { LABEL_HELPER: "generate" },
        "HostConfig": {
            "NetworkMode": "none",
            "CapDrop": ["ALL"],
            "SecurityOpt": ["no-new-privileges:true"],
            "LogConfig": { "Type": "json-file" },
        }
    });
    let id = docker
        .create_container(name, &body)
        .await
        .map_err(|_| WalletSeedRefused {
            status: StatusCode::CONFLICT,
            code: "wallet_generate",
            message: t("err.wallet_seed.node_s_image_could_not", json!({})),
        })?;
    let outcome = async {
        docker.start_container(&id).await?;
        let wait = docker
            .wait_container_with_timeout(&id, GENERATE_TIMEOUT)
            .await?;
        let output = docker.container_logs_stdout(&id).await?;
        Ok::<(Value, String), DockerError>((wait, output))
    }
    .await;
    let _ = docker.remove_container(&id, true).await;
    let (wait, output) = outcome.map_err(|_| WalletSeedRefused {
        status: StatusCode::CONFLICT,
        code: "wallet_generate",
        message: t("err.wallet_seed.node_s_image_could_not", json!({})),
    })?;
    if wait.get("StatusCode").and_then(Value::as_i64) != Some(0) {
        return Err(WalletSeedRefused {
            status: StatusCode::CONFLICT,
            code: "wallet_generate",
            message: t("err.wallet_seed.node_s_image_could_not", json!({})),
        });
    }
    let phrase_re = spec
        .get("phrase_pattern")
        .and_then(Value::as_str)
        .and_then(|p| Regex::new(p).ok());
    let addr_re = spec
        .get("address_pattern")
        .and_then(Value::as_str)
        .and_then(|p| Regex::new(p).ok());
    let extracted_phrase = phrase_re
        .as_ref()
        .and_then(|re| re.captures(&output))
        .and_then(|c| c.get(1))
        .map(|m| normalize_phrase(m.as_str()))
        .unwrap_or_default();
    let words = spec
        .get("words")
        .and_then(Value::as_u64)
        .map(|w| w as usize)
        .unwrap_or(12);
    if extracted_phrase.is_empty() || check_phrase(&extracted_phrase, words).is_some() {
        return Err(WalletSeedRefused {
            status: StatusCode::CONFLICT,
            code: "wallet_generate",
            message: t("err.wallet_seed.node_s_image_did_not", json!({})),
        });
    }
    let address = addr_re
        .as_ref()
        .and_then(|re| re.captures(&output))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_owned());
    Ok((extracted_phrase, address))
}

/// The user of an image, `None` when it is not known. Docker leaves the name out when it is empty.
fn image_user(config: &Value) -> Option<&str> {
    match config.as_object()?.get("User") {
        None | Some(Value::Null) => Some(""),
        Some(user) => user.as_str(),
    }
}

/// Put the wallet in its file before the container is created; remove the seed variable from `env`
/// (`wallet_seed.prepare`). `image_config` is what Docker says about the image: a
/// container of the worker always runs as the user of its image.
#[allow(clippy::too_many_arguments)]
pub async fn prepare(
    docker: &DockerClient,
    svc: Option<&Value>,
    container_name: &str,
    image: &str,
    image_config: &Value,
    env: &mut BTreeMap<String, String>,
    volumes: &[(String, String, String)],
    wanted: Option<&Value>,
) -> Result<Option<Value>, WalletSeedRefused> {
    let Some(var) = seed_var(svc) else {
        return Ok(None);
    };
    let spec = &var["seed_file"];
    let key = var["key"].as_str().unwrap_or_default();
    let words = spec
        .get("words")
        .and_then(Value::as_u64)
        .map(|w| w as usize)
        .unwrap_or(12);
    // Always remove the seed variable from env so it never reaches container config.
    let legacy = env
        .remove(key)
        .map(|v| normalize_phrase(&v))
        .unwrap_or_default();
    let wanted_obj = wanted.and_then(Value::as_object);
    let mode = wanted_obj
        .and_then(|w| w.get("mode"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(if !legacy.is_empty() {
            "migrate"
        } else {
            "keep"
        });
    if !matches!(mode, "generate" | "import" | "migrate" | "keep") {
        return Err(WalletSeedRefused {
            status: StatusCode::BAD_REQUEST,
            code: "wallet_mode",
            message: t(
                "err.wallet_seed.unknown_wallet_choice_nothing_deployed",
                json!({}),
            ),
        });
    }
    let mut seed_phrase = if matches!(mode, "import" | "migrate") {
        let pasted = normalize(wanted_obj.and_then(|w| w.get("phrase")));
        if !pasted.is_empty() { pasted } else { legacy }
    } else {
        String::new()
    };
    if matches!(mode, "import" | "migrate") {
        if seed_phrase.is_empty() {
            return Err(WalletSeedRefused {
                status: StatusCode::BAD_REQUEST,
                code: "wallet_phrase",
                message: t("err.wallet_seed.paste_seed_phrase_wallet_use", json!({})),
            });
        }
        if let Some(problem) = phrase_problem_i18n(&seed_phrase, words) {
            return Err(WalletSeedRefused {
                status: StatusCode::BAD_REQUEST,
                code: "wallet_phrase",
                message: t(
                    "err.wallet_seed.nothing_deployed",
                    json!({"problem": problem}),
                ),
            });
        }
    }

    let path_str = spec.get("path").and_then(Value::as_str).unwrap_or_default();
    let file_path = FsPath::new(path_str);
    let folder = file_path
        .parent()
        .and_then(FsPath::to_str)
        .unwrap_or_default();
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let Some(source) = mount_source_for_folder(volumes, folder) else {
        return Err(WalletSeedRefused {
            status: StatusCode::BAD_REQUEST,
            code: "wallet_volume",
            message: t(
                "err.wallet_seed.deploy_mounts_nothing_where_node",
                json!({"folder": folder}),
            ),
        });
    };

    let helper_name = format!("{container_name}.wallet");
    let helper_id = create_file_helper(docker, image, &helper_name, &source)
        .await
        .map_err(|_| WalletSeedRefused {
            status: StatusCode::CONFLICT,
            code: "wallet_write",
            message: t("err.wallet_seed.docker_did_not_write_wallet", json!({})),
        })?;

    let yaml_key = spec.get("key").and_then(Value::as_str).unwrap_or_default();
    let result = async {
        let inside = format!("{WRITE_DIR}/{MOUNT_NAME}/{file_name}");
        let archive = match docker
            .get_archive(&helper_id, &inside, MAX_RESPONSE_BYTES)
            .await
        {
            Ok(bytes) => Some(bytes),
            Err(DockerError::NotFound(_)) => None,
            Err(_) => {
                return Err(WalletSeedRefused {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code: "wallet_write",
                    message: t("err.wallet_seed.docker_did_not_write_wallet", json!({})),
                });
            }
        };
        let file = config_file(archive.as_deref()).map_err(|()| WalletSeedRefused {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "wallet_write",
            message: t("err.wallet_seed.docker_did_not_write_wallet", json!({})),
        })?;
        let current = phrase_in(file.raw, yaml_key).map_err(|e| WalletSeedRefused {
            status: e.status,
            code: e.code,
            message: e.message.to_owned(),
        })?;
        if !current.is_empty() {
            if mode == "import" && seed_phrase != current {
                return Err(WalletSeedRefused {
                    status: StatusCode::CONFLICT,
                    code: "wallet_exists",
                    message: t("err.wallet_seed.node_already_has_another_wallet", json!({})),
                });
            }
            return Ok(Some(json!({
                "created": false,
                "address": null,
                "phrase": null,
            })));
        }
        if !runs_as_root(None, image_user(image_config)) {
            return Err(WalletSeedRefused {
                status: StatusCode::CONFLICT,
                code: "wallet_write",
                message: NOT_ROOT.to_owned(),
            });
        }
        let mut address: Option<String> = None;
        if mode == "keep" {
            return Err(WalletSeedRefused {
                status: StatusCode::CONFLICT,
                code: "wallet_missing",
                message: t("err.wallet_seed.node_has_no_wallet_file_2", json!({})),
            });
        }
        if mode == "generate" {
            let (gen_phrase, gen_addr) =
                generate_seed(docker, image, &format!("{container_name}.wallet-new"), spec).await?;
            seed_phrase = gen_phrase;
            address = gen_addr;
        }
        let content = add_phrase(file.raw, yaml_key, &seed_phrase).ok_or_else(|| {
            WalletSeedRefused {
                status: StatusCode::CONFLICT,
                code: "wallet_file_invalid",
                message: "The wallet cannot be added to the node's config file without changing its other settings, so CashPilotClub did not change it. Nothing was deployed.".to_owned(),
            }
        })?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let tar_bytes = tar::write_files(&[tar::FileEntry {
            name: &format!("{MOUNT_NAME}/{file_name}"),
            data: &content,
            // Only its owner can read a file with a wallet, so it belongs to root: the node runs
            // as root without capabilities and cannot read such a file of another user. A
            // stricter mode stays when the owner can still read the file.
            mode: (file.mode & 0o600) | 0o400,
            uid: 0,
            gid: 0,
            mtime: now,
        }]);
        docker
            .put_archive(&helper_id, WRITE_DIR, Bytes::from(tar_bytes))
            .await
            .map_err(|_| WalletSeedRefused {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                code: "wallet_write",
                message: t("err.wallet_seed.docker_did_not_write_wallet", json!({})),
            })?;
        Ok(Some(json!({
            "created": true,
            "address": address,
            "phrase": if mode == "generate" { Some(seed_phrase) } else { None },
        })))
    }
    .await;

    let _ = docker.remove_container(&helper_id, true).await;
    result
}

pub async fn api_wallet_seed(
    State(state): State<Arc<WorkerState>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = headers
        .get(step_up::APPROVAL_HEADER)
        .and_then(|v| v.to_str().ok());
    let wk = state.own_worker_key();
    let wk = wk.as_ref().map(|s| s.expose());
    let target = step_up::reveal_target(&slug, &state.client_id);
    if let Err(err) = step_up::check(
        &state.step_up_nonces,
        wk,
        token,
        step_up::ACTION_REVEAL_WALLET_SEED,
        &target,
        None,
    ) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": {"error": "step_up_rejected", "message": format!("{err}. Nothing was read.")}})),
        )
            .into_response();
    }
    let Some(var) = seed_var(guards::service_data(&state, &slug)) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": {"error": "wallet_none", "message": format!("{slug} keeps no wallet seed.")}})),
        )
            .into_response();
    };
    // 3.x lets `_find_container`'s ContainerNotFoundError and any Docker error escape the
    // handler, which FastAPI answers with a bare 500.
    let container = match guards::find_container(&state, &slug, 1).await {
        Ok(c) => c,
        Err(Lookup::Missing(_) | Lookup::Docker(_)) => return guards::internal_server_error(),
    };
    let path = var["seed_file"]["path"].as_str().unwrap_or_default();
    let key = var["seed_file"]["key"].as_str().unwrap_or_default();
    // Deliberate deviation from 3.x (rust/PLAN.md section 7): `wallet_seed._read_file` reads
    // the archive with no size limit. The worker keeps the 32 MiB response cap, because an
    // unbounded read lets a corrupt or hostile file in the container exhaust the worker's
    // memory, and a real seed file is a few hundred bytes. A file over the cap gets a plain
    // refusal instead of a bare 500.
    let archive = match state
        .docker
        .get_archive(guards::id_of(&container), path, MAX_RESPONSE_BYTES)
        .await
    {
        Ok(bytes) => Some(bytes),
        Err(DockerError::NotFound(_)) => None,
        Err(DockerError::ResponseTooLarge { limit }) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"detail": {"error": "wallet_file_too_large", "message": format!(
                    "The node's wallet file {path} is larger than {} MB, so CashPilotClub did not read it. A seed file is a few hundred bytes: check that file. Nothing was read.",
                    limit / (1024 * 1024)
                )}})),
            )
                .into_response();
        }
        Err(_) => return guards::internal_server_error(),
    };
    let found = match phrase(archive.as_deref(), key) {
        Ok(found) => found,
        Err(()) => return guards::internal_server_error(),
    };
    let result = found.and_then(|phrase| {
        if phrase.is_empty() {
            Err(WalletError {
                status: StatusCode::NOT_FOUND,
                code: "wallet_missing",
                message: "This node has no wallet file.",
            })
        } else {
            Ok(phrase)
        }
    });
    match result {
        Ok(phrase) => {
            eprintln!("The wallet seed of {slug} was read for the owner's Reveal");
            (
                [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
                Json(json!({"phrase": phrase})),
            )
                .into_response()
        }
        Err(e) => (
            e.status,
            Json(json!({"detail": {"error": e.code, "message": e.message}})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tar::{Kind, write_ustar};

    #[test]
    fn reads_and_folds_the_phrase_under_its_key() {
        let file = b"recoveryPhrase: \"Alpha  BRAVO\\tcharlie\"\nother: 1\n";
        let archive = write_ustar(&[("hostd.yml", Kind::File, file, "", 0o600)]);
        let found = phrase(Some(&archive), "recoveryPhrase")
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(found, "alpha bravo charlie");
    }

    #[test]
    fn a_file_that_is_not_a_mapping_or_not_yaml_is_refused() {
        let list = write_ustar(&[("hostd.yml", Kind::File, b"- a\n- b\n", "", 0o600)]);
        let err = phrase(Some(&list), "k").unwrap().err().unwrap();
        assert_eq!(err.code, "wallet_file_invalid");
        assert!(err.message.contains("not a YAML mapping"));
        let broken = write_ustar(&[("hostd.yml", Kind::File, b"a: [unclosed\n", "", 0o600)]);
        let err = phrase(Some(&broken), "k").unwrap().err().unwrap();
        assert!(err.message.contains("not valid YAML"));
    }

    #[test]
    fn no_file_or_a_blank_file_holds_no_phrase() {
        assert_eq!(phrase(None, "k").unwrap().ok().unwrap(), "");
        let blank = write_ustar(&[("hostd.yml", Kind::File, b"  \n", "", 0o600)]);
        assert_eq!(phrase(Some(&blank), "k").unwrap().ok().unwrap(), "");
    }
}

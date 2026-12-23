//! `POST /api/containers/{slug}/wallet-seed` (`app/worker_api.py:3366`): the seed phrase in the
//! node's own file, for the owner's Reveal (`app/wallet_seed.py:reveal`).

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use cashpilot_worker_runtime::{DockerError, MAX_RESPONSE_BYTES};
use serde_json::{Value, json};

use crate::{
    guards::{self, Lookup},
    state::WorkerState,
    step_up, tar,
};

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
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

struct WalletError {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

/// The phrase in the file `spec` names (`wallet_seed._read_file` and `_parse`).
fn phrase(archive: Option<&[u8]>, key: &str) -> Result<Result<String, WalletError>, ()> {
    let raw = match archive {
        None => None,
        Some(archive) => {
            let members = tar::members(archive, false).map_err(|_| ())?;
            match members.iter().find(|m| m.is_file()) {
                Some(m) => Some(tar::data(archive, m).map_err(|_| ())?),
                None => None,
            }
        }
    };
    let Some(raw) = raw.filter(|r| !r.trim_ascii().is_empty()) else {
        return Ok(Ok(String::new()));
    };
    let parsed = match serde_norway::from_slice::<Value>(raw) {
        Ok(v) => v,
        Err(_) => {
            return Ok(Err(WalletError {
                status: StatusCode::CONFLICT,
                code: "wallet_file_invalid",
                message: "The node's config file is not valid YAML, so CashPilotClub did not change it. Fix or remove it, then deploy again. Nothing was deployed.",
            }));
        }
    };
    let Some(map) = parsed.as_object() else {
        return Ok(Err(WalletError {
            status: StatusCode::CONFLICT,
            code: "wallet_file_invalid",
            message: "The node's config file is not a YAML mapping, so CashPilotClub did not change it. Nothing was deployed.",
        }));
    };
    Ok(Ok(normalize(map.get(key))))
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

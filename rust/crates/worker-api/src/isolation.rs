//! HTTP envelopes for synthetic worker observations only. See isolation.md.
use std::collections::BTreeSet;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    http::StatusCode,
    routing::{get, post},
};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::{Value, json};

use crate::Fixture;

pub fn routes() -> Router {
    Router::new()
        .route("/api/runtimes", get(runtimes))
        .route("/api/secure-vm/selftest", post(selftest))
        .route("/api/isolation-check", post(isolation_check))
        .route("/api/layers/gvisor-check", post(gvisor_check))
        .route("/api/isolation", post(enable))
        .route("/api/proxy-test", post(proxy_test))
}

type Reply = (StatusCode, Json<Value>);

fn error(status: StatusCode, detail: impl Into<Value>) -> Reply {
    let detail: Value = detail.into();
    (status, Json(json!({"detail": detail})))
}

const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const DAEMON: &str = "The Docker daemon is not answering.";
const NETWORK: &str = "cashpilot-isolated";

async fn runtimes(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let input = &fixture["isolation"];
    let Ok(available) = BTreeSet::<String>::deserialize(&input["runtimes"]) else {
        return error(UNAVAILABLE, DAEMON);
    };
    let default = input["default_runtime"].as_str().filter(|s| !s.is_empty());
    (
        StatusCode::OK,
        Json(json!({
            "available": available, "default": default, "supported": false,
            "note": "Selecting a non-default runtime is an advanced, unsupported choice. It is not a hardening recommendation — see the docs for why."
        })),
    )
}

async fn selftest(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let vm = &fixture["isolation"]["selftest"];
    // The harness supplies the additional eligibility decision, never key material.
    if vm["confirmed_worker"] != true {
        return error(
            StatusCode::UNAUTHORIZED,
            "Only this worker's own key can ask for a self-test",
        );
    }
    if vm["secure_vm"] != true {
        return error(StatusCode::NOT_FOUND, "This worker is not a Secure VM");
    }
    if vm["accepted"] != true {
        let reason = vm["strerror"].as_str().unwrap_or("Input/output error");
        return error(UNAVAILABLE, format!("Could not ask the host: {reason}"));
    }
    (StatusCode::OK, Json(json!({"status":"asked"})))
}

fn check_error(name: &str, busy: bool) -> Reply {
    let (status, suffix, message) = match (name, busy) {
        ("isolation", true) => (
            StatusCode::CONFLICT,
            "busy",
            "An isolation check is already running on this worker.",
        ),
        ("gvisor", true) => (
            StatusCode::CONFLICT,
            "busy",
            "A gVisor check is already running on this worker.",
        ),
        ("isolation", false) => (
            UNAVAILABLE,
            "unavailable",
            "The worker's Docker daemon did not answer, so it cannot run the check.",
        ),
        _ => (
            UNAVAILABLE,
            "unavailable",
            "The worker's Docker daemon did not answer, so it cannot run the gVisor check.",
        ),
    };
    error(
        status,
        json!({"error":format!("{name}_check_{suffix}"), "message":message}),
    )
}

#[derive(Deserialize, serde::Serialize)]
struct Finding {
    kind: String,
    exposure: bool,
    detail: String,
    docs: String,
}

async fn isolation_check(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let check = &fixture["isolation"]["check"];
    if check["busy"] == true {
        return check_error("isolation", true);
    }
    let Ok(findings) = Vec::<Finding>::deserialize(&check["findings"]) else {
        return check_error("isolation", false);
    };
    let reason = check["reason"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(if check["complete"] == true {
            ""
        } else {
            "The probe on the earner side returned an incomplete answer."
        });
    // Positive evidence of exposure still counts when the rest was inconclusive.
    let status = if findings.iter().any(|finding| finding.exposure) {
        "exposed"
    } else if reason.is_empty() {
        "isolated"
    } else {
        "could_not_test"
    };
    (
        StatusCode::OK,
        Json(json!({
            "status":status, "tested_from":null, "groups":[], "internet":null,
            "not_answering_from_host":[], "addresses_left_out":[], "findings":findings,
            "mode":check["mode"].as_str().unwrap_or("legacy"), "fence":null,
            "node_firewall":null, "leftover_probes":[], "reason":reason
        })),
    )
}

#[derive(Deserialize)]
struct RuntimeObservation {
    name: String,
    kernel: Option<bool>,
    dns: Option<bool>,
    kernel_why: Option<String>,
    dns_why: Option<String>,
    error: Option<String>,
}

async fn gvisor_check(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let check = &fixture["isolation"]["gvisor"];
    if check["busy"] == true {
        return check_error("gvisor", true);
    }
    let Ok(observations) = Vec::<RuntimeObservation>::deserialize(&check["observations"]) else {
        return check_error("gvisor", false);
    };
    let mut rows = Vec::new();
    let mut passed = true;
    for observation in observations {
        let name = observation.name;
        match (observation.error, observation.kernel, observation.dns) {
            (None, Some(kernel), Some(dns)) => {
                passed &= kernel && dns;
                rows.push(json!({"name":name,"kernel":kernel,"dns":dns,
                    "kernel_why":observation.kernel_why.unwrap_or_default(),
                    "dns_why":observation.dns_why.unwrap_or_default()}));
            }
            (failure, _, _) => {
                passed = false;
                rows.push(json!({"name":name,"kernel":false,"dns":false,
                    "error":failure.as_deref().unwrap_or("Incomplete observation")}));
            }
        }
    }
    let (state, message) = if rows.is_empty() {
        (
            "not_installed",
            "Docker on this host has no gVisor runtime registered.",
        )
    } else if passed {
        (
            "green",
            "Every earner that runs under gVisor here gets gVisor's kernel, and its name lookups work.",
        )
    } else {
        (
            "red",
            "gVisor is not protecting the earners correctly on this host; see each runtime below.",
        )
    };
    (
        StatusCode::OK,
        Json(json!({
            "state":state,"message":message,"runtimes":rows,
            "checked_at":check["checked_at"].as_str().unwrap_or("1970-01-01T00:00:00+00:00"),
            "network":check["network"].as_str().filter(|n| !n.is_empty()).unwrap_or("bridge")
        })),
    )
}

#[derive(Deserialize)]
struct Outside {
    name: String,
    running: bool,
}

async fn enable(Extension(Fixture(fixture)): Extension<Fixture>, body: Bytes) -> Reply {
    let request = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    if request["enable"] != true {
        return error(
            StatusCode::BAD_REQUEST,
            "Isolation is turned off with CASHPILOT_ISOLATION=off on the worker, not from the dashboard.",
        );
    }
    let enable = &fixture["isolation"]["enable"];
    if let Some(detail) = enable["conflict"]
        .as_str()
        .or_else(|| enable["runtime_error"].as_str())
    {
        return error(StatusCode::CONFLICT, detail);
    }
    let unavailable = || error(UNAVAILABLE, "The worker's Docker daemon did not answer.");
    if enable["applied"] != true {
        return unavailable();
    }
    let Ok(outside) = Vec::<Outside>::deserialize(&enable["outside"]) else {
        return unavailable();
    };
    let (mut running, mut stopped) = (BTreeSet::new(), BTreeSet::new());
    for earner in outside {
        if earner.running {
            running.insert(earner.name);
        } else {
            stopped.insert(earner.name);
        }
    }
    stopped.retain(|name| !running.contains(name));
    (
        StatusCode::OK,
        Json(json!({
            "mode":"on", "network":NETWORK, "earners_outside":running, "earners_outside_stopped":stopped,
            "fence":{"state":"applied","backend":enable["backend"].as_str(),"error":"",
                     "applied_at":enable["applied_at"].as_f64()},
            "guard":{}, "unfenced":[]
        })),
    )
}

// Consume only the required envelope fields. A derived struct by itself
// would also accept a positional array in place of the nested object.
#[derive(Deserialize)]
struct TestEnvelope {
    #[serde(default, deserialize_with = "proxy_shape")]
    proxy: Option<ProxyShape>,
}

enum ProxyShape {
    MissingKind,
    InvalidKind,
    Present,
}

fn proxy_shape<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<ProxyShape>, D::Error> {
    struct ProxyObject;
    impl<'de> Visitor<'de> for ProxyObject {
        type Value = ProxyShape;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a proxy object")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut shape = ProxyShape::MissingKind;
            while let Some(key) = map.next_key::<String>()? {
                if key == "kind" {
                    shape = if map.next_value::<Value>()?.is_string() {
                        ProxyShape::Present
                    } else {
                        ProxyShape::InvalidKind
                    };
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(shape)
        }
    }
    deserializer.deserialize_map(ProxyObject).map(Some)
}

fn invalid(loc: Value, kind: &str, message: &str) -> Reply {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!([{"loc":loc,"type":kind,"msg":message}]),
    )
}

async fn proxy_test(Extension(Fixture(fixture)): Extension<Fixture>, body: Bytes) -> Reply {
    if body.is_empty() || body.trim_ascii() == b"null" {
        return invalid(json!(["body"]), "missing", "Field required");
    }
    let object = body.trim_ascii_start().starts_with(b"{");
    let envelope = match serde_json::from_slice::<TestEnvelope>(&body) {
        Ok(value) if object => value,
        Err(err) if err.is_syntax() || err.is_eof() => {
            let position = if err.is_eof() {
                body.len()
            } else {
                err.column().saturating_sub(1)
            };
            return invalid(
                json!(["body", position]),
                "json_invalid",
                "JSON decode error",
            );
        }
        _ => {
            return invalid(
                if object {
                    json!(["body", "proxy"])
                } else {
                    json!(["body"])
                },
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            );
        }
    };
    let Some(proxy) = envelope.proxy else {
        return invalid(json!(["body", "proxy"]), "missing", "Field required");
    };
    let kind_loc = json!(["body", "proxy", "kind"]);
    match proxy {
        ProxyShape::MissingKind => return invalid(kind_loc, "missing", "Field required"),
        ProxyShape::InvalidKind => {
            return invalid(kind_loc, "string_type", "Input should be a valid string");
        }
        ProxyShape::Present => {}
    }
    let observation = &fixture["isolation"]["proxy_test"];
    match observation["outcome"].as_str() {
        Some("invalid") => error(
            StatusCode::BAD_REQUEST,
            "A proxy needs a host name or IPv4 address and a port",
        ),
        Some("non_public") => error(
            StatusCode::CONFLICT,
            "The tunnel came up, but its exit address is not a public IP",
        ),
        Some("failed") => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The proxied copy operation failed",
        ),
        // Fixed synthetic sample from test_proxy_tunnel.py. No caller-supplied
        // address can be promoted to an approved exit.
        Some("distinct_public") => (
            StatusCode::OK,
            Json(json!({
                "exit_ip":"93.184.215.14", "country":observation["country"].as_str().unwrap_or(""),
                "ms":observation["ms"].as_u64()
            })),
        ),
        _ => error(UNAVAILABLE, DAEMON),
    }
}

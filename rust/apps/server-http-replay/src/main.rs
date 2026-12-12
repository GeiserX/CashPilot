//! Replay synthetic requests through one server application without opening a listener.
#![forbid(unsafe_code)]

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, header},
};
use cashpilot_server_application::{Caller, Observations, routes, routes_with_catalog};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{error::Error, io};
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Group {
    Catalog,
    Readings,
    FleetSummary,
    Activity,
    PayoutRegistry,
    Updates,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    // Validate the checker's label, but leave dispatch to the HTTP router.
    #[serde(rename = "group")]
    _group: Group,
    path: String,
    role: Option<String>,
    method: Option<String>,
    body: Option<Map<String, Value>>,
    #[serde(default)]
    fixture: Map<String, Value>,
}

impl Case {
    fn request(self) -> Result<Request<Body>, Box<dyn Error>> {
        if !self.path.starts_with("/api/") {
            return Err("expected a local /api/ path".into());
        }
        let method = match self.method.as_deref().unwrap_or("GET") {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "PUT" => Method::PUT,
            "DELETE" => Method::DELETE,
            _ => return Err("unsupported replay method".into()),
        };
        let builder = Request::builder()
            .method(method)
            .uri(self.path)
            .header(header::ACCEPT_LANGUAGE, "en")
            .extension(Observations(Value::Object(self.fixture)));
        let mut request = match self.body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&body)?))?,
            None => builder.body(Body::empty())?,
        };
        if let Some(role) = self.role {
            request.extensions_mut().insert(Caller { uid: 1, role });
        }
        Ok(request)
    }
}

async fn reply(app: &Router, request: Request<Body>) -> Result<Value, Box<dyn Error>> {
    let response = app.clone().oneshot(request).await?;
    let (parts, body) = response.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .map(|value| value.to_str())
        .transpose()?;
    let bytes = to_bytes(body, 8 * 1024 * 1024).await?;
    Ok(json!([
        parts.status.as_u16(),
        content_type,
        std::str::from_utf8(&bytes)?
    ]))
}

async fn replay(app: Router, cases: Vec<Case>) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut replies = Vec::with_capacity(cases.len());
    for case in cases {
        replies.push(reply(&app, case.request()?).await?);
    }
    Ok(replies)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let cases = serde_json::from_reader(io::stdin().lock())?;
    let mut args = std::env::args_os().skip(1);
    let app = match (args.next(), args.next()) {
        (None, None) => routes(),
        (Some(services), None) => routes_with_catalog(std::path::Path::new(&services))?,
        _ => return Err("expected at most one services directory".into()),
    };
    let replies = replay(app, cases).await?;
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalid_explicit_catalog_cannot_select_the_shipped_services() {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(routes_with_catalog(&file).is_err());
    }

    fn assert_json(reply: &Value, status: u16, expected: Value) {
        assert_eq!(reply.as_array().unwrap().len(), 3);
        assert_eq!(reply[0], status);
        assert_eq!(reply[1], "application/json");
        let body: Value = serde_json::from_str(reply[2].as_str().unwrap()).unwrap();
        assert_eq!(body, expected);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mixed_batch_routes_by_path_and_keeps_callers_local() {
        let cases = serde_json::from_value(json!([
            {"group":"updates", "path":"/api/earnings", "role":"viewer"},
            {"group":"readings", "path":"/api/update-status", "role":"viewer"},
            {"group":"activity", "path":"/api/audit", "role":"owner"},
            {"group":"fleet-summary", "path":"/api/audit", "role":null},
            {"group":"payout-registry", "path":"/api/audit", "role":"viewer"},
            {"group":"catalog", "path":"/api/services/fixture-missing/producer-state", "role":"viewer"},
            {"group":"activity", "path":"/api/audit", "role":"owner"}
        ])).unwrap();
        let replies = replay(routes(), cases).await.unwrap();
        assert_eq!(replies.len(), 7);
        assert_json(&replies[0], 200, json!([]));
        assert_json(
            &replies[1],
            200,
            json!({
                "enabled": true, "current": "dev", "latest": null, "known": false,
                "behind": false, "security": false, "security_latest": null
            }),
        );
        assert_json(&replies[2], 200, json!([]));
        assert_json(&replies[3], 401, json!({"detail":"Not authenticated"}));
        assert_json(&replies[4], 403, json!({"detail":"Owner access required"}));
        // A router miss also returns 404. Require the producer's actual error.
        assert_json(
            &replies[5],
            404,
            json!({"detail":"Unknown service 'fixture-missing'"}),
        );
        assert_json(&replies[6], 200, json!([]));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn method_is_preserved_on_the_same_path() {
        let app = routes();
        for (method, status, expected) in [
            (Method::GET, 200, json!([])),
            (Method::POST, 405, json!({"detail":"Method Not Allowed"})),
        ] {
            let request = Request::builder()
                .method(method)
                .uri("/api/audit")
                .extension(Caller {
                    uid: 1,
                    role: "owner".into(),
                })
                .extension(Observations(json!({})))
                .body(Body::empty())
                .unwrap();
            assert_json(&reply(&app, request).await.unwrap(), status, expected);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn untrusted_inputs_cannot_supply_or_upgrade_a_caller() {
        let app = routes();
        for (role, status, detail) in [
            (None, 401, "Not authenticated"),
            (Some("viewer"), 403, "Owner access required"),
        ] {
            let mut request = Request::get("/api/audit?role=owner&uid=1")
                .header("x-role", "owner")
                .header("x-user-id", "1")
                .extension(Observations(
                    json!({"activity":{"caller":{"uid":1,"role":"owner"}}}),
                ))
                .body(Body::empty())
                .unwrap();
            if let Some(role) = role {
                request.extensions_mut().insert(Caller {
                    uid: 2,
                    role: role.into(),
                });
            }
            assert_json(
                &reply(&app, request).await.unwrap(),
                status,
                json!({"detail":detail}),
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn observations_are_scoped_to_the_route_and_request() {
        let app = routes();
        let row = json!({"platform":"example","date":"2026-01-01","balance":5,"currency":"USD","fx_rate_usd":1});
        for (observations, expected) in [
            (json!({"readings":{"earnings":[row]}}), json!([row])),
            (json!({"updates":{"earnings":[row]}}), json!([])),
            (json!({}), json!([])),
        ] {
            let request = Request::get("/api/earnings")
                .extension(Caller {
                    uid: 1,
                    role: "viewer".into(),
                })
                .extension(Observations(observations))
                .body(Body::empty())
                .unwrap();
            assert_json(&reply(&app, request).await.unwrap(), 200, expected);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn write_probes_reach_the_composed_routes_with_json_and_fixtures() {
        let cases = serde_json::from_value(json!([
            {"group":"activity","path":"/api/activity/settings","role":"owner","method":"POST",
             "body":{"worker_id":7,"enabled":false},"fixture":{"activity":{"workers":[{"id":7}]}}},
            {"group":"activity","path":"/api/activity/settings","role":"owner","method":"POST",
             "body":{"worker_id":7,"enabled":false}},
            {"group":"updates","path":"/api/image-updates","role":"owner","method":"PUT",
             "body":{"mode":"notify","hour":13,"workers":{"7":"off"},"services":{"fixture":null}},
             "fixture":{"updates":{"config":{"image_updates":{"last_run":"2025-01-07"}}}}},
            {"group":"payout-registry","path":"/api/payout-registry/fixture/backup-confirm?worker_id=7",
             "role":"owner","method":"DELETE"},
            {"group":"readings","path":"/api/reminders/tax-export/done","role":"viewer","method":"POST"}
        ])).unwrap();
        let replies = replay(routes(), cases).await.unwrap();
        assert_json(
            &replies[0],
            200,
            json!({"worker_id":7,"enabled":false,"deleted_raw":0}),
        );
        assert_json(&replies[1], 404, json!({"detail":"Worker not found"}));
        assert_json(
            &replies[2],
            200,
            json!({"settings":{
                "mode":"notify","hour":13,"workers":{"7":"off"},"services":{},"last_run":"2025-01-07"
            }}),
        );
        assert_json(&replies[3], 200, json!({"ok":true}));
        assert_json(&replies[4], 403, json!({"detail":"Owner access required"}));
    }

    #[test]
    fn rejects_invalid_labels_extra_inputs_and_nonlocal_paths() {
        let anonymous: Case =
            serde_json::from_value(json!({"group":"activity","path":"/api/audit"})).unwrap();
        let request = anonymous.request().unwrap();
        assert!(request.extensions().get::<Caller>().is_none());
        assert_eq!(
            request.extensions().get::<Observations>().unwrap().0,
            json!({})
        );
        for input in [
            json!({"path":"/api/audit"}),
            json!({"group":"unknown","path":"/api/audit"}),
            json!({"group":"activity","path":"/api/audit","caller":{"role":"owner"}}),
            json!({"group":"activity","path":"/api/audit","observations":{}}),
        ] {
            assert!(serde_json::from_value::<Case>(input).is_err());
        }
        let unsupported: Case = serde_json::from_value(json!({
            "group":"activity","path":"/api/audit","method":"PATCH"
        }))
        .unwrap();
        assert!(unsupported.request().is_err());
        let case: Case = serde_json::from_value(json!({
            "group":"activity","path":"https://fixture.invalid/api/audit","role":"owner"
        }))
        .unwrap();
        assert!(case.request().is_err());
    }
}

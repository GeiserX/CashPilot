//! Offline Tower adapter. Only router clones within one scenario share writes.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_server_application::{Caller, Observations, routes};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{error::Error, io};
use tower::ServiceExt;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    group: String,
    fixture: Value,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    method: String,
    path: String,
    role: Option<String>,
    body: Option<Value>,
}

impl Step {
    fn restore_metadata(&self, observations: &Observations) -> bool {
        let fixture = &observations.0["restore"];
        if self.role.as_deref() != Some("owner")
            || fixture["simulation"] != true
            || !fixture["upload"].is_object()
            || !fixture.as_object().is_some_and(|fields| {
                fields.keys().all(|key| {
                    matches!(key.as_str(), "simulation" | "upload" | "workers" | "ledger")
                })
            })
        {
            return false;
        }
        match self.path.as_str() {
            "/api/restore/upload" => self.body.is_none(),
            "/api/restore" => self.body.as_ref().is_some_and(|body| {
                body.as_object().is_some_and(|fields| fields.len() == 2)
                    && body["upload_id"] == "simulation-1"
                    && body["worker_id"].is_i64()
            }),
            _ => false,
        }
    }

    fn empty_service_probe(&self) -> bool {
        matches!(
            (self.method.as_str(), self.path.as_str()),
            ("GET", "/api/credentials/health")
                | ("DELETE", "/api/config/sample" | "/api/config/missing")
        )
    }

    fn request(self, observations: Observations) -> Result<Request<Body>> {
        // Restore metadata requires a scoped fixture as well as an allowed path.
        let denied = self.role.as_deref() != Some("owner") && self.body.is_none();
        let allowed = match (self.method.as_str(), self.path.as_str()) {
            _ if self.empty_service_probe() => self.body.is_none(),
            ("GET", "/api/users" | "/api/layers")
            | ("GET" | "POST", "/api/config")
            | (
                "POST",
                "/api/workers/7/runtime-choice"
                | "/api/workers/7/isolation-check"
                | "/api/workers/7/gvisor-check",
            ) => true,
            ("PATCH" | "DELETE", path) => path
                .strip_prefix("/api/users/")
                .is_some_and(|id| id.parse::<i64>().is_ok()),
            ("POST", "/api/restore" | "/api/restore/upload") => {
                denied || self.restore_metadata(&observations)
            }
            ("GET", "/api/docs") => denied,
            ("GET", "/api/openapi.json")
            | ("POST", "/api/workers/7/secure-vm/selftest" | "/api/workers/7/isolation") => {
                self.body.is_none()
            }
            _ => false,
        };
        if !allowed {
            return Err("outside the settings replay matrix".into());
        }
        let mut builder = Request::builder()
            .method(self.method.as_str())
            .uri(self.path)
            .extension(observations)
            .header(header::ACCEPT_LANGUAGE, "en")
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(role) = self.role {
            builder = builder.extension(Caller { uid: 1, role });
        }
        let body = if let Some(value) = self.body {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&value)?)
        } else {
            Body::empty()
        };
        Ok(builder.body(body)?)
    }
}

async fn replay(scenarios: Vec<Scenario>) -> Result<Vec<Value>> {
    let mut replies = Vec::new();
    for Scenario {
        group,
        fixture,
        steps,
    } in scenarios
    {
        if !matches!(
            group.as_str(),
            "user-directory" | "service-settings" | "worker-health" | "restore" | "api-docs"
        ) {
            return Err("unexpected settings fixture group".into());
        }
        // A POST earlier in the scenario could otherwise populate the service.
        if steps.iter().any(Step::empty_service_probe)
            && (group != "service-settings"
                || fixture != json!({"services":[{"slug":"sample","fields":[{"name":"slot"}]}]})
                || !steps.iter().all(Step::empty_service_probe))
        {
            return Err("expected only empty service observations".into());
        }
        let app = routes();
        let observations = Observations::for_group(group, fixture);
        for step in steps {
            let request = step.request(observations.clone())?;
            let (parts, body) = app.clone().oneshot(request).await?.into_parts();
            let content_type = parts
                .headers
                .get(header::CONTENT_TYPE)
                .map(|value| value.to_str())
                .transpose()?;
            let bytes = to_bytes(body, 1024 * 1024).await?;
            replies.push(json!([
                parts.status.as_u16(),
                content_type,
                std::str::from_utf8(&bytes)?
            ]));
        }
    }
    Ok(replies)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let scenarios = serde_json::from_reader(io::stdin().lock())?;
    let replies = replay(scenarios).await?;
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn edits_persist_within_one_scenario_and_callers_are_local() {
        let seed = json!({"users":[{"id":2,"username":"sample","role":"viewer"}]});
        let read = json!({"method":"GET","path":"/api/users","role":"owner"});
        let scenarios = serde_json::from_value(json!([
            {"group":"user-directory","fixture":seed,"steps":[
                {"method":"PATCH","path":"/api/users/2","role":"owner","body":{"role":"writer"}},
                {"method":"GET","path":"/api/users","role":null},
                read
            ]},
            {"group":"user-directory","fixture":seed,"steps":[read]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0][0], 200);
        assert_eq!(replies[1][0], 401);
        for (index, role) in [(2usize, "writer"), (3, "viewer")] {
            assert_eq!(replies[index][1], "application/json");
            let users: Value = serde_json::from_str(replies[index][2].as_str().unwrap()).unwrap();
            assert_eq!(users[0]["role"], role);
        }
    }

    #[tokio::test]
    async fn paths_select_handlers_and_only_the_named_fixture_is_visible() {
        let scenarios = serde_json::from_value(json!([{
            "group":"worker-health","fixture":{"users":[{"id":2,"username":"sample","role":"viewer"}]},
            "steps":[
                {"method":"GET","path":"/api/users","role":"owner"},
                {"method":"GET","path":"/api/users","role":"writer"},
                {"method":"GET","path":"/api/layers","role":"reader"}
            ]
        }])).unwrap();
        let replies = replay(scenarios).await.unwrap();
        assert_eq!(replies[0], json!([200, "application/json", "[]"]));
        assert_eq!(replies[1][0], 403);
        assert_eq!(replies[2][0], 200);
    }

    #[tokio::test]
    async fn reports_settings_and_denials_reach_their_handlers() {
        let scenarios = serde_json::from_value(json!([
            {"group":"worker-health","fixture":{"workers":[{
                "id":7,"has_url":true,"status":"online",
                "isolation":{"check":{"findings":[],"complete":true}}
            }]},"steps":[{"method":"POST","path":"/api/workers/7/isolation-check","role":"owner"}]},
            {"group":"service-settings","fixture":{"config":{"power_currency":"EUR"}},
             "steps":[{"method":"GET","path":"/api/config","role":"owner"}]},
            {"group":"api-docs","fixture":{},
             "steps":[{"method":"GET","path":"/api/openapi.json","role":"viewer"}]},
            {"group":"restore","fixture":{},
             "steps":[{"method":"POST","path":"/api/restore/upload","role":null}]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        assert_eq!(replies.len(), 4);
        let body =
            |i: usize| serde_json::from_str::<Value>(replies[i][2].as_str().unwrap()).unwrap();
        assert_eq!(body(0)["status"], "isolated");
        assert_eq!(body(1)["power_currency"], "EUR");
        assert_eq!(replies[2][0], 403);
        assert_eq!(replies[3][0], 401);
    }

    #[tokio::test]
    async fn owner_reports_use_only_observations_and_schema_excludes_hidden_paths() {
        let scenarios = serde_json::from_value(json!([
            {"group":"worker-health","fixture":{"workers":[{
                "id":7,"status":"online","has_url":true,"isolation":{
                    "selftest":{"confirmed_worker":true,"secure_vm":true,"accepted":true},
                    "enable":{"applied":true,"backend":"nft","applied_at":123.25,"outside":[
                        {"name":"beta","running":false},{"name":"alpha","running":false},
                        {"name":"alpha","running":true}
                    ]}
                }
            }]},"steps":[
                {"method":"POST","path":"/api/workers/7/secure-vm/selftest","role":"owner"},
                {"method":"POST","path":"/api/workers/7/isolation","role":"owner"}
            ]},
            {"group":"api-docs","fixture":{"schema":{
                "openapi":"3.1.0","info":{"title":"Sample","version":"1"},
                "paths":{"/api/docs":{"get":{}},"/api/openapi.json":{"get":{}},"/api/sample":{"get":{}}}
            }},"steps":[{"method":"GET","path":"/api/openapi.json","role":"owner"}]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        let expected = [
            json!({"status":"asked"}),
            json!({
                "mode":"on","network":"cashpilot-isolated","guard":{},"unfenced":[],
                "fence":{"state":"applied","backend":"nft","error":"","applied_at":123.25},
                "earners_outside":["alpha"],"earners_outside_restarting":[],"earners_outside_stopped":["beta"]
            }),
            json!({
                "openapi":"3.1.0","info":{"title":"Sample","version":"1"},
                "paths":{"/api/sample":{"get":{}}}
            }),
        ];
        assert_eq!(replies.len(), expected.len());
        for (reply, body) in replies.iter().zip(expected) {
            assert_eq!(reply[0], 200);
            assert_eq!(reply[1], "application/json");
            assert_eq!(
                serde_json::from_str::<Value>(reply[2].as_str().unwrap()).unwrap(),
                body
            );
        }
    }

    #[tokio::test]
    async fn restore_selection_requires_a_preview_in_the_same_scenario() {
        let fixture = json!({
            "simulation":true,
            "upload":{"bytes":256,"sha256":"a".repeat(64),"header_bytes":128,
                      "valid_header":true,"version":1,"mode":"passphrase","slug":"mysterium"},
            "workers":[{"id":7,"name":"alpha","status":"online","features":["state_restore"]}]
        });
        let upload = json!({"method":"POST","path":"/api/restore/upload","role":"owner"});
        let choose = json!({"method":"POST","path":"/api/restore","role":"owner",
                            "body":{"upload_id":"simulation-1","worker_id":7}});
        let scenarios = serde_json::from_value(json!([
            {"group":"restore","fixture":fixture,"steps":[upload,choose]},
            {"group":"restore","fixture":fixture,"steps":[choose]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        assert_eq!(replies.len(), 3);
        for (reply, status) in replies.iter().zip([200, 400, 404]) {
            assert_eq!(reply[0], status);
            assert_eq!(reply[1], "application/json");
        }
        let body =
            |i: usize| serde_json::from_str::<Value>(replies[i][2].as_str().unwrap()).unwrap();
        assert_eq!(
            body(0),
            json!({
                "upload_id":"simulation-1","slug":"mysterium","service":"MystNodes",
                "bytes":256,"sha256":"a".repeat(64),"known":false,"history":[],
                "live_ids":[],"live_on":[],"runs_on":[],"container":"cashpilot-mysterium",
                "creates":[{"target":"/var/lib/mysterium-node","volume":"mysterium-data"}],
                "workers":[{"id":7,"name":"alpha","ok":true,"why":"","plain_http":false}]
            })
        );
        assert_eq!(body(1)["detail"]["error"], "restore_confirm_required");
        assert_eq!(
            body(2),
            json!({"detail":"That backup file is no longer here. Choose it again."})
        );
    }

    #[test]
    fn restore_metadata_rejects_payloads_extra_fields_and_outcomes() {
        let fixture = json!({"simulation":true,"upload":{}});
        let step = Step {
            method: "POST".into(),
            path: "/api/restore/upload".into(),
            role: Some("owner".into()),
            body: Some(json!({})),
        };
        let observations = Observations::for_group("restore", fixture.clone());
        assert!(step.request(observations.clone()).is_err());
        let mut step = Step {
            method: "POST".into(),
            path: "/api/restore".into(),
            role: Some("owner".into()),
            body: Some(json!({"upload_id":"simulation-1","worker_id":7,"extra":true})),
        };
        assert!(!step.restore_metadata(&observations));
        step.body = Some(json!({"upload_id":"simulation-1","worker_id":7}));
        assert!(!step.restore_metadata(&Observations::for_group("api-docs", fixture.clone())));
        let mut with_outcome = fixture;
        with_outcome["outcome"] = json!({"kind":"restored","files":1,"started":true});
        assert!(
            step.request(Observations::for_group("restore", with_outcome))
                .is_err()
        );
    }

    #[tokio::test]
    async fn empty_service_probes_reject_seeded_settings_and_mixed_writes() {
        let clear = json!({"method":"DELETE","path":"/api/config/sample","role":"owner"});
        let save = json!({"method":"POST","path":"/api/config","role":"owner",
                          "body":{"data":{"sample_signup_bonus":"1"}}});
        let empty = json!({"services":[{"slug":"sample","fields":[{"name":"slot"}]}]});
        let mut seeded = empty.clone();
        seeded["config"] = json!({"sample_signup_bonus":"1"});
        for (fixture, steps) in [(seeded, json!([clear])), (empty, json!([save, clear]))] {
            let scenarios = serde_json::from_value(json!([{
                "group":"service-settings","fixture":fixture,"steps":steps
            }]))
            .unwrap();
            assert!(replay(scenarios).await.is_err());
        }
    }

    #[test]
    fn rejects_bodies_on_observation_only_routes() {
        for (method, path) in [
            ("GET", "/api/credentials/health"),
            ("DELETE", "/api/config/sample"),
            ("DELETE", "/api/config/missing"),
            ("GET", "/api/openapi.json"),
            ("POST", "/api/workers/7/secure-vm/selftest"),
            ("POST", "/api/workers/7/isolation"),
        ] {
            let step = Step {
                method: method.into(),
                path: path.into(),
                role: Some("owner".into()),
                body: Some(json!({})),
            };
            assert!(step.request(Observations::default()).is_err());
        }
    }

    #[test]
    fn rejects_unlisted_paths_and_owner_restore_or_html() {
        for (method, path) in [
            ("DELETE", "/api/config/other"),
            ("GET", "/api/status"),
            ("GET", "//example.invalid/api/users"),
            ("GET", "/api/docs"),
            ("POST", "/api/restore/upload"),
            ("POST", "/api/restore"),
        ] {
            let step = Step {
                method: method.into(),
                path: path.into(),
                role: Some("owner".into()),
                body: None,
            };
            assert!(step.request(Observations::default()).is_err());
        }
    }
}

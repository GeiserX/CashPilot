//! Offline Tower adapter. Only router clones within one scenario share writes.
#![forbid(unsafe_code)]

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{error::Error, io};
use tower::ServiceExt;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Group {
    UserDirectory,
    ServiceSettings,
    WorkerHealth,
    Restore,
    ApiDocs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    group: Group,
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

impl Group {
    fn router(self, fixture: Value) -> Router {
        macro_rules! select {
            ($api:ident) => {
                $api::routes().layer(Extension($api::Fixture(fixture)))
            };
        }
        match self {
            Self::UserDirectory => select!(cashpilot_user_directory_api),
            Self::ServiceSettings => select!(cashpilot_service_settings_api),
            Self::WorkerHealth => select!(cashpilot_worker_health_api),
            Self::Restore => select!(cashpilot_restore_api),
            Self::ApiDocs => select!(cashpilot_api_docs_api),
        }
    }

    fn request(self, step: Step) -> Result<Request<Body>> {
        let denied = step.role.as_deref() != Some("owner") && step.body.is_none();
        let allowed = match (self, step.method.as_str(), step.path.as_str()) {
            (Self::UserDirectory, "GET", "/api/users")
            | (Self::ServiceSettings, "GET" | "POST", "/api/config")
            | (Self::WorkerHealth, "GET", "/api/layers")
            | (
                Self::WorkerHealth,
                "POST",
                "/api/workers/7/runtime-choice"
                | "/api/workers/7/isolation-check"
                | "/api/workers/7/gvisor-check",
            ) => true,
            (Self::UserDirectory, "PATCH" | "DELETE", path) => path
                .strip_prefix("/api/users/")
                .is_some_and(|id| id.parse::<i64>().is_ok()),
            (Self::Restore, "POST", "/api/restore" | "/api/restore/upload")
            | (Self::ApiDocs, "GET", "/api/openapi.json" | "/api/docs")
            | (
                Self::WorkerHealth,
                "POST",
                "/api/workers/7/secure-vm/selftest" | "/api/workers/7/isolation",
            ) => denied,
            _ => false,
        };
        if !allowed {
            return Err("outside the settings replay matrix".into());
        }
        let mut builder = Request::builder()
            .method(step.method.as_str())
            .uri(step.path)
            .header(header::ACCEPT_LANGUAGE, "en")
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(role) = step.role {
            macro_rules! caller {
                ($api:ident) => {
                    builder.extension($api::Caller { uid: 1, role })
                };
            }
            builder = match self {
                Self::UserDirectory => caller!(cashpilot_user_directory_api),
                Self::ServiceSettings => caller!(cashpilot_service_settings_api),
                Self::WorkerHealth => caller!(cashpilot_worker_health_api),
                Self::Restore => caller!(cashpilot_restore_api),
                Self::ApiDocs => caller!(cashpilot_api_docs_api),
            };
        }
        let body = if let Some(value) = step.body {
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
        let app = group.router(fixture);
        for step in steps {
            let request = group.request(step)?;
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
    async fn group_selection_preserves_report_inputs_and_denials() {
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

    #[test]
    fn rejects_unlisted_paths_and_owner_restore() {
        for (group, method, path) in [
            (Group::ServiceSettings, "GET", "/api/users"),
            (Group::UserDirectory, "GET", "//example.invalid/api/users"),
            (Group::Restore, "POST", "/api/restore/upload"),
            (Group::Restore, "POST", "/api/restore"),
        ] {
            let step = Step {
                method: method.into(),
                path: path.into(),
                role: Some("owner".into()),
                body: None,
            };
            assert!(group.request(step).is_err());
        }
    }
}

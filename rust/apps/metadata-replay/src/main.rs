//! Fixed public observations and forms only. No listener, URL or caller-supplied HTTP payload.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_server_application::{Caller, Observations, routes};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, error::Error, io};
use tower::ServiceExt;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    fixtures: HashMap<String, Value>,
    requests: HashMap<String, Form>,
}

#[derive(Deserialize)]
struct Form(String, String, #[serde(default)] Option<Value>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    group: String,
    fixture: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    request: String,
    role: Option<String>,
}

impl Form {
    fn request(&self, observations: Observations, role: Option<String>) -> Result<Request<Body>> {
        let Form(method, path, body) = self;
        let mut request = Request::builder()
            .method(method.as_str())
            .uri(path.as_str())
            .extension(observations)
            .header(header::ACCEPT_LANGUAGE, "en")
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(role) = role {
            if !matches!(
                role.as_str(),
                "owner" | "viewer" | "writer" | "reader" | "fleet"
            ) {
                return Err("unknown role".into());
            }
            request = request.extension(Caller { uid: 1, role });
        }
        let body = if let Some(value) = body {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(value)?)
        } else {
            Body::empty()
        };
        Ok(request.body(body)?)
    }
}

async fn replay(scenarios: Vec<Scenario>) -> Result<Vec<Value>> {
    let inputs: HashMap<String, Inputs> =
        serde_json::from_str(include_str!("../../../compat/metadata-http/inputs.json"))?;
    let mut replies = Vec::new();
    for Scenario {
        group,
        fixture,
        steps,
    } in scenarios
    {
        let inputs = inputs.get(&group).ok_or("unknown group")?;
        let fixture = inputs.fixtures.get(&fixture).ok_or("unknown fixture")?;
        // The embedded group scopes the fixture and allowed forms. Axum dispatches each form.
        let observations = Observations::for_group(group, fixture.clone());
        let app = routes();
        for Step { request, role } in steps {
            let form = inputs.requests.get(&request).ok_or("unknown form")?;
            let request = form.request(observations.clone(), role)?;
            let (parts, body) = app.clone().oneshot(request).await?.into_parts();
            let content_type = parts
                .headers
                .get(header::CONTENT_TYPE)
                .map(|v| v.to_str())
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
    async fn changes_and_roles_stay_local() {
        let read = json!({"request":"read","role":"owner"});
        let scenarios = serde_json::from_value(json!([
            {"group":"supporter","fixture":"named","steps":[
                read, {"request":"remove","role":"viewer"}, read,
                {"request":"remove","role":"owner"}, {"request":"read","role":null}, read
            ]},
            {"group":"supporter","fixture":"named","steps":[read]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        let statuses: Vec<_> = replies.iter().map(|r| r[0].as_u64().unwrap()).collect();
        assert_eq!(statuses, [200, 403, 200, 200, 401, 200, 200]);
        for (index, stored) in [(0usize, true), (2, true), (3, false), (5, false), (6, true)] {
            assert_eq!(replies[index][1], "application/json");
            let body: Value = serde_json::from_str(replies[index][2].as_str().unwrap()).unwrap();
            assert_eq!(body["stored"], stored);
        }
    }

    #[tokio::test]
    async fn supporter_saves_replace_only_this_scenarios_public_view() {
        let read = json!({"request":"read","role":"owner"});
        let save = json!({"request":"save","role":"owner"});
        let scenarios = serde_json::from_value(json!([
            {"group":"supporter","fixture":"save-named","steps":[
                {"request":"save","role":"writer"}, read, save,
                {"request":"invalid","role":"owner"}, read
            ]},
            {"group":"supporter","fixture":"replace-unnamed","steps":[read, save, read]},
            {"group":"supporter","fixture":"refused","steps":[save, read]},
            {"group":"supporter","fixture":"save-named","steps":[read]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        let statuses: Vec<_> = replies.iter().map(|r| r[0].as_u64().unwrap()).collect();
        assert_eq!(
            statuses,
            [403, 200, 200, 400, 200, 200, 200, 200, 400, 200, 200]
        );
        let body =
            |i: usize| serde_json::from_str::<Value>(replies[i][2].as_str().unwrap()).unwrap();
        assert_eq!(
            body(1),
            json!({"supporter":false,"stored":false,"name":null,"issued":null})
        );
        assert_eq!(
            body(2),
            json!({"supporter":true,"stored":true,"name":"Demo Café","issued":"2024-02-29"})
        );
        assert_eq!(body(4), body(2));
        assert_eq!(body(5)["name"], "Sample Club");
        assert_eq!(
            body(6),
            json!({"supporter":true,"stored":true,"name":null,"issued":"2025-01-02"})
        );
        assert_eq!(body(7), body(6));
        assert_eq!(body(9), body(5));
        assert_eq!(body(10), body(1));
    }

    #[tokio::test]
    async fn metadata_routes_receive_their_own_public_observations() {
        let scenarios = serde_json::from_value(json!([
            {"group":"proxy-directory","fixture":"directory","steps":[
                {"request":"read","role":"owner"},{"request":"remove-used","role":"owner"}]},
            {"group":"compose","fixture":"catalog","steps":[
                {"request":"single","role":"viewer"},{"request":"bad-arch","role":"owner"}]},
            {"group":"score-history","fixture":"labels","steps":[
                {"request":"read","role":"viewer"},{"request":"read","role":"owner"}]},
            {"group":"identity-metadata","fixture":"ledger","steps":[
                {"request":"read","role":"owner"},{"request":"remove-active","role":"owner"}]},
            {"group":"enrollment","fixture":"history","steps":[
                {"request":"live","role":"owner"},{"request":"revoke","role":"owner"},
                {"request":"live","role":"owner"}]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        let statuses: Vec<_> = replies.iter().map(|r| r[0].as_u64().unwrap()).collect();
        assert_eq!(
            statuses,
            [200, 409, 200, 400, 200, 200, 200, 409, 200, 200, 200]
        );
        let body =
            |i: usize| serde_json::from_str::<Value>(replies[i][2].as_str().unwrap()).unwrap();
        assert_eq!(body(0)["proxies"][0]["name"], "Amber");
        assert_eq!(replies[2][1], "text/plain; charset=utf-8");
        assert!(
            replies[2][2]
                .as_str()
                .unwrap()
                .contains("preview-alpha:one")
        );
        assert!(body(4)["scores"].get("exit-amber").is_none());
        assert!(body(5)["scores"]["exit-amber"].is_object());
        assert_eq!(body(6)[0]["label"], "Display name");
        assert_eq!(body(8)["state"], "live");
        assert_eq!(body(10)["state"], "revoked");
    }

    #[tokio::test]
    async fn copy_observations_and_resets_stay_in_their_scenario() {
        let read = json!({"request":"read","role":"owner"});
        let reset = json!({"request":"reset","role":"owner"});
        let scenarios = serde_json::from_value(json!([
            {"group":"proxy-directory","fixture":"inventory","steps":[
                {"request":"recorded-needs","role":"owner"},
                {"request":"add-copy","role":"writer"}, read,
                {"request":"add-copy","role":"owner"}, read
            ]},
            {"group":"proxy-directory","fixture":"capped","steps":[
                {"request":"reset","role":"reader"}, {"request":"start","role":"owner"},
                reset, read, reset, {"request":"retire","role":"owner"}, read
            ]},
            {"group":"proxy-directory","fixture":"capped","steps":[
                read, {"request":"stop","role":"owner"}, reset
            ]}
        ]))
        .unwrap();
        let replies = replay(scenarios).await.unwrap();
        let statuses: Vec<_> = replies.iter().map(|r| r[0].as_u64().unwrap()).collect();
        assert_eq!(
            statuses,
            [
                200, 403, 200, 200, 200, 403, 409, 200, 200, 200, 200, 200, 200, 200, 200
            ]
        );
        let body =
            |i: usize| serde_json::from_str::<Value>(replies[i][2].as_str().unwrap()).unwrap();
        assert_eq!(body(0)["volumes"], json!(["third-p3"]));
        assert_eq!(body(2)["proxies"][0]["copies"], json!([]));
        assert_eq!(
            body(4)["proxies"][0]["copies"][0]["acknowledged"],
            json!(["account_risk"])
        );
        assert_eq!(body(7)["started"], json!(["alpha on worker 7"]));
        assert_eq!(body(8)["proxies"][0]["cap"]["period_start"], "2025-02-04");
        assert_eq!(body(8)["proxies"][0]["copies"][0]["stopped_by_cap"], false);
        assert_eq!(body(9)["started"], json!([]));
        assert_eq!(body(11)["proxies"][0]["copies"], json!([]));
        assert_eq!(body(12)["proxies"][0]["copies"][0]["stopped_by_cap"], true);
        assert_eq!(body(14)["started"], json!([]));
    }

    #[tokio::test]
    async fn only_embedded_groups_fixtures_forms_and_trusted_roles_are_allowed() {
        for (group, fixture, request, role) in [
            ("catalog", "empty", "read", "owner"),
            ("supporter", "unknown", "read", "owner"),
            ("supporter", "empty", "single", "owner"),
            ("supporter", "empty", "/api/services", "owner"),
            ("supporter", "empty", "read", "unknown"),
            ("proxy-directory", "inventory", "test", "owner"),
            (
                "proxy-directory",
                "capped",
                "/api/proxies/3/reset-usage",
                "owner",
            ),
            ("supporter", "empty", "retire", "owner"),
        ] {
            let scenarios = serde_json::from_value(json!([{
                "group":group,"fixture":fixture,"steps":[{"request":request,"role":role}]
            }]))
            .unwrap();
            assert!(replay(scenarios).await.is_err());
        }
    }
}

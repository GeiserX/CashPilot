//! Fixed public observations and forms only. No listener, URL or caller-supplied HTTP payload.
#![forbid(unsafe_code)]

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, error::Error, io};
use tower::ServiceExt;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Group {
    ProxyDirectory,
    Compose,
    ScoreHistory,
    Supporter,
    IdentityMetadata,
    Enrollment,
}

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
    group: Group,
    fixture: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    request: String,
    role: Option<String>,
}

fn router(group: Group, fixture: &Value) -> Router {
    macro_rules! select {
        ($api:ident) => {{ $api::routes().layer(Extension($api::Fixture(fixture.clone()))) }};
    }
    match group {
        Group::ProxyDirectory => select!(cashpilot_proxy_directory_api),
        Group::Compose => select!(cashpilot_compose_api),
        Group::ScoreHistory => select!(cashpilot_score_history_api),
        Group::Supporter => select!(cashpilot_supporter_api),
        Group::IdentityMetadata => select!(cashpilot_identity_metadata_api),
        Group::Enrollment => select!(cashpilot_enrollment_api),
    }
}

impl Form {
    fn request(&self) -> Result<Request<Body>> {
        let Form(method, path, body) = self;
        let mut request = Request::builder()
            .method(method.as_str())
            .uri(path.as_str())
            .header(header::ACCEPT_LANGUAGE, "en")
            .header(header::ACCEPT_ENCODING, "identity");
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
    let inputs: HashMap<Group, Inputs> =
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
        let app = router(group, fixture);
        for Step { request, role } in steps {
            let form = inputs.requests.get(&request).ok_or("unknown form")?;
            let mut request = form.request()?;
            if let Some(role) = role {
                if !matches!(
                    role.as_str(),
                    "owner" | "viewer" | "writer" | "reader" | "fleet"
                ) {
                    return Err("unknown role".into());
                }
                macro_rules! caller {
                    ($api:ident) => {{
                        request
                            .extensions_mut()
                            .insert($api::Caller { uid: 1, role });
                    }};
                }
                match group {
                    Group::ProxyDirectory => caller!(cashpilot_proxy_directory_api),
                    Group::Compose => caller!(cashpilot_compose_api),
                    Group::ScoreHistory => caller!(cashpilot_score_history_api),
                    Group::Supporter => caller!(cashpilot_supporter_api),
                    Group::IdentityMetadata => caller!(cashpilot_identity_metadata_api),
                    Group::Enrollment => caller!(cashpilot_enrollment_api),
                }
            }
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
    async fn selected_routers_receive_their_own_public_observations() {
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
    async fn rejects_unlisted_forms_and_fixtures() {
        for (fixture, request) in [("empty", "unknown"), ("unknown", "read")] {
            let scenarios = serde_json::from_value(json!([{
                "group":"supporter","fixture":fixture,"steps":[{"request":request,"role":"owner"}]
            }]))
            .unwrap();
            assert!(replay(scenarios).await.is_err());
        }
    }
}

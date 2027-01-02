#![cfg(feature = "server")]

use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use cashpilot_desktop_instances::*;
use cashpilot_desktop_instances_api::*;
use cashpilot_server_auth::{AuthMethod, Principal, Role};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// Writes down each call that reaches a worker.
#[derive(Default, Clone)]
struct Fake(Arc<Mutex<Vec<String>>>);

impl Fake {
    fn one(&self, call: String) -> Result<DesktopInstance, RuntimeError> {
        self.0.lock().unwrap().push(call);
        Ok(DesktopInstance {
            id: InstanceId::new("default").unwrap(),
            name: "Browser".into(),
            status: InstanceStatus::Stopped,
            status_detail: None,
            status_reason: None,
            warnings: vec![],
            route: Route::Fenced,
            extensions: vec![],
            security: None,
            chrome_version: None,
            update_available: false,
        })
    }
}

#[async_trait]
impl DesktopRuntime for Fake {
    async fn list(&self) -> Result<Vec<DesktopInstance>, RuntimeError> {
        self.one("list".into()).map(|one| vec![one])
    }
    async fn get(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.one(format!("get {id}"))
    }
    async fn create(&self, r: CreateDesktop) -> Result<DesktopInstance, RuntimeError> {
        self.one(format!("create {}", r.name))
    }
    async fn update(
        &self,
        id: &InstanceId,
        _: UpdateDesktop,
    ) -> Result<DesktopInstance, RuntimeError> {
        self.one(format!("update {id}"))
    }
    async fn start(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.one(format!("start {id}"))
    }
    async fn stop(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.one(format!("stop {id}"))
    }
    async fn update_image(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.one(format!("update_image {id}"))
    }
    async fn set_extensions(
        &self,
        id: &InstanceId,
        slugs: Vec<String>,
    ) -> Result<DesktopInstance, RuntimeError> {
        self.one(format!("extensions {id} {slugs:?}"))
    }
    async fn verify(&self, id: &InstanceId) -> Result<Option<SecurityScorecard>, RuntimeError> {
        self.one(format!("verify {id}")).map(|one| one.security)
    }
    async fn delete(&self, id: &InstanceId, profile: Profile) -> Result<(), RuntimeError> {
        self.one(format!("delete {id} {profile:?}")).map(|_| ())
    }
}

#[async_trait]
impl DesktopFleet for Fake {
    async fn worker(&self, worker_id: i64) -> Result<Arc<dyn DesktopRuntime>, RuntimeError> {
        match worker_id {
            7 => Ok(Arc::new(self.clone())),
            _ => Err(RuntimeError::NotFound("That worker".into())),
        }
    }
}

const ROUTES: [(&str, &str, &str); 10] = [
    ("GET", "", ""),
    ("POST", "", r#"{"name":"Browser"}"#),
    ("GET", "/default", ""),
    ("PATCH", "/default", "{}"),
    ("DELETE", "/default", ""),
    ("POST", "/default/start", ""),
    ("POST", "/default/stop", ""),
    ("POST", "/default/update-image", ""),
    ("PUT", "/default/extensions", r#"{"extensions":["grass"]}"#),
    ("POST", "/default/verify", ""),
];

async fn send(app: &Router, role: Option<Role>, method: &str, uri: &str, body: &str) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    if let Some(role) = role {
        request.extensions_mut().insert(Principal {
            uid: 1,
            username: "someone".into(),
            role,
            method: AuthMethod::Session,
        });
    }
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn only_an_owner_or_a_writer_reaches_a_worker() {
    let fake = Fake::default();
    let app = server_routes(Arc::new(fake.clone()));
    for (method, path, body) in ROUTES {
        let uri = format!("/api/workers/7/desktops{path}");
        for (role, want) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(Role::Viewer), StatusCode::FORBIDDEN),
            (Some(Role::Reader), StatusCode::FORBIDDEN),
            (Some(Role::Fleet), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(
                send(&app, role, method, &uri, body).await,
                want,
                "{method} {uri} {role:?}"
            );
        }
        assert!(
            fake.0.lock().unwrap().is_empty(),
            "{method} {uri} reached the worker"
        );
        for role in [Role::Owner, Role::Writer] {
            assert!(
                send(&app, Some(role), method, &uri, body)
                    .await
                    .is_success(),
                "{method} {uri}"
            );
        }
        assert_eq!(fake.0.lock().unwrap().drain(..).count(), 2);
    }
    let elsewhere = "/api/workers/8/desktops";
    assert_eq!(
        send(&app, Some(Role::Owner), "GET", elsewhere, "").await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn deleting_the_profile_must_be_asked_for_by_name() {
    let fake = Fake::default();
    let app = worker_routes(Arc::new(fake.clone()));
    for (query, want, call) in [
        ("", 204, Some("delete default Keep")),
        ("?delete_profile=false", 204, Some("delete default Keep")),
        ("?delete_profile=true", 204, Some("delete default Delete")),
        ("?delete_profile=1", 400, None),
        ("?deleteprofile=true", 400, None),
    ] {
        let uri = format!("/api/desktops/default{query}");
        assert_eq!(
            send(&app, None, "DELETE", &uri, "").await.as_u16(),
            want,
            "{uri}"
        );
        assert_eq!(fake.0.lock().unwrap().pop().as_deref(), call, "{uri}");
    }
}

#[tokio::test]
async fn a_bad_id_or_body_never_reaches_the_runtime() {
    let fake = Fake::default();
    let app = worker_routes(Arc::new(fake.clone()));
    for (method, path, body) in [
        ("GET", "/..%2F..%2Fetc", ""),
        ("GET", "/UPPER", ""),
        ("POST", "", r#"{"name":"x","image":"evil"}"#),
        ("POST", "", r#"{"name":"x","route":{"via":"host"}}"#),
        ("POST", "", r#"{"name":"x","route":{"via":"unknown"}}"#),
        ("PATCH", "/default", r#"{"route":{"via":"host"}}"#),
        ("PATCH", "/default", r#"{"colour":"red"}"#),
        // The owner named a proxy, so this may not quietly use the worker's own line.
        (
            "POST",
            "",
            r#"{"name":"x","route":{"via":"fenced","proxy_id":7}}"#,
        ),
        (
            "PATCH",
            "/default",
            r#"{"route":{"via":"fenced","proxy_id":7}}"#,
        ),
        (
            "POST",
            "",
            r#"{"name":"x","route":{"via":"proxy","proxy_id":7,"only":"tcp"}}"#,
        ),
        (
            "PUT",
            "/default/extensions",
            r#"{"extensions":[],"force":true}"#,
        ),
    ] {
        let uri = format!("/api/desktops{path}");
        assert_eq!(
            send(&app, None, method, &uri, body).await,
            StatusCode::BAD_REQUEST,
            "{uri} {body}"
        );
    }
    assert!(fake.0.lock().unwrap().is_empty());
}

#[test]
fn a_request_names_a_known_route_and_an_answer_may_say_more() {
    let create = |route: &str| {
        let body = format!(r#"{{"name":"x","route":{route}}}"#);
        serde_json::from_str::<CreateDesktop>(&body).unwrap().route
    };
    assert_eq!(create(r#"{"via":"fenced"}"#), Route::Fenced);
    let proxy = Route::Proxy { proxy_id: 7 };
    assert_eq!(create(r#"{"via":"proxy","proxy_id":7}"#), proxy);

    let update = |body: &str| serde_json::from_str::<UpdateDesktop>(body).unwrap().route;
    assert_eq!(update("{}"), None);
    assert_eq!(update(r#"{"route":null}"#), None);
    let body = r#"{"route":{"via":"proxy","proxy_id":7}}"#;
    assert_eq!(update(body), Some(proxy));

    // From a worker that is newer than this server.
    let answer = r#"{"via":"fenced","later":1}"#;
    assert_eq!(
        serde_json::from_str::<Route>(answer).unwrap(),
        Route::Fenced
    );
}

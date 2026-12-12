use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header, request::Builder},
    response::Response,
};
use cashpilot_server_application::{Caller, Observations, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

fn caller(uid: i64, role: &str) -> Caller {
    Caller {
        uid,
        role: role.into(),
    }
}

async fn send(app: &Router, builder: Builder, body: &'static str, status: u16) -> Response {
    let request = builder.body(Body::from(body)).unwrap();
    let method = request.method().clone();
    let uri = request.uri().clone();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), status, "{method} {uri}");
    response
}

async fn json_body(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn every_canonical_method_reaches_its_group_guard() {
    let app = routes();
    for (method, path) in [
        ("GET", "/api/services"),
        ("GET", "/api/services/available"),
        ("GET", "/api/services/deployed"),
        ("GET", "/api/services/demo"),
        ("GET", "/api/collectors/meta"),
        ("GET", "/api/earnings"),
        ("GET", "/api/exchange-rates"),
        ("GET", "/api/services/demo/per-node-earnings"),
        ("GET", "/api/services/demo/producer-state"),
        ("POST", "/api/reminders/tax-export/done"),
        ("GET", "/api/audit"),
        ("GET", "/api/activity/summary"),
        ("GET", "/api/activity/container?container=demo"),
        ("POST", "/api/activity/settings"),
        ("POST", "/api/activity/delete"),
        ("POST", "/api/activity/asn/refresh"),
        ("GET", "/api/update-status"),
        ("GET", "/api/update-info"),
        ("POST", "/api/update"),
        ("GET", "/api/env-info"),
        ("GET", "/api/image-updates"),
        ("PUT", "/api/image-updates"),
        ("POST", "/api/image-updates/run"),
        ("GET", "/api/payout-registry"),
        ("GET", "/api/payout-balances"),
        ("GET", "/api/payout-receipts"),
        ("POST", "/api/payout-registry/demo/backup-confirm"),
        (
            "DELETE",
            "/api/payout-registry/demo/backup-confirm?worker_id=1",
        ),
        ("GET", "/api/fleet/summary"),
        ("GET", "/api/fleet/economics"),
        ("GET", "/api/usage"),
        ("GET", "/api/fleet/egress-groups"),
        ("GET", "/api/fleet/isolation-guide"),
    ] {
        // The activity writes validate their body before the inline owner
        // check, as FastAPI does, so they need a valid body to reach it.
        let body = match path {
            "/api/activity/settings" => r#"{"worker_id":1,"enabled":true}"#,
            "/api/activity/delete" => r#"{"worker_id":1}"#,
            _ => "",
        };
        let request = || {
            let builder = Request::builder().method(method).uri(path);
            if body.is_empty() {
                builder
            } else {
                builder.header(header::CONTENT_TYPE, "application/json")
            }
        };
        send(&app, request(), body, 401).await;
        send(&app, request().extension(caller(2, "fleet")), body, 403).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn paths_select_static_detail_and_nested_views_with_independent_inputs() {
    let app = routes();
    let observations = Observations(json!({
        "catalog":{"custom_services":{"custom-demo":{"name":"Example","image":"demo:1"}}},
        "readings":{"services":{"available":{}}},
        "fleet-summary":{"workers":[{"id":1,"status":"online"}]},
        "activity":{"audit_events":[{"id":42}]}
    }));
    let get = |path: &'static str| {
        Request::get(path)
            .extension(caller(1, "owner"))
            .extension(observations.clone())
    };
    for path in ["/api/services/available", "/api/services/deployed"] {
        assert!(
            json_body(send(&app, get(path), "", 200).await)
                .await
                .is_array()
        );
    }
    for (path, pointer, expected) in [
        ("/api/services/custom-demo", "/name", json!("Example")),
        (
            "/api/services/available/producer-state",
            "/slug",
            json!("available"),
        ),
        ("/api/fleet/summary", "/online_workers", json!(1)),
        ("/api/audit?group=catalog", "/0/id", json!(42)),
    ] {
        let body = json_body(send(&app, get(path), "", 200).await).await;
        assert_eq!(body.pointer(pointer), Some(&expected), "{path}");
    }
    send(&app, get("/api/unknown?group=activity"), "", 404).await;
    let response = send(&app, Request::post("/api/earnings"), "", 405).await;
    assert_eq!(response.headers()[header::ALLOW], "GET");
    let response = send(&app, get("/api/audit/?limit=2"), "", 307).await;
    assert_eq!(response.headers()[header::LOCATION], "/api/audit?limit=2");
}

#[tokio::test(flavor = "current_thread")]
async fn identity_and_observations_belong_to_one_request() {
    let app = routes();
    let path = "/api/services/custom-demo";
    let fixture = Observations(json!({"catalog":{"custom_services":{
        "custom-demo":{"name":"Example","image":"demo:1","command":"owner-only"}
    }}}));
    for (who, expected) in [
        (caller(1, "owner"), "owner-only"),
        (caller(2, "viewer"), ""),
    ] {
        let request = Request::get(path).extension(who).extension(fixture.clone());
        let body = json_body(send(&app, request, "", 200).await).await;
        assert_eq!(body["definition"]["command"], expected);
    }
    send(
        &app,
        Request::get(path).extension(caller(2, "viewer")),
        "",
        404,
    )
    .await;
    let request = || {
        Request::post("/api/activity/asn/refresh?uid=1&role=owner")
            .header("x-role", "owner")
            .extension(Observations(json!({"activity":{"uid":1,"role":"owner"}})))
            .extension(cashpilot_activity_api::Caller {
                uid: 1,
                role: "owner".into(),
            })
    };
    for uid in [0, 12] {
        let response = send(&app, request().extension(caller(uid, "owner")), "", 200).await;
        assert_eq!(
            response
                .extensions()
                .get::<cashpilot_activity_api::RefreshIntent>()
                .unwrap()
                .uid,
            uid
        );
    }
    let body = r#"{"uid":1,"role":"owner"}"#;
    send(&app, request(), body, 401).await;
    send(&app, request().extension(caller(2, "viewer")), body, 403).await;
}

#[tokio::test(flavor = "current_thread")]
async fn put_preserves_body_validation_and_settings_across_clones() {
    let app = routes();
    let path = "/api/image-updates";
    let put = || {
        Request::put(path)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(caller(1, "owner"))
            .extension(Observations(
                json!({"updates":{"config":{"image_updates":{"last_run":"2026-01-02"}}}}),
            ))
    };
    let saved = json_body(send(&app, put(), r#"{"mode":"notify","hour":19}"#, 200).await).await;
    assert_eq!(saved["settings"]["hour"], 19);
    assert_eq!(saved["settings"]["last_run"], "2026-01-02");
    let error = json_body(send(&app, put(), "{", 422).await).await;
    assert_eq!(error["detail"][0]["type"], "json_invalid");
    let get = || Request::get(path).extension(caller(1, "owner"));
    let page = send(&app, get(), "", 200).await;
    assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(json_body(page).await["settings"], saved["settings"]);
    let fresh = json_body(send(&routes(), get(), "", 200).await).await;
    assert_eq!(fresh["settings"]["mode"], "off");
}

#[tokio::test(flavor = "current_thread")]
async fn post_and_delete_share_one_confirmation_path_and_registry_state() {
    let app = routes();
    let path = "/api/payout-registry/demo/backup-confirm";
    let request = |builder: Builder| {
        builder
            .extension(caller(1, "owner"))
            .extension(Observations(json!({"payout-registry":{
                "services":[{"slug":"demo","docker":{"critical_volumes":[{"target":"/example"}]}}],
                "workers":[{"id":7,"containers":[{"slug":"demo","status":"running"}]}]
            }})))
    };
    send(&app, request(Request::post(path)), "{", 400).await;
    send(
        &app,
        request(Request::post(path)),
        r#"{"worker_id":7}"#,
        200,
    )
    .await;
    for confirmed in [true, false] {
        if !confirmed {
            send(
                &app,
                request(Request::delete(format!("{path}?worker_id=7"))),
                "",
                200,
            )
            .await;
        }
        let page = send(&app, request(Request::get("/api/payout-registry")), "", 200).await;
        assert_eq!(
            json_body(page).await["entries"][0]["backup"]["confirmed"],
            confirmed
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn optional_groups_are_mounted_only_with_their_suite() {
    let app = routes();
    for (path, enabled) in [
        ("/api/status", cfg!(feature = "control")),
        ("/api/users", cfg!(feature = "settings")),
        ("/api/openapi.json", cfg!(feature = "settings")),
        ("/api/proxies", cfg!(feature = "metadata")),
        ("/api/settings/encryption-key", cfg!(feature = "policies")),
        ("/login", cfg!(feature = "presentation")),
    ] {
        send(
            &app,
            Request::get(path),
            "",
            if enabled { 401 } else { 404 },
        )
        .await;
    }
    for path in ["/docs", "/openapi.json"] {
        let response = send(&app, Request::get(path), "", 404).await;
        // Only the assets router supplies a JSON body for these disabled paths.
        assert_eq!(
            response.headers().contains_key(header::CONTENT_TYPE),
            cfg!(feature = "control")
        );
    }
}

#[cfg(feature = "control")]
#[tokio::test(flavor = "current_thread")]
async fn catalog_and_control_share_a_path_but_have_distinct_methods_and_guards() {
    let app = routes();
    let path = "/api/services/custom-demo";
    let inputs = Observations(json!({
        "catalog":{"custom_services":{"custom-demo":{"name":"Example","image":"demo:1"}}},
        "service-control":{"workers":[]}
    }));
    let get = Request::get(path)
        .extension(caller(1, "viewer"))
        .extension(inputs.clone());
    assert_eq!(
        json_body(send(&app, get, "", 200).await).await["name"],
        "Example"
    );
    let delete = || {
        Request::delete(path).extension(inputs.clone()).extension(
            cashpilot_service_control_api::Caller {
                uid: 1,
                role: "owner".into(),
            },
        )
    };
    send(&app, delete(), "", 401).await;
    send(&app, delete().extension(caller(2, "viewer")), "", 403).await;
    // A writer reaches the control handler, which has no synthetic worker.
    send(&app, delete().extension(caller(2, "writer")), "", 503).await;
    send(&app, Request::post(path), "", 405).await;
    send(
        &app,
        Request::get("/api/services/available/preflight"),
        "",
        401,
    )
    .await;
    // As in Starlette, a DELETE at a catalog literal falls through to the control route.
    for literal in ["/api/services/available", "/api/services/deployed"] {
        send(&app, Request::delete(literal), "", 401).await;
        let viewer = Request::delete(literal).extension(caller(2, "viewer"));
        send(&app, viewer, "", 403).await;
        let get = Request::get(literal)
            .extension(caller(1, "viewer"))
            .extension(inputs.clone());
        assert!(json_body(send(&app, get, "", 200).await).await.is_array());
        send(&app, Request::post(literal), "", 405).await;
    }
}

#[cfg(feature = "control")]
#[tokio::test(flavor = "current_thread")]
async fn control_routes_apply_their_own_permissions_and_public_asset_scope() {
    let app = routes();
    for (method, path) in [
        ("GET", "/api/status"),
        ("GET", "/api/claims"),
        ("GET", "/api/workers/7"),
        ("GET", "/api/import/drafts"),
        ("GET", "/api/disclosure/coverage"),
        ("POST", "/api/collect"),
    ] {
        let request = || Request::builder().method(method).uri(path);
        send(&app, request(), "", 401).await;
        send(&app, request().extension(caller(2, "fleet")), "", 403).await;
    }
    // The literal POST must win over the worker detail parameter.
    let retire = Request::post("/api/workers/retire")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(caller(2, "fleet"));
    send(&app, retire, r#"{"client_id":"sample"}"#, 403).await;
    let collect = || Request::post("/api/collect");
    send(&app, collect().extension(caller(2, "viewer")), "", 403).await;
    let response = send(&app, collect().extension(caller(2, "writer")), "", 200).await;
    assert_eq!(json_body(response).await["status"], "collection_started");

    let fixture = json!({"assets":{"sample.txt":"abc"}});
    let asset = |key| {
        Request::get("/static/sample.txt").extension(Observations::for_group(key, fixture.clone()))
    };
    let response = send(&app, asset("assets"), "", 200).await;
    assert_eq!(
        to_bytes(response.into_body(), 3).await.unwrap().as_ref(),
        b"abc"
    );
    send(&app, asset("import"), "", 404).await;
}

#[cfg(feature = "settings")]
#[tokio::test(flavor = "current_thread")]
async fn settings_permissions_redirects_and_fallback_are_local_to_their_routes() {
    let app = routes();
    for (method, path) in [
        ("GET", "/api/users"),
        ("GET", "/api/config"),
        ("POST", "/api/config"),
        ("GET", "/api/layers"),
        ("POST", "/api/workers/7/runtime-choice"),
        ("POST", "/api/restore"),
        ("POST", "/api/restore/upload"),
        ("GET", "/api/openapi.json"),
    ] {
        let request = || Request::builder().method(method).uri(path);
        send(&app, request(), "", 401).await;
        send(&app, request().extension(caller(2, "fleet")), "", 403).await;
    }
    let page = send(&app, Request::get("/api/docs"), "", 303).await;
    assert_eq!(page.headers()[header::LOCATION], "/login");
    send(
        &app,
        Request::get("/api/docs").extension(caller(1, "viewer")),
        "",
        403,
    )
    .await;
    let missing = send(&app, Request::get("/api/unknown"), "", 404).await;
    assert!(!missing.headers().contains_key(header::CONTENT_TYPE));
}

#[cfg(feature = "settings")]
#[tokio::test(flavor = "current_thread")]
async fn settings_writes_survive_interleaved_groups_but_not_new_apps() {
    let app = routes();
    let inputs = Observations(json!({
        "service-settings":{"config":{"power_currency":"EUR"}},
        "user-directory":{"users":[{"id":7,"username":"sample","role":"viewer"}]}
    }));
    let config = || {
        Request::get("/api/config")
            .extension(caller(2, "owner"))
            .extension(inputs.clone())
    };
    let save = Request::post("/api/config")
        .extension(caller(1, "owner"))
        .extension(inputs.clone())
        .header(header::CONTENT_TYPE, "application/json");
    send(&app, save, r#"{"data":{"power_currency":"USD"}}"#, 200).await;
    let directory = Request::get("/api/users")
        .extension(caller(2, "owner"))
        .extension(inputs.clone());
    assert_eq!(
        json_body(send(&app, directory, "", 200).await).await[0]["id"],
        7
    );
    send(&app, Request::get("/api/config"), "", 401).await;
    let denied = Request::post("/api/config").extension(caller(2, "writer"));
    send(&app, denied, r#"{"data":{"power_currency":"GBP"}}"#, 403).await;
    assert_eq!(
        json_body(send(&app, config(), "", 200).await).await["power_currency"],
        "USD"
    );
    assert_eq!(
        json_body(send(&routes(), config(), "", 200).await).await["power_currency"],
        "EUR"
    );
}

#[cfg(all(feature = "control", feature = "settings"))]
#[tokio::test(flavor = "current_thread")]
async fn worker_detail_and_nested_health_use_independent_worker_lists() {
    let app = routes();
    let inputs = Observations(json!({
        "worker-directory":{"workers":[{"id":7,"name":"sample"}]},
        "worker-health":{"workers":[{"id":8}]}
    }));
    let request = |builder: Builder| {
        builder
            .extension(caller(1, "owner"))
            .extension(inputs.clone())
    };
    let detail = send(&app, request(Request::get("/api/workers/7")), "", 200).await;
    assert_eq!(json_body(detail).await["name"], "sample");
    let report = |id| request(Request::post(format!("/api/workers/{id}/isolation-check")));
    let missing = send(&app, report(7), "", 404).await;
    assert_eq!(json_body(missing).await["detail"], "Worker not found");
    send(&app, report(8), "", 503).await;
}

#[cfg(feature = "metadata")]
#[tokio::test(flavor = "current_thread")]
async fn metadata_routes_keep_their_guards_and_leave_unknown_paths_to_the_app() {
    let app = routes();
    for path in [
        "/api/proxies",
        "/api/compose/demo",
        "/api/ip-scores",
        "/api/supporter-key",
        "/api/identities",
        "/api/fleet/api-key",
    ] {
        send(&app, Request::get(path), "", 401).await;
        send(
            &app,
            Request::get(path).extension(caller(2, "fleet")),
            "",
            403,
        )
        .await;
    }
    let missing = send(&app, Request::get("/api/unknown"), "", 404).await;
    assert!(!missing.headers().contains_key(header::CONTENT_TYPE));

    let status = |group| {
        Request::get("/api/fleet/api-key")
            .extension(caller(1, "owner"))
            .extension(Observations::for_group(group, json!({"configured":true})))
    };
    for (group, expected) in [("enrollment", true), ("fleet-summary", false)] {
        let response = send(&app, status(group), "", 200).await;
        assert_eq!(json_body(response).await["is_set"], expected);
    }
}

#[cfg(feature = "policies")]
#[tokio::test(flavor = "current_thread")]
async fn policy_routes_preserve_decisions_and_only_accept_host_observations() {
    use cashpilot_account_policy_api::{Action, AuditDecision};

    let app = routes();
    let observations = Observations(json!({
        "account-policy":{"target":{"id":7,"role":"viewer"},"current_ok":true,
            "length":10,"differs":true,"status":"applied"},
        "storage-status":{"workers":[{"online":true,"desktop":true}]},
        "protected-policy":{"step_up":"confirmed"}
    }));
    let own = || {
        Request::post("/api/users/me/password")
            .extension(caller(7, "viewer"))
            .extension(observations.clone())
    };
    let response = send(&app, own(), "", 200).await;
    assert_eq!(
        response.extensions().get::<AuditDecision>(),
        Some(&AuditDecision {
            actor_id: Some(7),
            action: Action::ChangeOwn,
            outcome: Ok(()),
        })
    );
    send(&app, own(), "{}", 501).await;
    let workers = Request::get("/api/settings/earner-secrets")
        .extension(caller(7, "owner"))
        .extension(observations.clone());
    assert_eq!(
        json_body(send(&app, workers, "", 200).await).await[0]["kind"],
        "desktop"
    );

    // With metadata enabled this literal path neighbors the identity ID route.
    let export = || {
        Request::post("/api/identities/export").extension(cashpilot_protected_policy_api::Caller {
            uid: 7,
            role: "owner".into(),
        })
    };
    send(&app, export(), "", 401).await;
    send(&app, export().extension(caller(7, "owner")), "", 403).await;
    let confirmed = export()
        .extension(caller(7, "owner"))
        .extension(observations);
    let response = send(&app, confirmed, "", 501).await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
}

#[cfg(feature = "presentation")]
#[tokio::test(flavor = "current_thread")]
async fn presentation_uses_separate_mounts_and_an_explicit_metrics_snapshot() {
    let app = routes();
    let observations = Observations(json!({
        "access-pages":{"base_path":"/first","has_any_users":false},
        "pages":{"base_path":"/demo"},
        "metrics":{"enabled":true,"uptime_seconds":45}
    }));
    let get = |path: &'static str| Request::get(path).extension(observations.clone());
    let login = get("/login").extension(caller(0, "anonymous"));
    let redirect = send(&app, login, "", 303).await;
    assert_eq!(redirect.headers()[header::LOCATION], "/first/onboarding");
    let import = get("/import").extension(caller(7, "owner"));
    let redirect = send(&app, import, "", 307).await;
    assert_eq!(
        redirect.headers()[header::LOCATION],
        "/demo/settings#set-import"
    );
    send(&app, Request::get("/metrics"), "", 404).await;
    send(&app, get("/metrics"), "", 401).await;
    let scrape = get("/metrics").extension(caller(7, "reader"));
    let response = send(&app, scrape, "", 200).await;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        cashpilot_metrics_api::CONTENT_TYPE
    );
}

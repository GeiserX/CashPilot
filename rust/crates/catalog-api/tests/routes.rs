use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use cashpilot_catalog::Catalog;
use cashpilot_catalog_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const LIST: &str = "/api/services";
const AVAILABLE: &str = "/api/services/available";
const DEPLOYED: &str = "/api/services/deployed";
const DETAIL: &str = "/api/services/honeygain";
const META: &str = "/api/collectors/meta";

async fn request(
    app: Router,
    path: &str,
    role: Option<&str>,
    fixture: Value,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::get(path);
    for &(key, value) in headers {
        req = req.header(key, value);
    }
    if let Some(role) = role {
        req = req.extension(Caller {
            uid: 1,
            role: role.into(),
        });
    }
    if !fixture.is_null() {
        req = req.extension(Fixture(fixture));
    }
    let response = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let code = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (code, serde_json::from_slice(&body).unwrap())
}

async fn get(path: &str, role: &str, fixture: Value) -> Value {
    let (code, value) = request(routes(), path, Some(role), fixture, &[]).await;
    assert_eq!(code, StatusCode::OK, "{path}");
    value
}

fn item<'a>(body: &'a Value, slug: &str) -> &'a Value {
    body.as_array()
        .unwrap()
        .iter()
        .find(|s| s["slug"] == slug)
        .unwrap()
}

#[tokio::test]
async fn guards_precede_lookup_and_ignore_fixture_role() {
    for path in [LIST, AVAILABLE, DEPLOYED, "/api/services/absent", META] {
        let (status, error) = request(routes(), path, None, json!({"role":"owner"}), &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(error, json!({"detail":"Not authenticated"}));
        let (status, error) = request(routes(), path, Some("fleet"), Value::Null, &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(error["detail"], "The fleet key only enrolls workers");
        if path != DEPLOYED {
            let (status, error) = request(routes(), path, Some("reader"), Value::Null, &[]).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(error["detail"], "Read-only token");
        }
    }
    for role in ["viewer", "writer"] {
        let (status, error) = request(routes(), META, Some(role), Value::Null, &[]).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(error["detail"], "Owner access required");
    }
    assert_eq!(get(DEPLOYED, "reader", Value::Null).await, json!([]));
    let (status, error) = request(
        routes(),
        "/api/services/absent",
        Some("viewer"),
        Value::Null,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["detail"], "Service 'absent' not found");
}

#[tokio::test]
async fn catalog_omits_only_estimates_and_only_wizard_filters_statuses() {
    let catalog = Catalog::load_entries(
        cashpilot_bundled_assets::service_entries().map(|(p, b)| (std::path::PathBuf::from(p), b)),
        cashpilot_bundled_assets::ratings_yml(),
    )
    .unwrap();
    let all = get(LIST, "viewer", Value::Null).await;
    assert_eq!(all.as_array().unwrap().len(), catalog.services().len());
    for (actual, expected) in all.as_array().unwrap().iter().zip(catalog.services()) {
        let mut public = expected.data().clone();
        if let Some(earnings) = public.get_mut("earnings").and_then(Value::as_object_mut) {
            for field in ["monthly_low", "monthly_high", "per"] {
                earnings.shift_remove(field);
            }
        }
        assert_eq!(actual, &public, "{}", expected.slug());
    }
    let available = get(AVAILABLE, "writer", Value::Null).await;
    let raw = &catalog.get("bitping").unwrap().data()["earnings"];
    let bitping = get("/api/services/bitping", "viewer", Value::Null).await;
    for view in [item(&all, "bitping"), item(&available, "bitping"), &bitping] {
        let public = &view["earnings"];
        for key in ["monthly_low", "monthly_high", "per"] {
            assert!(raw.get(key).is_some());
            assert!(public.get(key).is_none());
        }
        assert_eq!(public["notes"], raw["notes"]);
        assert_eq!(public["currency"], raw["currency"]);
    }
    let visible = available.as_array().unwrap();
    assert_eq!(visible.len(), catalog.visible().count());
    for (actual, expected) in visible.iter().zip(catalog.visible()) {
        assert_eq!(actual["slug"], expected.slug());
        assert_eq!(actual["rating_result"], *expected.rating());
        assert_eq!(actual["deployed"], false);
        assert_eq!(actual["node_count"], 0);
        assert_eq!(actual["routes"], json!({}));
        assert_eq!(actual["referral"], expected.data()["referral"]);
        assert!(actual.get("max_instances").is_none());
    }
    for (slug, state) in [
        ("iproyal", "dead"),
        ("gradient", "broken"),
        ("blockmesh", "dropped"),
    ] {
        assert_eq!(item(&all, slug)["status"], state);
        assert!(visible.iter().all(|s| s["slug"] != slug));
        let detail = get(&format!("/api/services/{slug}"), "viewer", Value::Null).await;
        assert_eq!(detail["status"], state);
    }
    assert_eq!(item(&available, "bytelixir")["manual_only"], true);
    assert_eq!(item(&available, "onocoy")["third_party_image"], true);
    assert_eq!(
        item(&available, "onocoy")["requires_third_party_secret_ack"],
        true
    );
    assert_eq!(item(&available, "onocoy")["has_collector"], false);
    assert!(
        item(&available, "earnapp")["route_refusal"]
            .as_str()
            .unwrap()
            .contains("terms forbid")
    );
    let detail = get(DETAIL, "viewer", Value::Null).await;
    assert_eq!(detail["max_instances"], 1);
    assert_eq!(detail["custom_images"], json!({}));
    assert!(detail.get("manual_only").is_none());
    assert_eq!(detail["referral"], item(&all, "honeygain")["referral"]);
}

#[tokio::test]
async fn localized_copy_and_rating_evidence_leave_source_and_links_intact() {
    let app = routes();
    let source = get(DETAIL, "owner", Value::Null).await;
    for path in [LIST, AVAILABLE, DETAIL] {
        let (code, body) = request(
            app.clone(),
            path,
            Some("owner"),
            Value::Null,
            &[("cookie", "other=x; cp-lang=es"), ("accept-language", "de")],
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        let svc = if path == DETAIL {
            &body
        } else {
            item(&body, "honeygain")
        };
        assert!(svc["description"].as_str().unwrap().starts_with("Comparte"));
        assert_eq!(
            svc["referral"]["signup_url"],
            source["referral"]["signup_url"]
        );
        if path != LIST {
            assert_ne!(
                svc["rating"]["cons"][0]["text"],
                source["rating"]["cons"][0]["text"]
            );
            assert_eq!(
                svc["rating_result"]["top_cons"][0],
                svc["rating"]["cons"][0]
            );
            assert_eq!(svc["rating_result"]["pros"], svc["rating"]["pros"]);
        }
        if path == DETAIL {
            assert!(
                svc["max_instances_reason"]
                    .as_str()
                    .unwrap()
                    .contains("permite un dispositivo")
            );
        }
    }
    let (_, spanish) = request(
        app.clone(),
        "/api/services/nope",
        Some("owner"),
        Value::Null,
        &[("accept-language", "es-ES, en;q=0.2")],
    )
    .await;
    assert_eq!(spanish["detail"], "No se encontró el servicio «nope»");
    // Of several language cookies the last one counts, also over several headers.
    for (cookies, is_spanish) in [
        (vec![("cookie", "cp-lang=en; cp-lang =es")], true),
        (vec![("cookie", "cp-lang =es; cp-lang=en")], false),
        (
            vec![("cookie", "cp-lang=en"), ("cookie", "cp-lang=es")],
            true,
        ),
        (vec![("cookie", "cp-lang=es"), ("cookie", "other=x")], true),
    ] {
        let (_, body) = request(
            app.clone(),
            "/api/services/nope",
            Some("owner"),
            Value::Null,
            &cookies,
        )
        .await;
        let found = body["detail"] == spanish["detail"];
        assert_eq!(found, is_spanish, "{cookies:?}: {body}");
    }
    let (_, english) = request(
        app,
        DETAIL,
        Some("owner"),
        json!({"locale":"en"}),
        &[("cookie", "cp-lang=es")],
    )
    .await;
    assert_eq!(english["description"], source["description"]);
}

#[tokio::test]
async fn recorded_routes_and_distinct_hosts_agree_on_detail_and_wizard() {
    let f = json!({
        "containers":[{"slug":"mysterium","_node":"a"},{"slug":"mysterium","_node":"a"},{"slug":"mysterium","_node":"b"}],
        "deployments":[{"slug":"bytelixir","status":"external"}],
        "custom_images":{"mysterium":{"4":"example.test/node:2"}},
        "worker_specs":[
            {"slug":"mysterium","worker_id":4,"spec":{"route":{"proxy_id":3,"acknowledged":["tun_device"]}}},
            {"slug":"mysterium","worker_id":5,"spec":{"route":{"proxy_id":true}}},
            {"slug":"mysterium","worker_id":6,"spec":null},
            {"slug":"other","worker_id":7,"spec":{"route":{"proxy_id":9}}}
        ]
    });
    let available = get(AVAILABLE, "viewer", f.clone()).await;
    let detail = get("/api/services/mysterium", "writer", f).await;
    assert_eq!(item(&available, "bytelixir")["deployed"], true);
    assert_eq!(item(&available, "bytelixir")["node_count"], 0);
    for svc in [&detail, item(&available, "mysterium")] {
        assert_eq!(svc["deployed"], true);
        assert_eq!(svc["node_count"], 2);
        assert_eq!(svc["routes"], json!({"4":3}));
        assert_eq!(
            svc["route_needs"],
            json!(["net_admin", "tun_device", "no_inbound"])
        );
        assert_eq!(
            svc["route_acks_missing"],
            json!({"4":["net_admin","no_inbound"]})
        );
        assert_eq!(svc["route_udp"], true);
    }
    assert_eq!(detail["custom_images"]["4"], "example.test/node:2");
}

#[tokio::test]
async fn collector_registry_is_sorted_and_includes_optional_fields_and_original_hints() {
    let meta = get(META, "owner", json!({"locale":"es"})).await;
    let rows = meta.as_array().unwrap();
    assert_eq!(rows.len(), 19);
    assert!(
        rows.iter()
            .all(|row| row["slug"] != "iproyal" && row["slug"] != "repocket")
    );
    assert!(
        rows.windows(2)
            .all(|w| w[0]["slug"].as_str() < w[1]["slug"].as_str())
    );
    assert_eq!(
        item(&meta, "bytelixir")["fields"],
        json!([
            {"key":"bytelixir_session_cookie","label":"Session Cookie","secret":true,"required":true},
            {"key":"bytelixir_remember_web","label":"Remember Web","secret":true,"required":false},
            {"key":"bytelixir_xsrf_token","label":"Xsrf Token","secret":true,"required":false}
        ])
    );
    let storj = item(&meta, "storj");
    assert_eq!(storj["currency"], "USDC");
    assert_eq!(
        storj["fields"][0],
        json!({"key":"storj_api_url","label":"Api Url","required":false,"secret":false})
    );
    let detail = get("/api/services/storj", "viewer", Value::Null).await;
    assert_eq!(storj["hint"], detail["collector"]["credential_hint"]);
}

#[tokio::test]
async fn retired_collector_fields_follow_existing_setups_per_request() {
    let active = get(META, "owner", Value::Null).await;
    assert_eq!(item(&active, "honeygain")["slug"], "honeygain");
    let external = json!({"slug":"iproyal","status":"external"});
    for fixture in [
        json!({"configured_keys":["iproyal_email"]}),
        json!({"configured_keys":["iproyal_password"],"deployments":[external]}),
        json!({"deployments":[{"slug":"iproyal","status":"running"}]}),
        json!({"deployments":[{"slug":"iproyal","status":"stopped"}]}),
        json!({"containers":[{"slug":"iproyal"}]}),
        json!({"deployments":[external],"containers":[{"slug":"iproyal"}]}),
    ] {
        let repaired = get(META, "owner", fixture).await;
        let fields = &item(&repaired, "iproyal")["fields"];
        assert_eq!(fields.as_array().unwrap().len(), 2);
        assert_eq!(fields[0]["key"], "iproyal_email");
        assert_eq!(fields[1]["key"], "iproyal_password");
        assert_eq!(fields[1]["secret"], true);
    }
    for fixture in [
        json!({"deployments":[external]}),
        json!({"configured_keys":["iproyal_unrelated","honeygain_email"]}),
        json!({"deployments":[{"slug":"honeygain","status":"running"}]}),
        Value::Null,
    ] {
        assert_eq!(get(META, "owner", fixture).await, active);
    }
}

#[tokio::test]
async fn aggregate_measured_pairs_keep_unknowns_and_hide_routes_from_readers() {
    let f = json!({
        "containers":[
            {"slug":"honeygain","_node":"z","_worker_id":3,"status":"unknown","cpu_percent":7,
             "deployed_by":"external","_layers":{"fence":"ok"},"image":"example.test/node:3"},
            {"slug":"new-node","status":"stopped","_is_android":true,"_net_tx_24h":12},
            {"slug":"honeygain","_node":"local","_worker_id":1,"status":"running","cpu_percent":1.25,
             "memory_mb":12.5,"image":"honeygain/honeygain:latest","route":{"proxy_id":2,"exit_ip":"192.0.2.1"}},
            {"slug":"honeygain","_node":"alpha","_worker_id":4,"status":"exited","cpu_percent":0.5,"memory_mb":0},
            {"slug":"phantom","status":"missing"}
        ],
        "deployments":[{"slug":"honeygain","status":"external"},{"slug":"bytelixir","status":"external"}],
        "custom_images":{"honeygain":{"3":"example.test/node:4"}},
        "health":[{"slug":"honeygain","score":88,"crashes":3,"restarts":4},{"slug":"bytelixir","score":92,"crashes":5}],
        "earnings":[{"platform":"honeygain","balance":0,"currency":"EUR"}],
        "configured_keys":["honeygain_email","honeygain_password"],
        "alerts":[{"platform":"honeygain","kind":"notice","error":"Example"},{"platform":"honeygain","kind":"payout"}]
    });
    let owner = get(DEPLOYED, "owner", f.clone()).await;
    let rows = owner.as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let hg = &rows[0];
    assert_eq!(hg["slug"], "honeygain");
    assert_eq!(hg["instances"], 3);
    assert_eq!(hg["cpu"], "1.75");
    assert_eq!(hg["memory"], "12.5 MB");
    assert_eq!(hg["stats_unknown"], 1);
    assert_eq!(hg["container_status"], "running");
    assert_eq!(hg["unmanaged"], false);
    assert_eq!(hg["image_outdated"], false);
    assert_eq!(hg["balance"], 0);
    assert_eq!(hg["balance_known"], true);
    assert_eq!(hg["currency"], "EUR");
    assert_eq!(hg["unstable"], true);
    assert_eq!(hg["collector_disconnected"], false);
    assert_eq!(hg["collector_needs_setup"], false);
    assert_eq!(hg["collector_notice"], "Example");
    let source = get(DETAIL, "owner", Value::Null).await;
    assert_eq!(hg["referral_url"], source["referral"]["signup_url"]);
    assert_eq!(hg["cashout"], source["cashout"]);
    let details = &hg["instance_details"];
    assert_eq!(details[0]["node"], "local");
    assert_eq!(details[0]["route"]["proxy_id"], 2);
    assert_eq!(details[1]["node"], "alpha");
    assert_eq!(details[2]["cpu"], "7.00");
    assert!(details[2]["memory"].is_null());
    assert!(details[2]["layers"].is_null());
    assert_eq!(details[2]["custom_image"], "example.test/node:4");
    assert_eq!(rows[1]["name"], "new-node");
    assert_eq!(rows[1]["instance_details"][0]["net_tx_24h"], 12);
    assert!(rows[1]["cpu"].is_null());
    assert_eq!(rows[1]["balance_known"], false);
    assert_eq!(rows[2]["container_status"], "external");
    assert!(rows[2]["health_score"].is_null());
    assert_eq!(rows[2]["cpu"], "");
    assert_eq!(rows[2]["collector_needs_setup"], true);
    assert!(rows[2].get("image_outdated").is_none());
    let reader = get(DEPLOYED, "reader", f).await;
    assert!(reader[0]["instance_details"][0].get("route").is_none());
}

#[tokio::test]
async fn missing_requires_fresh_complete_inventory_after_grace() {
    let mut f = json!({
        "now":5000, "deployments":[{"slug":"storj","status":"running","deployed_at":1000}],
        "containers":[{"slug":"storj","status":"missing"}],
        "placements":[{"slug":"storj","worker_id":2,"deployed_at":2000}],
        "health":[{"slug":"storj","score":32}],"earnings":[{"platform":"storj","balance":2}],
        "inventories":[{"worker_id":2,"online":true,"complete":true,"seen_at":4950}]
    });
    let result = get(DEPLOYED, "reader", f.clone()).await;
    assert_eq!(result[0]["container_status"], "missing");
    assert_eq!(result[0]["instances"], 0);
    assert_eq!(result[0]["health_score"], 32);
    assert_eq!(result[0]["balance"], 2);
    assert_eq!(result[0]["collector_needs_setup"], false);
    assert!(result[0]["cpu"].is_null());
    for (key, value) in [
        ("complete", json!(false)),
        ("online", json!(false)),
        ("seen_at", json!(4000)),
        ("routed_moves", json!(["storj"])),
        ("worker_id", json!(1)),
    ] {
        let mut partial = f.clone();
        partial["inventories"][0][key] = value;
        assert_eq!(get(DEPLOYED, "reader", partial).await, json!([]));
    }
    f["placements"][0]["deployed_at"] = json!(3500);
    assert_eq!(get(DEPLOYED, "reader", f).await, json!([]));
}

#[tokio::test]
async fn disabled_accounts_suppress_disconnect_and_missing_image_is_unknown() {
    let f = json!({
        "containers":[{"slug":"honeygain","status":"exited","image":"retired.test/app:1","fatal":"account_disabled"},
                      {"slug":"earnapp","status":"running","image":"sha256:abc"}],
        "alerts":[{"platform":"honeygain"},{"platform":"earnapp","kind":"collector"}]
    });
    let rows = get(DEPLOYED, "owner", f).await;
    assert_eq!(rows[0]["discontinued"], false);
    assert_eq!(rows[0]["account_disabled"], true);
    assert_eq!(rows[0]["collector_disconnected"], false);
    assert_eq!(rows[0]["image_outdated"], true);
    assert_eq!(rows[1]["discontinued"], false);
    assert_eq!(rows[1]["image_outdated"], false);
    assert_eq!(rows[1]["collector_disconnected"], true);
    assert_eq!(rows[1]["collector_needs_setup"], false);
}

#[tokio::test]
async fn discontinued_services_force_flags_and_keep_balance_across_all_row_kinds() {
    let f = json!({
        "now": 7200,
        "containers":[
            {"slug":"repocket","status":"running","image":"retired.test/app:1","fatal":"account_disabled"}
        ],
        "deployments":[
            {"slug":"iproyal","status":"external"},
            {"slug":"peer2profit","status":"running","deployed_at":1000}
        ],
        "inventories":[{"worker_id":1,"online":true,"complete":true,"seen_at":7150}],
        "earnings":[
            {"platform":"repocket","balance":1.25,"currency":"USD"},
            {"platform":"iproyal","balance":2.5,"currency":"USD"},
            {"platform":"peer2profit","balance":3.75,"currency":"USD"}
        ],
        "alerts":[
            {"platform":"repocket","kind":"collector","error":"403"},
            {"platform":"repocket","kind":"notice","error":"stale notice"},
            {"platform":"iproyal","kind":"collector","error":"403"},
            {"platform":"iproyal","kind":"notice","error":"stale notice"},
            {"platform":"peer2profit","kind":"collector","error":"403"}
        ],
        "account_disabled":["repocket","iproyal","peer2profit"]
    });
    let rows = get(DEPLOYED, "owner", f).await;
    assert_eq!(rows.as_array().unwrap().len(), 3);
    for (idx, (slug, status, bal)) in [
        ("repocket", "running", 1.25),
        ("iproyal", "external", 2.5),
        ("peer2profit", "missing", 3.75),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(rows[idx]["slug"], slug);
        assert_eq!(rows[idx]["container_status"], status);
        assert_eq!(rows[idx]["discontinued"], true);
        assert_eq!(rows[idx]["balance"], bal);
        assert_eq!(rows[idx]["balance_known"], true);
        assert_eq!(rows[idx]["collector_disconnected"], false);
        assert_eq!(rows[idx]["collector_needs_setup"], false);
        assert_eq!(rows[idx]["account_disabled"], false);
        assert_eq!(rows[idx]["collector_notice"], "");
        if status == "running" {
            assert_eq!(rows[idx]["image_outdated"], false);
        }
    }
}

#[tokio::test]
async fn custom_definition_redaction_and_image_tag_comparison() {
    let f = json!({
        "custom_services":{"custom-demo":{"name":"Demo","image":"demo:2","command":"sample",
            "data_path":"/data","env":[{"key":"DISPLAY_NAME","value":"Example"},{"key":"PRIVATE","secret":true,"is_set":true}]}},
        "containers":[{"slug":"custom-demo","image":"docker.io/library/demo:1"}]
    });
    let owner = get("/api/services/custom-demo", "owner", f.clone()).await;
    assert_eq!(
        owner["description"],
        "Added by you from demo:2. CashPilotClub has not reviewed this image."
    );
    assert_eq!(owner["definition"]["env"][0]["value"], "Example");
    assert_eq!(owner["definition"]["env"][1]["value"], "");
    assert_eq!(owner["definition"]["env"][1]["is_set"], true);
    assert_eq!(owner["docker"]["command"], "sample");
    assert_eq!(owner["rating_result"]["rated"], false);
    assert_eq!(owner["max_instances"], 1);
    let viewer = get("/api/services/custom-demo", "viewer", f.clone()).await;
    assert_eq!(viewer["definition"]["env"][0]["value"], "");
    assert_eq!(viewer["definition"]["command_set"], true);
    assert_eq!(viewer["definition"]["command"], "");
    assert!(viewer["docker"].get("command").is_none());
    let deployed = get(DEPLOYED, "viewer", f).await;
    assert_eq!(deployed[0]["custom"], true);
    assert_eq!(deployed[0]["image_outdated"], true);
}

#[tokio::test]
async fn injected_snapshot_uses_fresh_overlays_and_preserves_exact_urls() {
    let app = cashpilot_catalog_api::routes_with_catalog(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/services"
    ))
    .unwrap();
    let (status, rows) = request(app, AVAILABLE, Some("viewer"), json!({"locale":"es"}), &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["description"], "Hola");
    assert_eq!(rows[0]["short_description"], "Keep the stale English text");
    assert_eq!(
        rows[0]["referral"]["signup_url"],
        "https://example.test/join?ref=A%2BB&source=fixture"
    );
}

#[tokio::test]
async fn deployed_container_falls_back_to_catalog_category_when_label_missing() {
    let f = json!({
        "containers": [
            {"slug": "honeygain", "status": "running"},
            {"slug": "storj", "status": "running", "category": "custom-label"},
            {"slug": "unlisted-service", "status": "running"}
        ]
    });
    let rows = get(DEPLOYED, "owner", f).await;
    assert_eq!(item(&rows, "honeygain")["category"], "bandwidth");
    assert_eq!(item(&rows, "storj")["category"], "custom-label");
    assert_eq!(item(&rows, "unlisted-service")["category"], "");
}

#[tokio::test]
async fn routes_with_catalog_rejects_nonexistent_path_and_accepts_empty_dir() {
    let base =
        std::env::temp_dir().join(format!("cashpilot-catalog-api-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let missing = base.join("does-not-exist");
    assert!(cashpilot_catalog_api::routes_with_catalog(&missing).is_err());

    let file = base.join("not-a-dir");
    std::fs::write(&file, b"").unwrap();
    assert!(cashpilot_catalog_api::routes_with_catalog(&file).is_err());

    let empty = base.join("empty-services");
    std::fs::create_dir_all(&empty).unwrap();
    let app = cashpilot_catalog_api::routes_with_catalog(&empty).unwrap();
    let (status, rows) = request(app, LIST, Some("viewer"), Value::Null, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rows, json!([]));

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn owner_projection_never_returns_a_stored_secret_value() {
    // Python stores the secret value itself and masks it on every read
    // (custom_services.masked): value "" and is_set from the stored value.
    let sentinel = format!("not-a-credential-{}", std::process::id());
    let f = json!({
        "custom_services":{"custom-demo":{"name":"Demo","image":"demo:2",
            "env":[{"key":"PRIVATE","secret":true,"value":sentinel}]}}
    });
    for role in ["owner", "viewer"] {
        let body = get("/api/services/custom-demo", role, f.clone()).await;
        let field = &body["definition"]["env"][0];
        assert_eq!(field["secret"], true, "{role}");
        assert_eq!(field["is_set"], true, "{role}");
        assert_eq!(field["value"], "", "{role}");
        assert!(
            !body.to_string().contains(&sentinel),
            "{role} response leaks the secret"
        );
    }
}

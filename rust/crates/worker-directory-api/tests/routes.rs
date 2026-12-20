use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_worker_directory_api::{Caller, Fixture, Intent, Shared, routes, routes_with_state};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(
    router: &Router,
    f: &Value,
    role: &str,
    uid: i64,
    method: &str,
    suffix: &str,
    data: Value,
) -> (u16, Value, Option<Intent>) {
    let mut req = Request::builder()
        .method(method)
        .uri(format!("/api/workers{suffix}"))
        .extension(Fixture(f.clone()))
        .header("content-type", "application/json");
    if !role.is_empty() {
        req = req.extension(Caller {
            uid,
            role: role.to_owned(),
        });
    }
    let response = router
        .clone()
        .oneshot(req.body(Body::from(data.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let intent = response.extensions().get::<Intent>().cloned();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap(), intent)
}

fn fixture() -> Value {
    json!({
        "now":"2026-01-31T00:00:00Z","today":"2026-01-31","catalog":["grass"],
        "ui_version":"v3.2.0","latest":"v3.2.1","android_latest":"v1.2.0",
        "workers":[
            {"id":1,"name":"Z","client_id":"desk","key_confirmed":1,"status":"online","url":"https://worker.invalid",
             "system_info":{"device_type":"desktop","version":"v1.0.0","secure_vm":{},"features":["upgrade_lock"],"upgrade_lock":false,
               "miners":{"devices":[{"ok":true,"target":"miner-one","protocol":"axeos","read_at":"2026-01-30T23:59:00Z",
                 "watts":14,"pool_user":"sample","unrecognized":"hidden"}]}},
             "containers":"[{\"status\":\"running\"},{\"status\":\"exited\"}]","private_column":"hidden"},
            {"id":2,"name":"A","client_id":"desk-b","key_confirmed":true,"status":"online","url":"",
             "system_info":"{\"os\":\" Android \",\"version\":\"1.1.1\",\"egress_ip\":\"exit-a\"}",
             "apps":[{"running":true},{"running":false}],"containers":"malformed"},
            {"id":3,"name":"N","client_id":"cloud","status":"offline","url":"https://offline.invalid",
             "key_issued_at":"2026-01-29 23:59:59","system_info":{"version":"3.2.0","egress_ip":"exit-a"}}
        ],
        "config":{"worker_desk_upgrade_mode":"managed","worker_1_watts":"99","worker_desk_watts":"12.5",
            "worker_desk_dedicated":"false","worker_1_dedicated":"true","worker_1_unmetered":"true",
            "worker_desk_rent":"10","electricity_price_per_kwh":"0.14"},
        "activity":[{"worker_id":1},{"worker_id":2}],"proxied_copies":[{"worker_id":2},{"worker_id":1}],
        "device_identities":[{"worker_id":1,"status":"active"},{"worker_id":2,"status":"active"}],
        "earnings":[{"source":"server","balance":3}],
        "services":[{"slug":"gone","status":"dead"},{"slug":"fault","status":"broken"}]
    })
}

#[tokio::test]
async fn dashboard_roles_tracks_counts_and_private_projections() {
    let app = routes();
    let f = fixture();
    for (role, status) in [("", 401), ("reader", 403), ("fleet", 403), ("worker", 403)] {
        for path in ["", "/1"] {
            assert_eq!(
                send(&app, &f, role, 1, "GET", path, Value::Null).await.0,
                status
            );
        }
    }
    let (status, list, _) = send(&app, &f, "viewer", 1, "GET", "", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .map(|w| w["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [2, 3, 1]
    );
    assert_eq!(list[0]["container_count"], 2);
    assert_eq!(list[0]["running_count"], 1);
    assert_eq!(list[0]["containers"], json!([]));
    assert_eq!(list[0]["reference_version"], "v1.2.0");
    assert_eq!(list[0]["version_skew"], true);
    assert!(list[0]["egress_score"].is_null());
    assert!(list[1]["egress_score"].is_object());
    assert_eq!(list[1]["locked_out"], true);
    assert_eq!(list[1]["version_skew"], false);
    assert_eq!(list[1]["update_available"], true);
    let desk = &list[2];
    assert!(desk["reference_version"].is_null());
    assert_eq!(desk["enrollment"], "confirmed");
    assert_eq!(desk["running_count"], 1);
    assert_eq!(desk["upgrade_mode"], "managed");
    assert_eq!(desk["upgrade_lock"], false);
    assert_eq!(desk["watts"], 12.5);
    assert_eq!(desk["dedicated"], false);
    assert_eq!(desk["unmetered"], false);
    assert_eq!(desk["rent_currency"], "EUR");
    assert!(desk["system_info"]["miners"]["devices"][0]["pool_user"].is_null());
    assert!(!list.to_string().contains("hidden"));
    let (_, detail, _) = send(&app, &f, "owner", 1, "GET", "/1", Value::Null).await;
    assert_eq!(
        detail["system_info"]["miners"]["devices"][0]["pool_user"],
        "sample"
    );
    assert!(detail.get("latest_version").is_none());
    assert!(!detail.to_string().contains("hidden"));
    assert_eq!(
        send(&app, &f, "writer", 1, "GET", "/404", Value::Null)
            .await
            .0,
        404
    );
    assert_eq!(
        send(&app, &f, "writer", 1, "GET", "/invalid", Value::Null)
            .await
            .0,
        422
    );
}

#[tokio::test]
async fn both_removal_paths_preserve_history_and_other_workers() {
    for (role, method, path, body) in [
        ("worker", "POST", "/retire", json!({"client_id":" desk "})),
        ("owner", "DELETE", "/1", Value::Null),
    ] {
        let state = Shared::default();
        let app = routes_with_state(state.clone());
        let mut f = fixture();
        let batch = json!({"client_id":"desk","readings":[{"slug":"grass","balance":1,"date":"2026-01-01"},{"slug":"skip","balance":2,"date":"2026-01-01"}]});
        assert_eq!(upload(&app, &f, 1, batch).await.0, 200);
        assert_eq!(
            send(&app, &f, "writer", 1, "DELETE", "/1", Value::Null)
                .await
                .0,
            403
        );
        assert_eq!(
            send(
                &app,
                &f,
                "worker",
                2,
                "POST",
                "/retire",
                json!({"client_id":"desk-b"})
            )
            .await
            .0,
            403
        );
        assert_eq!(
            send(
                &app,
                &f,
                "worker",
                2,
                "POST",
                "/retire",
                json!({"client_id":"desk"})
            )
            .await
            .0,
            403
        );
        assert_eq!(
            send(&app, &f, role, 1, method, path, body.clone()).await,
            (200, json!({"status":"deleted"}), None)
        );
        assert_eq!(send(&app, &f, role, 1, method, path, body).await.0, 404);
        assert_eq!(
            send(&app, &f, "viewer", 1, "GET", "/1", Value::Null)
                .await
                .0,
            404
        );
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.imports.series().len(), 1);
            assert_eq!(guard.imports.originals().len(), 2);
            let after = guard.observations(f.clone());
            assert_eq!(after["earnings"], f["earnings"]);
            assert_eq!(after["device_identities"][0]["status"], "retired");
            assert_eq!(after["device_identities"][1], f["device_identities"][1]);
            assert_eq!(after["activity"], json!([{"worker_id":2}]));
            assert_eq!(after["proxied_copies"], json!([{"worker_id":2}]));
        }
        f["workers"][0]["id"] = json!(44);
        let (_, list, _) = send(&app, &f, "viewer", 1, "GET", "", Value::Null).await;
        assert_eq!(list[2]["id"], 44);
        assert_eq!(list[2]["upgrade_mode"], "announce");
        assert_eq!(list[2]["watts"], 12.5);
    }
}

#[tokio::test]
async fn commands_are_validation_only() {
    let app = routes();
    let f = fixture();
    for (role, path, body, status) in [
        ("viewer", "/1/command", json!({"command":"start"}), 403),
        ("writer", "/1/command", json!({"command":"deploy"}), 403),
        (
            "owner",
            "/1/command",
            json!({"command":"deploy","slug":"gone"}),
            410,
        ),
        (
            "owner",
            "/1/command",
            json!({"command":"deploy","slug":"fault"}),
            409,
        ),
        (
            "owner",
            "/1/command",
            json!({"command":"deploy","spec":{"expect_image":null}}),
            400,
        ),
        ("writer", "/1/command", json!({"command":"other"}), 400),
        (
            "writer",
            "/1/command",
            json!({"command":"remove","spec":[]}),
            422,
        ),
        ("writer", "/2/command", json!({"command":"start"}), 503),
        ("writer", "/3/command", json!({"command":"stop"}), 503),
        ("writer", "/9/command", json!({"command":"stop"}), 404),
    ] {
        let (code, _, intent) = send(&app, &f, role, 1, "POST", path, body).await;
        assert_eq!(code, status);
        assert_eq!(intent, None);
    }
    for cmd in ["deploy", "stop", "start", "restart", "remove"] {
        let role = if cmd == "deploy" { "owner" } else { "writer" };
        let (code, body, intent) = send(
            &app,
            &f,
            role,
            1,
            "POST",
            "/1/command",
            json!({"command":cmd,"spec":{"unused":true}}),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(body, json!({"status":"validated"}));
        assert_eq!(
            intent,
            Some(Intent {
                worker_id: 1,
                command: cmd.into(),
                slug: String::new()
            })
        );
    }
    assert_eq!(
        send(&app, &f, "viewer", 1, "GET", "/1", Value::Null)
            .await
            .1["running_count"],
        1
    );
}

async fn upload(app: &Router, f: &Value, id: i64, body: Value) -> (u16, Value) {
    let (code, result, _) = send(app, f, "worker", id, "POST", "/earnings-import", body).await;
    (code, result)
}

#[tokio::test]
async fn pinned_import_receipts_closes_and_unmapped_rows() {
    let trace: Value =
        serde_json::from_str(include_str!("../../../compat/fleet/traces.json")).unwrap();
    let expected: Value =
        serde_json::from_str(include_str!("../../../compat/fleet/expected.json")).unwrap();
    let expected = &expected["import"];
    let state = Shared::default();
    let app = routes_with_state(state.clone());
    let mut f = fixture();
    f["today"] = trace["import"]["today"].clone();
    f["catalog"] = trace["import"]["catalog"].clone();
    for (i, request) in trace["import"]["requests"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let id = if request["client_id"] == "desk-b" {
            2
        } else {
            1
        };
        let (code, result) = upload(&app, &f, id, request.clone()).await;
        let response = &expected["responses"][i];
        assert_eq!(response["http"], code);
        if code == 200 {
            assert_eq!(response["body"], result);
        }
        let guard = state.lock().unwrap();
        let mut closes = guard
            .imports
            .series()
            .values()
            .flat_map(|s| s.days().iter());
        for day in expected["snapshots"][i].as_array().unwrap() {
            let ((slug, source, date), balance) = closes.next().unwrap();
            assert_eq!(day[0], slug.as_str());
            assert_eq!(day[1], source.as_str());
            assert_eq!(day[2], date.as_str());
            assert_eq!(day[3].as_f64(), Some(balance.amount));
            assert_eq!(day[4], balance.currency.as_str());
            assert_eq!(day[5].as_f64(), balance.fx_rate_usd);
        }
        assert!(closes.next().is_none());
    }
    let guard = state.lock().unwrap();
    let unmapped: Vec<_> = guard
        .imports
        .originals()
        .iter()
        .filter(|o| o.stream.is_none())
        .map(|o| {
            assert_eq!(o.source, "desk");
            &o.row
        })
        .collect();
    assert_eq!(json!(unmapped), expected["unmapped"]);
}

#[tokio::test]
async fn account_isolation_lossless_input_and_atomic_validation() {
    let state = Shared::default();
    let app = routes_with_state(state.clone());
    let f = fixture();
    let mut row = json!({"slug":" grass ","balance":0.12345678901234568,"date":" 2026-01-31 ","source":"server","extra":{"units":null}});
    let unknown = json!({"slug":" ? ","balance":0,"date":"2026-01-30","extra":[0,null," "]});
    let mut rows = vec![row.clone(), unknown.clone(), unknown];
    for id in [
        "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
    ] {
        row["account_id"] = json!(id);
        rows.push(row.clone());
    }
    let batch = json!({"client_id":"desk","source":"server","readings":rows});
    assert_eq!(upload(&app, &f, 2, batch.clone()).await.0, 403);
    for (outcome, status) in [
        ("enroll", 403),
        ("reissue", 403),
        ("invalid", 401),
        ("unavailable", 503),
    ] {
        let mut fixture = f.clone();
        fixture["worker_auth"] = json!(outcome);
        assert_eq!(upload(&app, &fixture, 1, batch.clone()).await.0, status);
    }
    let (code, receipt) = upload(&app, &f, 1, batch.clone()).await;
    assert_eq!(code, 200);
    assert_eq!(
        receipt,
        json!({"status":"ok","imported":3,"source":"desk","skipped":["?"]})
    );
    for change in [
        json!({"account_id":"bad"}),
        json!({"date":"2025-02-29"}),
        json!({"fx_rate_usd":"NaN"}),
    ] {
        let mut invalid = batch.clone();
        invalid["readings"][0]["balance"] = json!(88);
        invalid["readings"][4]
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert_eq!(upload(&app, &f, 1, invalid).await.0, 422);
    }
    let guard = state.lock().unwrap();
    let imports = &guard.imports;
    assert_eq!(imports.originals().len(), rows.len());
    for (received, original) in imports.originals().iter().zip(rows) {
        assert_eq!(received.source, "desk");
        assert_eq!(received.row, original);
    }
    assert_eq!(imports.series().len(), 3);
    for (stream, series) in imports.series() {
        assert_eq!(stream.source(), "desk");
        assert_eq!(series.days().len(), 1);
        assert_eq!(
            series.days().values().next().unwrap().amount,
            row["balance"].as_f64().unwrap()
        );
    }
}

#[tokio::test]
async fn batch_limit_counts_input_even_for_duplicate_days() {
    let row = json!({"slug":"grass","balance":0,"date":"2026-01-01"});
    for (n, status, days) in [(2000, 200, 1), (2001, 422, 0)] {
        let state = Shared::default();
        let app = routes_with_state(state.clone());
        let body = json!({"client_id":"desk","readings":vec![row.clone();n]});
        let (code, result) = upload(&app, &fixture(), 1, body).await;
        assert_eq!(code, status);
        if code == 200 {
            assert_eq!(result["imported"], n);
        }
        let guard = state.lock().unwrap();
        assert_eq!(
            guard
                .imports
                .series()
                .values()
                .map(|s| s.days().len())
                .sum::<usize>(),
            days
        );
    }
}

#[tokio::test]
async fn calendar_validation_precedes_identity_lookup_and_has_a_field_location() {
    let app = routes();
    let f = fixture();
    for (date, message) in [
        ("bad", "Value error, date must be YYYY-MM-DD"),
        (
            "2026-02-29",
            "Value error, date must be a real calendar date",
        ),
        ("2026-02-01", "Value error, date cannot be in the future"),
    ] {
        let body =
            json!({"client_id":"missing","readings":[{"slug":"unknown","date":date,"balance":1}]});
        let (code, result) = upload(&app, &f, 99, body).await;
        assert_eq!(code, 422);
        assert_eq!(
            result,
            json!({"detail":[{"loc":["body", "readings", 0, "date"],"type":"value_error","msg":message}]})
        );
    }
    assert_eq!(upload(&app, &f, 1, json!({"readings":[]})).await.0, 422);
}

#[tokio::test]
async fn enrollment_boundary_and_public_address_warning() {
    let app = routes();
    let mut f = fixture();
    f["workers"][2]["url"] = json!("http://sample.invalid");
    f["workers"][2]["status"] = json!("online");
    f["workers"][2]["key_issued_at"] = json!("2026-01-30 00:00:00");
    let (_, list, _) = send(&app, &f, "owner", 1, "GET", "", Value::Null).await;
    assert_eq!(list[1]["enrollment"], "pending");
    let (code, body, intent) = send(
        &app,
        &f,
        "writer",
        1,
        "POST",
        "/3/command",
        json!({"command":"stop"}),
    )
    .await;
    assert_eq!(code, 400);
    assert_eq!(body["detail"], list[1]["url_refused"]);
    assert!(intent.is_none());
    f["workers"][2]["key_issued_at"] = json!("malformed");
    assert_eq!(
        send(&app, &f, "viewer", 1, "GET", "/3", Value::Null)
            .await
            .1["locked_out"],
        false
    );
}

#[tokio::test]
async fn worker_path_and_body_errors_are_typed_and_redacted() {
    let app = routes();
    let f = fixture();
    let path_error = json!({
        "type":"int_parsing", "loc":["path","worker_id"],
        "msg":"Input should be a valid integer, unable to parse string as an integer"
    });
    for method in ["GET", "DELETE"] {
        assert_eq!(
            send(&app, &f, "owner", 1, method, "/bad", Value::Null).await,
            (422, json!({"detail":[path_error]}), None)
        );
    }
    let missing_client =
        json!({"type":"missing","loc":["body","client_id"],"msg":"Field required"});
    for path in ["/earnings-import", "/retire"] {
        assert_eq!(
            send(&app, &f, "worker", 1, "POST", path, json!({})).await,
            (422, json!({"detail":[missing_client]}), None)
        );
    }
    let command_type = json!({"type":"string_type","loc":["body","command"],"msg":"Input should be a valid string"});
    let spec_type = json!({"type":"dict_type","loc":["body","spec"],"msg":"Input should be a valid dictionary"});
    for (input, error) in [
        (
            json!({}),
            json!({"type":"missing","loc":["body","command"],"msg":"Field required"}),
        ),
        (json!({"command":2}), command_type.clone()),
        (json!({"command":"stop","spec":[]}), spec_type.clone()),
    ] {
        assert_eq!(
            send(&app, &f, "owner", 1, "POST", "/77/command", input).await,
            (422, json!({"detail":[error]}), None)
        );
    }
    let input = json!({"command":null,"spec":["private"],"step_up_password":{"hidden":true}});
    assert_eq!(
        send(&app, &f, "owner", 1, "POST", "/bad/command", input).await,
        (
            422,
            json!({"detail":[path_error, command_type, spec_type,
                {"type":"string_type","loc":["body","step_up_password"],"msg":"Input should be a valid string"}
            ]}),
            None
        )
    );
}

#[tokio::test]
async fn invalid_readings_report_every_field_in_model_order_without_committing() {
    let state = Shared::default();
    let app = routes_with_state(state.clone());
    let f = fixture();
    let missing = json!([
        {"loc":["body","readings",0,"slug"],"type":"missing","msg":"Field required"},
        {"loc":["body","readings",0,"balance"],"type":"missing","msg":"Field required"}
    ]);
    let body = json!({"client_id":"desk","readings":[{"date":"2024-01-01"}]});
    assert_eq!(
        upload(&app, &f, 1, body).await,
        (422, json!({"detail":missing}))
    );

    let body = json!({"client_id":null,"readings":[
        {"slug":"grass","balance":1,"date":"2024-02-29"},
        {"date":"2024-02-30","balance":null,"slug":2,"currency":false,"fx_rate_usd":"NaN"},
        {"slug":"unmapped","balance":2,"date":"bad"}
    ]});
    assert_eq!(
        upload(&app, &f, 1, body).await,
        (
            422,
            json!({"detail":[
                {"loc":["body","client_id"],"type":"string_type","msg":"Input should be a valid string"},
                {"loc":["body","readings",1,"slug"],"type":"string_type","msg":"Input should be a valid string"},
                {"loc":["body","readings",1,"balance"],"type":"float_type","msg":"Input should be a valid number"},
                {"loc":["body","readings",1,"date"],"type":"value_error","msg":"Value error, date must be a real calendar date"},
                {"loc":["body","readings",1,"currency"],"type":"string_type","msg":"Input should be a valid string"},
                {"loc":["body","readings",1,"fx_rate_usd"],"type":"finite_number","msg":"Input should be a finite number"},
                {"loc":["body","readings",2,"date"],"type":"value_error","msg":"Value error, date must be YYYY-MM-DD"}
            ]})
        )
    );
    let directory = state.lock().unwrap();
    assert!(directory.imports.originals().is_empty());
    assert!(directory.imports.series().is_empty());
}

#[tokio::test]
async fn verified_worker_reports_its_result_only_after_authorization() {
    let mut f = fixture();
    f["workers"][0]["lifecycle"] =
        json!({"sample":{"copies":[{"instance":1,"name":"sample-one"}]}});
    let app = routes();
    let body = json!({"command":"start","slug":"sample"});
    let (code, _, intent) = send(&app, &f, "viewer", 1, "POST", "/1/command", body.clone()).await;
    assert_eq!(code, 403);
    assert!(intent.is_none());
    let (code, result, intent) = send(&app, &f, "writer", 1, "POST", "/1/command", body).await;
    assert_eq!(code, 200);
    assert_eq!(result, json!({"status":"started"}));
    assert_eq!(intent.unwrap().worker_id, 1);
}

/// L33 (proposal §7 #33): Desktop 2.3.0 has no release check, so the Fleet row of a
/// 4.0 server carries the notice. Before 4.0 the row stays as 2.x had it.
#[tokio::test]
async fn a_desktop_older_than_the_lockstep_release_gets_the_notice() {
    let app = routes();
    let desk = |f: &Value| {
        let f = f.clone();
        let app = app.clone();
        async move {
            let (status, list, _) = send(&app, &f, "viewer", 1, "GET", "", Value::Null).await;
            assert_eq!(status, 200);
            list.as_array()
                .unwrap()
                .iter()
                .find(|w| w["id"] == 1)
                .cloned()
                .unwrap()
        }
    };

    // Pre-4.0 latest: no Desktop reference and no card, as in 2.x.
    let mut f = fixture();
    let old = desk(&f).await;
    assert!(old["latest_version"].is_null());
    assert!(old["reference_version"].is_null());
    assert_eq!(old["update_available"], false);
    assert_eq!(old["version_skew"], false);
    assert!(old.get("desktop_update").is_none());

    // 4.0 is out and the Desktop reports 2.3.0.
    f["latest"] = json!("v4.0.0");
    f["workers"][0]["system_info"]["version"] = json!("2.3.0");
    let row = desk(&f).await;
    assert_eq!(row["latest_version"], "v4.0.0");
    assert!(row["reference_version"].is_null());
    assert_eq!(row["version_skew"], false);
    assert_eq!(row["update_available"], true);
    let card = &row["desktop_update"];
    assert_eq!(card["current"], "2.3.0");
    assert_eq!(card["latest"], "v4.0.0");
    assert_eq!(card["update_available"], true);
    assert_eq!(
        card["download_url"],
        "https://github.com/GeiserX/CashPilot/releases/tag/v4.0.0"
    );
    let notice = card["notice"].as_str().unwrap();
    assert!(notice.contains("Desktop 4.0.0 is out"), "{notice}");
    assert!(notice.contains("does not update itself"), "{notice}");

    // A Desktop already on 4.0 gets the card without a notice.
    f["workers"][0]["system_info"]["version"] = json!("v4.0.0");
    let current = desk(&f).await;
    assert_eq!(current["update_available"], false);
    assert_eq!(current["desktop_update"]["update_available"], false);
    assert!(current["desktop_update"]["notice"].is_null());

    // A server-only worker is not touched by the Desktop card.
    let (_, list, _) = send(&app, &f, "viewer", 1, "GET", "", Value::Null).await;
    for w in list.as_array().unwrap().iter().filter(|w| w["id"] != 1) {
        assert!(w.get("desktop_update").is_none());
    }
}

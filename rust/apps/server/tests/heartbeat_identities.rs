//! End-to-end and differential tests for device identity reconciliation on heartbeat.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::identity_proof::{derive_copy_env, identity_digest};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Duration, TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};
use tower::ServiceExt;

const FLEET_KEY: &str = "fixture-fleet-key-identities-test";

fn test_store() -> (tempfile::TempDir, Arc<ServerStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .expect("open store");
    (dir, Arc::new(store))
}

fn router_at(
    store: Arc<ServerStore>,
    now: DateTime<Utc>,
) -> cashpilot_server::router::ServerRouters {
    build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("fixture-secret-key-identities-test"),
        bearer: BearerKeys {
            fleet: Some(Secret::new(FLEET_KEY)),
            admin: Some(Secret::new("fixture-admin-key-identities-test")),
            readonly: None,
            metrics: None,
        },
        session_epoch: 1.0,
        secure_cookie: SecureCookiePolicy::Never,
        trusted_proxy: false,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        scheduler: None,
        rates: None,
        fixed_now: Some(now),
    })
    .expect("build routers")
}

async fn send_heartbeat(
    routers: &cashpilot_server::router::ServerRouters,
    payload: Value,
) -> (StatusCode, Value) {
    send_heartbeat_with_key(routers, FLEET_KEY, payload).await
}

/// Join with the shared key, then confirm the worker's own key, as a worker does.
async fn join_fleet(
    routers: &cashpilot_server::router::ServerRouters,
    payload: Value,
) -> (i64, String) {
    let (st, body) = send_heartbeat(routers, payload.clone()).await;
    assert_eq!(st, StatusCode::OK);
    let own_key = body["worker_key"].as_str().unwrap().to_owned();
    let (st, _) = send_heartbeat_with_key(routers, &own_key, payload).await;
    assert_eq!(st, StatusCode::OK);
    (body["worker_id"].as_i64().unwrap(), own_key)
}

async fn send_heartbeat_with_key(
    routers: &cashpilot_server::router::ServerRouters,
    key: &str,
    payload: Value,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = routers.fleet.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[derive(Debug, PartialEq, Eq)]
struct IdentityRow {
    instance: String,
    name: String,
    value: String,
    status: String,
}

fn read_identities(store: &ServerStore, slug: &str, wid: i64) -> Vec<IdentityRow> {
    store
        .with_connection(|conn| -> rusqlite::Result<Vec<IdentityRow>> {
            let mut stmt = conn.prepare(
                "SELECT instance, name, value_encrypted, status FROM device_identities \
                 WHERE slug = ?1 AND worker_id = ?2 ORDER BY instance, name, id",
            )?;
            let rows = stmt
                .query_map(params![slug, wid], |r| {
                    let enc: String = r.get(2)?;
                    let val = store.fernet().decrypt_value(&enc).unwrap_or_default();
                    Ok(IdentityRow {
                        instance: r.get(0)?,
                        name: r.get(1)?,
                        value: val,
                        status: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap()
}

fn proxyrack_id_keys() -> (Vec<String>, Value) {
    let cat = cashpilot_catalog::Catalog::load_entries(
        cashpilot_bundled_assets::service_entries().map(|(p, b)| (std::path::PathBuf::from(p), b)),
        cashpilot_bundled_assets::ratings_yml(),
    )
    .expect("bundled catalog");
    let svc = cat.get("proxyrack").expect("proxyrack in catalog");
    let keys = cat
        .all_identity_keys()
        .remove("proxyrack")
        .expect("proxyrack identity keys");
    let docker = svc.data().get("docker").cloned().unwrap_or(Value::Null);
    (keys, docker)
}

fn save_spec(store: &ServerStore, slug: &str, wid: i64, spec: &Value, deployed_at: &str) {
    let enc = store.fernet().encrypt_value(&spec.to_string()).unwrap();
    store
        .with_connection(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![slug, wid, enc, deployed_at],
            )
        })
        .unwrap();
}

#[tokio::test]
async fn heartbeat_settles_pending_repairs_missing_retires_dropped_and_reconciles_proxied() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
    let t_over = t0 + Duration::hours(7);
    let (id_keys, docker_conf) = proxyrack_id_keys();
    let key_name = &id_keys[0]; // UUID
    let uuid1 = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    let uuid_new = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

    // Register worker via real heartbeat
    let routers0 = router_at(store.clone(), t0);
    let (st, body) = send_heartbeat(
        &routers0,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wid = body["worker_id"].as_i64().unwrap();

    // Save a deployment_spec for proxyrack (instances: 1) and a pending hold u1 for uuid_new
    let spec1 = json!({
        "instances": 1,
        "env": { key_name: uuid1 }
    });
    save_spec(&store, "proxyrack", wid, &spec1, "2026-06-01 09:00:00");

    // Insert an unconfirmed hold u1 with uuid_new at 09:50:00 (created BEFORE t_over - 6h)
    let enc_new = store.fernet().encrypt_value(uuid_new).unwrap();
    store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO device_identities \
                 (slug, worker_id, instance, kind, name, value_encrypted, source, status, first_seen, last_seen, holders) \
                 VALUES ('proxyrack', ?1, 'u1', 'env', ?2, ?3, 'deploy', 'active', '2026-06-01 09:50:00', '2026-06-01 09:50:00', 1)",
                params![wid, key_name, enc_new],
            )
        })
        .unwrap();

    // 1. Incomplete heartbeat (containers_listed: false) at t_over MUST NOT retire the hold u1!
    let routers_over = router_at(store.clone(), t_over);
    let (st, _) = send_heartbeat(
        &routers_over,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {
                "os": "linux",
                "containers_listed": false,
                "docker_available": true,
                "features": ["deploy_deadline"]
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].instance, "u1");
    assert_eq!(
        rows[0].status, "active",
        "incomplete heartbeat must never retire hold"
    );

    // 2. Heartbeat without deploy_deadline feature at t_over MUST NOT retire the hold u1!
    let (st, _) = send_heartbeat(
        &routers_over,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "docker_available": true,
                "features": []
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert_eq!(
        rows[0].status, "active",
        "worker without deploy_deadline must keep hold"
    );

    // 3. Heartbeat proving copy 1 runs uuid_new promotes u1 -> copy 1, and since over && aged, deletes u1!
    let mut env_new = BTreeMap::new();
    env_new.insert(key_name.clone(), uuid_new.to_owned());
    let digest_new = identity_digest(&id_keys, &env_new, FLEET_KEY).unwrap();
    let (st, _) = send_heartbeat(
        &routers_over,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "docker_available": true,
                "features": ["deploy_deadline"]
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "cont-1",
                "status": "running",
                "identity_digest": digest_new,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert_eq!(
        rows,
        vec![IdentityRow {
            instance: "1".into(),
            name: key_name.clone(),
            value: uuid_new.into(),
            status: "active".into(),
        }],
        "expected u1 promoted to instance 1 and hold deleted"
    );

    // 4. Repair missing copy 2 from digest, then drop copy 2 when spec has instances=1
    let base_env: BTreeMap<String, String> = [(key_name.clone(), uuid1.to_owned())].into();
    let env2 = derive_copy_env(&base_env, &docker_conf, "2").unwrap();
    let digest2 = identity_digest(&id_keys, &env2, FLEET_KEY).unwrap();
    let (st, _) = send_heartbeat(
        &routers_over,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "docker_available": true,
                "features": ["deploy_deadline"]
            },
            "containers": [
                {
                    "slug": "proxyrack",
                    "instance": 1,
                    "container_id": "cont-1",
                    "status": "running",
                    "identity_digest": digest_new,
                },
                {
                    "slug": "proxyrack",
                    "instance": 2,
                    "container_id": "cont-2",
                    "status": "running",
                    "identity_digest": digest2,
                }
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "2" && r.status == "active"),
        "expected copy 2 repaired from digest: {rows:?}"
    );

    // Incomplete heartbeat (proxied_listed: false) omitting copy 2 MUST NOT retire copy 2!
    let (st, _) = send_heartbeat(
        &routers_over,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "proxied_listed": false,
                "docker_available": true,
                "features": ["deploy_deadline"]
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "cont-1",
                "status": "running",
                "identity_digest": digest_new,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "2" && r.status == "active"),
        "incomplete heartbeat (proxied_listed: false) must not retire copy 2"
    );

    // Complete heartbeat omitting copy 2 retires copy 2 (since spec has instances=1)!
    let (st, _) = send_heartbeat(
        &routers_over,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "proxied_listed": true,
                "docker_available": true,
                "features": ["deploy_deadline"]
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "cont-1",
                "status": "running",
                "identity_digest": digest_new,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "2" && r.status == "retired"),
        "complete heartbeat omitting extra copy 2 above spec count must retire copy 2: {rows:?}"
    );

    // 5. Reconcile proxied copy p7 from digest under system_info.proxied
    store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (7, 'enc', '{}')",
                [],
            )?;
            conn.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, rename_pending) VALUES (7, ?1, 'proxyrack', 0)",
                [wid],
            )
        })
        .unwrap();
    let env_p7 = derive_copy_env(&base_env, &docker_conf, "p7").unwrap();
    let digest_p7 = identity_digest(&id_keys, &env_p7, FLEET_KEY).unwrap();
    let (st, _) = send_heartbeat(
        &routers_over,
        json!({
            "name": "id-box",
            "client_id": "cid-id-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "proxied_listed": true,
                "docker_available": true,
                "proxied": [{
                    "slug": "proxyrack",
                    "proxy_id": 7,
                    "container_id": "cont-p7",
                    "identity_digest": digest_p7,
                }]
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "cont-1",
                "status": "running",
                "identity_digest": digest_new,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "p7" && r.status == "active"),
        "expected proxied copy p7 reconciled from digest: {rows:?}"
    );
}

fn lan_ip() -> std::net::IpAddr {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:80")?;
            Ok(s.local_addr()?.ip())
        })
        .expect("local private ip")
}

#[tokio::test]
async fn deploy_copy_1_only_rechecks_already_running_unproven_copy_2() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 13, 0, 0).unwrap();
    let routers = router_at(store.clone(), t0);

    let mock_worker = axum::Router::new()
        .route(
            "/api/containers",
            axum::routing::get(|| async { axum::Json(json!({"containers": []})) }),
        )
        .route(
            "/api/containers/{slug}",
            axum::routing::delete(|| async { axum::Json(json!({"status": "removed"})) }),
        )
        .route(
            "/api/containers/{slug}/instances/{n}",
            axum::routing::delete(|| async { axum::Json(json!({"status": "removed"})) }),
        )
        .route(
            "/api/containers/{slug}/deploy-checked",
            axum::routing::get(|| async { axum::Json(json!({"exists": false})) }).post(|| async {
                axum::Json(json!({
                    "status": "deployed",
                    "container_id": "abcdef123456"
                }))
            }),
        )
        .route(
            "/api/containers/{slug}/deploy",
            axum::routing::post(|| async {
                axum::Json(json!({
                    "status": "deployed",
                    "container_id": "abcdef123456"
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_worker).await;
    });

    let (id_keys, docker_conf) = proxyrack_id_keys();
    let base_uuid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let base_env = BTreeMap::from([
        ("UUID".to_owned(), base_uuid.to_owned()),
        ("DEVICE_NAME".to_owned(), "recheck-box".to_owned()),
    ]);
    let env2 = derive_copy_env(&base_env, &docker_conf, "2").unwrap();
    let digest2 = identity_digest(&id_keys, &env2, FLEET_KEY).unwrap();

    // 1. Heartbeat before any deploy record exists: copy 2 is running and unproven -> cached as checked.
    let (wid, own_key) = join_fleet(
        &routers,
        json!({
            "name": "recheck-box",
            "client_id": "cid-recheck-box",
            "url": format!("http://{addr}"),
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "docker_available": true
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 2,
                "container_id": "cont-copy2-existing",
                "status": "running",
                "identity_digest": digest2,
            }]
        }),
    )
    .await;
    assert!(
        read_identities(&store, "proxyrack", wid).is_empty(),
        "copy 2 cannot be proven before a deploy record exists"
    );

    // 2. Deploy copy 1 only through the real `/api/deploy/proxyrack` route (instances: 1).
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/deploy/proxyrack?worker_id={wid}"))
        .header(
            header::AUTHORIZATION,
            "Bearer fixture-admin-key-identities-test",
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "env": {
                    "UUID": base_uuid,
                    "DEVICE_NAME": "recheck-box"
                },
                "instances": 1
            })
            .to_string(),
        ))
        .unwrap();
    let resp = routers.ui.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        st,
        StatusCode::OK,
        "deploy copy 1 failed: {}",
        String::from_utf8_lossy(&bytes)
    );

    // 3. Next heartbeat with copy 2 unchanged (same container_id & digest2):
    //    record fingerprint changed so copy 2 is re-checked and recorded as active.
    let (st, _) = send_heartbeat_with_key(
        &routers,
        &own_key,
        json!({
            "name": "recheck-box",
            "client_id": "cid-recheck-box",
            "url": format!("http://{addr}"),
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "docker_available": true
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 2,
                "container_id": "cont-copy2-existing",
                "status": "running",
                "identity_digest": digest2,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "2" && r.status == "active"),
        "copy 2 must be re-checked and recorded after copy 1 deploy saved the record: {rows:?}"
    );
    srv.abort();
}

#[tokio::test]
async fn identity_reconcile_guards_keys_phones_legacy_records_holds_and_locks() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 14, 0, 0).unwrap();
    let routers = router_at(store.clone(), t0);

    let (id_keys, docker_conf) = proxyrack_id_keys();
    let uuid1 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let env1 = BTreeMap::from([
        ("UUID".to_owned(), uuid1.to_owned()),
        ("DEVICE_NAME".to_owned(), "guard-box".to_owned()),
    ]);
    let spec_enc = store
        .fernet()
        .encrypt_value(&json!({"env": env1, "instances": 1}).to_string())
        .unwrap();

    // Phone worker never gets identity ledger rows.
    let dig_fleet = identity_digest(&id_keys, &env1, FLEET_KEY).unwrap();
    let (st, pbody) = send_heartbeat(
        &routers,
        json!({
            "name": "phone-guard",
            "client_id": "cid-phone-guard",
            "system_info": {
                "device_type": "android",
                "os": "android",
                "containers_listed": true
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "phone-c1",
                "status": "running",
                "identity_digest": dig_fleet,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let phone_wid = pbody["worker_id"].as_i64().unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('proxyrack', ?1, ?2)",
                params![phone_wid, spec_enc],
            )
        })
        .unwrap();
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "phone-guard",
            "client_id": "cid-phone-guard",
            "system_info": {
                "device_type": "android",
                "os": "android",
                "containers_listed": true
            },
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "phone-c1",
                "status": "running",
                "identity_digest": dig_fleet,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        read_identities(&store, "proxyrack", phone_wid).is_empty(),
        "phone workers must not write device_identities"
    );

    // Register Linux worker 1 and Linux worker 2 (which does NOT run the legacy container).
    let (st, wbody) = send_heartbeat(
        &routers,
        json!({
            "name": "guard-box",
            "client_id": "cid-guard-box",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wid = wbody["worker_id"].as_i64().unwrap();

    let (st, w2body) = send_heartbeat(
        &routers,
        json!({
            "name": "other-box",
            "client_id": "cid-other-box",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wid2 = w2body["worker_id"].as_i64().unwrap();

    // Legacy fleet-wide `deployments` row (no `deployment_specs` row) with worker's own key:
    // Worker 2 runs a different container and must NOT borrow worker 1's fleet-wide record.
    let own_key = "fixture-worker-own-digest-key";
    let own_key_enc = store.fernet().encrypt_value(own_key).unwrap();
    let dig_own = identity_digest(&id_keys, &env1, own_key).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET api_key_enc = ?1 WHERE id = ?2",
                params![own_key_enc, wid],
            )?;
            c.execute(
                "INSERT INTO deployments (slug, container_id, spec_encrypted) VALUES ('proxyrack', 'legacyabcdef123456', ?1)",
                [&spec_enc],
            )
        })
        .unwrap();

    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "other-box",
            "client_id": "cid-other-box",
            "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "differentcontainer99",
                "status": "running",
                "identity_digest": dig_fleet,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        read_identities(&store, "proxyrack", wid2).is_empty(),
        "a worker not running the legacy container must not borrow the fleet-wide record"
    );

    // Worker 1 runs the matching legacy container AND has a pending hold `u1` with distinct ids
    // (not in the legacy spec): only hold settlement can promote `u1`, proving the fleet-wide
    // record counts as a record when settling a hold.
    let uuid_hold = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let env_hold = BTreeMap::from([
        ("UUID".to_owned(), uuid_hold.to_owned()),
        ("DEVICE_NAME".to_owned(), "guard-box".to_owned()),
    ]);
    let dig_hold = identity_digest(&id_keys, &env_hold, own_key).unwrap();
    let fresh_ts = t0.format("%Y-%m-%d %H:%M:%S").to_string();
    let enc_u = store.fernet().encrypt_value(uuid_hold).unwrap();
    let enc_d = store.fernet().encrypt_value("guard-box").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO device_identities \
                 (slug, worker_id, instance, kind, name, value_encrypted, source, status, first_seen, last_seen) \
                 VALUES ('proxyrack', ?1, 'u1', 'env', 'UUID', ?2, 'deploy', 'active', ?3, ?3), \
                        ('proxyrack', ?1, 'u1', 'env', 'DEVICE_NAME', ?4, 'deploy', 'active', ?3, ?3)",
                params![wid, enc_u, fresh_ts, enc_d],
            )
        })
        .unwrap();

    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "guard-box",
            "client_id": "cid-guard-box",
            "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "legacyabcdef",
                "status": "running",
                "identity_digest": dig_hold,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "1" && r.status == "active" && r.value == uuid_hold),
        "legacy fleet-wide record + worker own key must promote hold u1 to active copy 1: {rows:?}"
    );

    // Also prove direct repair from the legacy fleet-wide record when copy 1 runs `uuid1`.
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "guard-box",
            "client_id": "cid-guard-box",
            "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
            "containers": [{
                "slug": "proxyrack",
                "instance": 1,
                "container_id": "legacyabcdef",
                "status": "running",
                "identity_digest": dig_own,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "1" && r.status == "active" && r.value == uuid1),
        "legacy fleet-wide record + worker own key must repair copy 1 to uuid1: {rows:?}"
    );

    // Unaged hold `u1` stays active when a complete heartbeat does not prove it before deadline.
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "guard-box",
            "client_id": "cid-guard-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "docker_available": true,
                "features": ["deploy_deadline"]
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "u1" && r.status == "active"),
        "unaged hold u1 must stay active before PENDING_IDENTITY_SECONDS: {rows:?}"
    );

    // Expired hold `u3` with unreadable value_encrypted still expires and retires.
    let old_ts = (t0 - Duration::hours(7))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO device_identities \
                 (slug, worker_id, instance, kind, name, value_encrypted, source, status, first_seen, last_seen) \
                 VALUES ('proxyrack', ?1, 'u3', 'env', 'UUID', 'corrupted-not-fernet', 'deploy', 'active', ?2, ?2)",
                params![wid, old_ts],
            )
        })
        .unwrap();
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "guard-box",
            "client_id": "cid-guard-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "docker_available": true,
                "features": ["deploy_deadline"]
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let u3_active: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM device_identities WHERE worker_id = ?1 AND instance = 'u3' AND status = 'active'",
                [wid],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        u3_active, 0,
        "expired hold with unreadable value must retire"
    );

    // Proxied copy whose lock is held is skipped without blocking; once released, next beat records it.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('proxyrack', ?1, ?2)",
                params![wid, spec_enc],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (17, 'enc', '{}')",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, rename_pending) VALUES (17, ?1, 'proxyrack', 0)",
                [wid],
            )
        })
        .unwrap();
    let env_p17 = derive_copy_env(&env1, &docker_conf, "p17").unwrap();
    let dig_p17 = identity_digest(&id_keys, &env_p17, own_key).unwrap();
    let lock = cashpilot_server_jobs::fleet_state::proxied_copy_lock(17, wid, "proxyrack");
    let guard = lock.lock_owned().await;
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "guard-box",
            "client_id": "cid-guard-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "proxied_listed": true,
                "docker_available": true,
                "proxied": [{
                    "slug": "proxyrack",
                    "proxy_id": 17,
                    "container_id": "cont-p17",
                    "identity_digest": dig_p17,
                }]
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !read_identities(&store, "proxyrack", wid)
            .iter()
            .any(|r| r.instance == "p17" && r.status == "active"),
        "proxied copy must be skipped while its copy lock is held"
    );
    drop(guard);
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "guard-box",
            "client_id": "cid-guard-box",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "proxied_listed": true,
                "docker_available": true,
                "proxied": [{
                    "slug": "proxyrack",
                    "proxy_id": 17,
                    "container_id": "cont-p17",
                    "identity_digest": dig_p17,
                }]
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        read_identities(&store, "proxyrack", wid)
            .iter()
            .any(|r| r.instance == "p17" && r.status == "active"),
        "proxied copy p17 must record once its copy lock is released"
    );
}

#[tokio::test]
async fn heartbeat_during_deploy_and_concurrent_heartbeats_for_same_worker() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 15, 0, 0).unwrap();
    let routers = router_at(store.clone(), t0);

    let deploy_entered = Arc::new(tokio::sync::Notify::new());
    let release_deploy = Arc::new(tokio::sync::Notify::new());
    let (de1, rd1) = (Arc::clone(&deploy_entered), Arc::clone(&release_deploy));
    let (de2, rd2) = (Arc::clone(&deploy_entered), Arc::clone(&release_deploy));

    // Mock worker pauses inside deploy until the concurrent heartbeats finish, proving a
    // heartbeat lands mid-deploy without blocking on it.
    let mock_worker = axum::Router::new()
        .route(
            "/api/containers",
            axum::routing::get(|| async { axum::Json(json!({"containers": []})) }),
        )
        .route(
            "/api/containers/{slug}",
            axum::routing::delete(|| async { axum::Json(json!({"status": "removed"})) }),
        )
        .route(
            "/api/containers/{slug}/instances/{n}",
            axum::routing::delete(|| async { axum::Json(json!({"status": "removed"})) }),
        )
        .route(
            "/api/containers/{slug}/deploy-checked",
            axum::routing::get(|| async { axum::Json(json!({"exists": false})) }).post(move || {
                let (de, rd) = (Arc::clone(&de1), Arc::clone(&rd1));
                async move {
                    de.notify_one();
                    rd.notified().await;
                    axum::Json(json!({
                        "status": "deployed",
                        "container_id": "abcdef654321"
                    }))
                }
            }),
        )
        .route(
            "/api/containers/{slug}/deploy",
            axum::routing::post(move || {
                let (de, rd) = (Arc::clone(&de2), Arc::clone(&rd2));
                async move {
                    de.notify_one();
                    rd.notified().await;
                    axum::Json(json!({
                        "status": "deployed",
                        "container_id": "abcdef654321"
                    }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_worker).await;
    });

    let (wid, own_key) = join_fleet(
        &routers,
        json!({
            "name": "conc-box",
            "client_id": "cid-conc-box",
            "url": format!("http://{addr}"),
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": []
        }),
    )
    .await;

    let (id_keys, _) = proxyrack_id_keys();
    let base_uuid = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    let base_env = BTreeMap::from([
        ("UUID".to_owned(), base_uuid.to_owned()),
        ("DEVICE_NAME".to_owned(), "conc-box".to_owned()),
    ]);
    let dig1 = identity_digest(&id_keys, &base_env, FLEET_KEY).unwrap();
    let deploy_req = Request::builder()
        .method("POST")
        .uri(format!("/api/deploy/proxyrack?worker_id={wid}"))
        .header(
            header::AUTHORIZATION,
            "Bearer fixture-admin-key-identities-test",
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "env": {"UUID": base_uuid, "DEVICE_NAME": "conc-box"},
                "instances": 1
            })
            .to_string(),
        ))
        .unwrap();

    let hb_payload = json!({
        "name": "conc-box",
        "client_id": "cid-conc-box",
        "url": format!("http://{addr}"),
        "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
        "containers": [{
            "slug": "proxyrack",
            "instance": 1,
            "name": "cashpilot-proxyrack",
            "container_id": "abcdef654321",
            "status": "running",
            "identity_digest": dig1,
            "net_rx_bytes": 1000,
            "net_tx_bytes": 2000
        }]
    });

    let ui = routers.ui.clone();
    let deploy_task = tokio::spawn(async move { ui.oneshot(deploy_req).await.unwrap().status() });
    tokio::time::timeout(std::time::Duration::from_secs(5), deploy_entered.notified())
        .await
        .expect("deploy must reach mock worker");

    let (hb1, hb2) = tokio::join!(
        send_heartbeat_with_key(&routers, &own_key, hb_payload.clone()),
        send_heartbeat_with_key(&routers, &own_key, hb_payload),
    );
    assert_eq!(hb1.0, StatusCode::OK);
    assert_eq!(hb2.0, StatusCode::OK);

    release_deploy.notify_waiters();
    assert_eq!(deploy_task.await.unwrap(), StatusCode::OK);

    // Active copy 1 identity from deploy is intact.
    let rows = read_identities(&store, "proxyrack", wid);
    assert!(
        rows.iter()
            .any(|r| r.instance == "1" && r.status == "active" && r.value == base_uuid),
        "deploy identity must remain active after concurrent heartbeats: {rows:?}"
    );
    srv.abort();
}

/// Copy 1 of proxyrack runs the recorded id Y (`saved_at` is when that deploy was saved), and
/// u1 holds id X since 09:50 for a deploy whose answer never came.
struct Held {
    store: Arc<ServerStore>,
    wid: i64,
    id_keys: Vec<String>,
    _dir: tempfile::TempDir,
}

const X: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const Y: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

impl Held {
    async fn new(saved_at: &str) -> Self {
        let (dir, store) = test_store();
        let (id_keys, _) = proxyrack_id_keys();
        let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 9, 0, 0).unwrap();
        let (st, body) = send_heartbeat(
            &router_at(store.clone(), t0),
            json!({"name": "id-box", "client_id": "cid-id-box", "system_info": {}, "containers": []}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let wid = body["worker_id"].as_i64().unwrap();
        let spec = json!({"instances": 1, "env": {&id_keys[0]: Y}});
        save_spec(&store, "proxyrack", wid, &spec, saved_at);
        for (copy, value, seen) in [("1", Y, saved_at), ("u1", X, "2026-06-01 09:50:00")] {
            let value = store.fernet().encrypt_value(value).unwrap();
            store
                .with_connection(|conn| {
                    conn.execute(
                        "INSERT INTO device_identities \
                         (slug, worker_id, instance, kind, name, value_encrypted, first_seen, last_seen) \
                         VALUES ('proxyrack', ?1, ?2, 'env', ?3, ?4, ?5, ?5)",
                        params![wid, copy, id_keys[0], value, seen],
                    )
                })
                .unwrap();
        }
        Self {
            store,
            wid,
            id_keys,
            _dir: dir,
        }
    }

    fn digest(&self, id: &str) -> String {
        let env = BTreeMap::from([(self.id_keys[0].clone(), id.to_owned())]);
        identity_digest(&self.id_keys, &env, FLEET_KEY).unwrap()
    }

    /// A full heartbeat of this box at `hour`, which lists copy 1 with this digest.
    /// Returns (copy, id, status) of every row.
    async fn heartbeat(&self, hour: u32, digest: Option<&str>) -> Vec<(String, String, String)> {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, hour, 0, 0).unwrap();
        let mut container = json!({
            "slug": "proxyrack",
            "instance": 1,
            "container_id": "cont-1",
            "status": "running",
        });
        if let Some(digest) = digest {
            container["identity_digest"] = json!(digest);
        }
        let (st, _) = send_heartbeat(
            &router_at(self.store.clone(), now),
            json!({
                "name": "id-box",
                "client_id": "cid-id-box",
                "system_info": {
                    "os": "linux",
                    "containers_listed": true,
                    "docker_available": true,
                    "features": ["deploy_deadline"]
                },
                "containers": [container]
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        read_identities(&self.store, "proxyrack", self.wid)
            .into_iter()
            .map(|row| (row.instance, row.value, row.status))
            .collect()
    }
}

fn id_row(copy: &str, id: &str, status: &str) -> (String, String, String) {
    (copy.into(), id.into(), status.into())
}

#[tokio::test]
async fn a_late_heartbeat_does_not_undo_the_deploy_that_was_saved_after_the_hold() {
    // The heartbeat was built while the container of the unanswered deploy still ran. A newer
    // deploy with id Y has answered since, so copy 1 keeps Y, and X stays taken.
    let held = Held::new("2026-06-01 09:55:00").await;
    let proof = held.digest(X);
    assert_eq!(
        held.heartbeat(10, Some(&proof)).await,
        [id_row("1", Y, "active"), id_row("u1", X, "active")]
    );

    // The control: with the record older than the hold, the same heartbeat settles it.
    let held = Held::new("2026-06-01 09:00:00").await;
    let rows = held.heartbeat(10, Some(&proof)).await;
    assert!(rows.contains(&id_row("1", X, "active")), "{rows:?}");
    assert!(!rows.contains(&id_row("1", Y, "active")), "{rows:?}");
}

#[tokio::test]
async fn a_hold_past_its_time_ends_only_when_the_copy_proves_its_recorded_id() {
    let held = Held::new("2026-06-01 09:00:00").await;
    let both = [id_row("1", Y, "active"), id_row("u1", X, "active")];
    // The copy may run the held id: nothing says which one it has.
    assert_eq!(held.heartbeat(17, None).await, both);
    let unknown = "0".repeat(64);
    assert_eq!(held.heartbeat(17, Some(&unknown)).await, both);

    let proof = held.digest(Y);
    assert_eq!(
        held.heartbeat(17, Some(&proof)).await,
        [id_row("1", Y, "active"), id_row("u1", X, "retired")]
    );
}

#[tokio::test]
async fn routed_copy_heartbeat_proves_unanswered_deploy_while_plain_copy_does_not() {
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
    let (id_keys, _) = proxyrack_id_keys();
    let key_name = &id_keys[0];
    let pr_uuid = "ab".repeat(32);

    for routed in [true, false] {
        let (_dir, store) = test_store();
        let routers = router_at(store.clone(), t0);
        let (wid, own_key) = join_fleet(
            &routers,
            json!({
                "name": "box",
                "client_id": "client-a",
                "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
                "containers": []
            }),
        )
        .await;

        save_spec(
            &store,
            "proxyrack",
            wid,
            &json!({"env": {key_name: pr_uuid}, "route": {"proxy_id": 1}}),
            "2026-06-01 09:50:00",
        );

        let enc_uuid = store.fernet().encrypt_value(&pr_uuid).unwrap();
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO device_identities \
                     (slug, worker_id, instance, kind, name, value_encrypted, source, status, first_seen, last_seen, holders) \
                     VALUES ('proxyrack', ?1, 'u1', 'env', ?2, ?3, 'deploy', 'active', '2026-06-01 09:50:00', '2026-06-01 09:50:00', 1)",
                    params![wid, key_name, enc_uuid],
                )
            })
            .unwrap();

        let mut env_map = BTreeMap::new();
        env_map.insert(key_name.clone(), pr_uuid.clone());
        let digest = identity_digest(&id_keys, &env_map, &own_key).unwrap();
        let mut entry = json!({
            "slug": "proxyrack",
            "proxy_id": 1,
            "container_id": "e1",
            "status": "running",
            "identity_digest": digest
        });
        if routed {
            entry["routed"] = json!(true);
        }
        let (st, _) = send_heartbeat_with_key(
            &routers,
            &own_key,
            json!({
                "name": "box",
                "client_id": "client-a",
                "containers": [],
                "system_info": {
                    "os": "linux",
                    "docker_available": true,
                    "containers_listed": true,
                    "proxied_listed": true,
                    "routes_read": true,
                    "features": ["deploy_deadline"],
                    "proxied": [entry]
                }
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "routed={routed}");

        let active: Vec<IdentityRow> = read_identities(&store, "proxyrack", wid)
            .into_iter()
            .filter(|r| r.status == "active")
            .collect();
        let held_row = IdentityRow {
            instance: "u1".into(),
            name: key_name.clone(),
            value: pr_uuid.clone(),
            status: "active".into(),
        };
        let copy1_row = IdentityRow {
            instance: "1".into(),
            name: key_name.clone(),
            value: pr_uuid.clone(),
            status: "active".into(),
        };
        if routed {
            assert_eq!(
                active,
                vec![copy1_row, held_row],
                "routed copy must promote u1 to 1"
            );
        } else {
            assert_eq!(
                active,
                vec![held_row],
                "plain copy must not promote u1 to 1"
            );
        }
    }
}

#[tokio::test]
async fn routed_copy_without_proof_keeps_hold_past_deadline_across_all_six_cases() {
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
    let t_over = t0 + Duration::hours(7);
    let (id_keys, _) = proxyrack_id_keys();
    let key_name = &id_keys[0];
    let pr_uuid = "ab".repeat(32);

    type RoutedHoldCase<'a> = (&'a str, Option<Vec<Value>>, bool, Option<bool>);
    let cases: [RoutedHoldCase<'_>; 6] = [
        (
            "no-digest",
            Some(vec![
                json!({"slug": "proxyrack", "proxy_id": 1, "routed": true, "status": "running", "container_id": "e1"}),
            ]),
            true,
            None,
        ),
        ("unreadable-list", None, true, None),
        (
            "unreadable-routes",
            Some(vec![
                json!({"slug": "proxyrack", "proxy_id": 1, "status": "running", "container_id": "e1"}),
            ]),
            true,
            Some(false),
        ),
        (
            "routes-read-control",
            Some(vec![
                json!({"slug": "proxyrack", "proxy_id": 1, "status": "running", "container_id": "e1"}),
            ]),
            false,
            Some(true),
        ),
        ("gone-control", Some(vec![]), false, None),
        (
            "missing-earner-control",
            Some(vec![
                json!({"slug": "proxyrack", "proxy_id": 1, "routed": true, "status": "missing", "container_id": ""}),
            ]),
            false,
            None,
        ),
    ];

    for (label, proxied, expected_held, routes_read) in cases {
        let (_dir, store) = test_store();
        let routers0 = router_at(store.clone(), t0);
        let (wid, own_key) = join_fleet(
            &routers0,
            json!({
                "name": "box",
                "client_id": "client-a",
                "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
                "containers": []
            }),
        )
        .await;

        let enc_uuid = store.fernet().encrypt_value(&pr_uuid).unwrap();
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO device_identities \
                     (slug, worker_id, instance, kind, name, value_encrypted, source, status, first_seen, last_seen, holders) \
                     VALUES ('proxyrack', ?1, 'u1', 'env', ?2, ?3, 'deploy', 'active', '2026-06-01 09:50:00', '2026-06-01 09:50:00', 1)",
                    params![wid, key_name, enc_uuid],
                )
            })
            .unwrap();

        let mut info = json!({
            "os": "linux",
            "docker_available": true,
            "containers_listed": true,
            "features": ["deploy_deadline"],
            "proxied": proxied
        });
        if let Some(rr) = routes_read {
            info["routes_read"] = json!(rr);
        }
        let routers_over = router_at(store.clone(), t_over);
        let (st, _) = send_heartbeat_with_key(
            &routers_over,
            &own_key,
            json!({
                "name": "box",
                "client_id": "client-a",
                "containers": [{"slug": "other", "instance": 1, "container_id": "o1"}],
                "system_info": info
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "case={label}");

        let active: Vec<IdentityRow> = read_identities(&store, "proxyrack", wid)
            .into_iter()
            .filter(|r| r.status == "active")
            .collect();
        if expected_held {
            assert_eq!(
                active.len(),
                1,
                "case={label}: expected u1 to stay active, got {active:?}"
            );
            assert_eq!(active[0].instance, "u1", "case={label}");
        } else {
            assert!(
                active.is_empty(),
                "case={label}: expected u1 to be released, got {active:?}"
            );
        }
    }
}

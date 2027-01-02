//! Real TLS 1.3 integration test for the 8443 FleetListener mounting
//! `heartbeat_api::routes_v4` (`receive_v4`) and `earnings-import` behind
//! real per-worker / fleet key authentication.
#[cfg(unix)]
use std::net::SocketAddr;
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
};

#[cfg(unix)]
use axum::http::Method;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_fleet_tls::{StatusState, listener::FleetListener};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
#[cfg(unix)]
use hyper::client::conn::http1;
#[cfg(unix)]
use hyper_util::rt::TokioIo;
#[cfg(unix)]
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    version::TLS13,
};
#[cfg(unix)]
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use serde_json::{Value, json};
#[cfg(unix)]
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio_rustls::TlsConnector;
use tower::ServiceExt;

#[cfg(unix)]
#[derive(Debug)]
struct AcceptAnyCert;

#[cfg(unix)]
impl ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ED25519,
            SignatureScheme::RSA_PSS_SHA256,
        ]
    }
}

#[cfg(unix)]
async fn tls_post(
    addr: SocketAddr,
    method: Method,
    path: &str,
    auth_header: Option<&str>,
    body: String,
) -> (StatusCode, Value) {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCert))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

    let connector = TlsConnector::from(Arc::new(cfg));
    let stream = TcpStream::connect(addr).await.unwrap();
    let tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap();
    let (mut sender, conn) = http1::handshake(TokioIo::new(tls)).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(auth) = auth_header {
        req = req.header(header::AUTHORIZATION, auth);
    }
    let resp = sender
        .send_request(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(Body::new(resp.into_body()), 65536).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(json!({}));
    (status, json)
}

#[tokio::test]
async fn fleet_tls_8443_mounts_authenticated_routes_v4_and_moves_android_client_id() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);

    let fleet_key = "fleet-tls-bootstrap-key-8443";
    let admin_key = "fleet-tls-admin-key-8080";
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("fleet-tls-test-session-secret"),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(admin_key)),
            fleet: Some(Secret::new(fleet_key)),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    // Start real FleetListener on an ephemeral port (port 0).
    let mut listener = FleetListener::start(
        dir.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        Some(8080),
        routers.fleet.clone(),
    )
    .await;

    #[cfg(not(unix))]
    {
        // On non-Unix platforms `fleet-tls` intentionally fails closed with `LooseKey`
        // (keeping the dashboard up). Verify that refusal and still exercise the exact
        // authenticated `routes_v4 -> receive_v4` fleet router directly.
        assert_eq!(listener.status().state, StatusState::LooseKey);
        listener.stop().await;

        let unauth = routers
            .fleet
            .clone()
            .oneshot(
                Request::post("/api/workers/heartbeat")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"name": "phone-1", "url": "", "containers": []}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let init = routers
            .fleet
            .clone()
            .oneshot(
                Request::post("/api/workers/heartbeat")
                    .header(header::AUTHORIZATION, format!("Bearer {fleet_key}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "name": "legacy-phone",
                            "url": "",
                            "containers": [],
                            "system_info": {"device_type": "android", "os": "android"}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(init.status(), StatusCode::OK);
        let reply: Value =
            serde_json::from_slice(&to_bytes(init.into_body(), 65536).await.unwrap()).unwrap();
        let own_key = reply["worker_key"].as_str().unwrap().to_owned();
        let worker_id = reply["worker_id"].as_i64().unwrap();

        let move_req = json!({
            "name": "legacy-phone",
            "url": "",
            "new_client_id": "550e8400e29b41d4a716446655440000",
            "containers": [],
            "system_info": {"device_type": "android", "os": "android"}
        })
        .to_string();
        let moved = routers
            .fleet
            .clone()
            .oneshot(
                Request::post("/api/workers/heartbeat")
                    .header(header::AUTHORIZATION, format!("Bearer {own_key}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(move_req))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(moved.status(), StatusCode::OK);
        let moved_json: Value =
            serde_json::from_slice(&to_bytes(moved.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(moved_json["worker_id"], worker_id);
        assert_eq!(moved_json["client_id"], "550e8400e29b41d4a716446655440000");
        return;
    }

    #[cfg(unix)]
    {
        assert_eq!(listener.status().state, StatusState::Running);
        let addr = listener.bound_addr().expect("bound fleet TLS address");

        // 1. Dashboard routes are 404 on the 8443 fleet listener.
        let (status, _) = tls_post(
            addr,
            Method::GET,
            "/api/mode",
            Some(&format!("Bearer {admin_key}")),
            String::new(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // 2. Unauthenticated heartbeat on 8443 returns 401.
        let (status, _) = tls_post(
            addr,
            Method::POST,
            "/api/workers/heartbeat",
            None,
            json!({"name": "phone-1", "url": "", "containers": []}).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // 3. Initial Android heartbeat with SharedFleetKey succeeds and issues OwnKey.
        let (status, reply) = tls_post(
            addr,
            Method::POST,
            "/api/workers/heartbeat",
            Some(&format!("Bearer {fleet_key}")),
            json!({
                "name": "legacy-phone",
                "url": "",
                "containers": [],
                "system_info": {"device_type": "android", "os": "android"}
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "initial heartbeat reply: {reply}");
        let worker_id = reply["worker_id"].as_i64().unwrap();
        let own_key = reply["worker_key"].as_str().unwrap().to_owned();
        assert_eq!(reply["client_id"], "legacy-phone");
        assert_eq!(reply["earnings_account_ids"], true);

        // 4. The shared key moves no worker: the report counts, and the old id stays.
        let (status, kept) = tls_post(
            addr,
            Method::POST,
            "/api/workers/heartbeat",
            Some(&format!("Bearer {fleet_key}")),
            json!({
                "name": "legacy-phone",
                "url": "",
                "new_client_id": "550e8400e29b41d4a716446655440000",
                "containers": [],
                "system_info": {"device_type": "android", "os": "android"}
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "shared key reply: {kept}");
        assert_eq!(kept["client_id"], "legacy-phone");
        assert_eq!(worker_ids(&store), [(worker_id, "legacy-phone".to_owned())]);

        // 5. OwnKey performing new_client_id merge succeeds and preserves worker_id in SQLite.
        let merge_payload = json!({
            "name": "legacy-phone",
            "url": "",
            "new_client_id": "550e8400e29b41d4a716446655440000",
            "containers": [],
            "system_info": {"device_type": "android", "os": "android"}
        })
        .to_string();
        let (status, moved) = tls_post(
            addr,
            Method::POST,
            "/api/workers/heartbeat",
            Some(&format!("Bearer {own_key}")),
            merge_payload.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "move reply: {moved}");
        assert_eq!(moved["worker_id"], worker_id);
        assert_eq!(moved["client_id"], "550e8400e29b41d4a716446655440000");

        // 6. Lost-reply retry (same payload with OwnKey) is idempotent and succeeds.
        let (status, retry) = tls_post(
            addr,
            Method::POST,
            "/api/workers/heartbeat",
            Some(&format!("Bearer {own_key}")),
            merge_payload,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "lost-reply retry: {retry}");
        assert_eq!(retry["worker_id"], worker_id);
        assert_eq!(retry["client_id"], "550e8400e29b41d4a716446655440000");

        // 7. POST /api/workers/earnings-import over TLS 1.3 writes real rows visible on UI 8080!
        let reading_date = (chrono::Utc::now().date_naive() - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let (status, imp) = tls_post(
            addr,
            Method::POST,
            "/api/workers/earnings-import",
            Some(&format!("Bearer {own_key}")),
            json!({
                "client_id": "550e8400e29b41d4a716446655440000",
                "readings": [
                    {"slug": "honeygain", "date": reading_date, "balance": 7.25, "currency": "USD"}
                ]
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "import reply: {imp}");
        assert_eq!(imp["imported"], 1);

        let ui_resp = routers
            .ui
            .oneshot(
                Request::get("/api/earnings/summary")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ui_resp.status(), StatusCode::OK);
        let summary: Value =
            serde_json::from_slice(&to_bytes(ui_resp.into_body(), 16384).await.unwrap()).unwrap();
        assert_eq!(summary["has_readings"], true);
        assert_eq!(summary["total"], 7.25);

        listener.stop().await;
    }
}

async fn post_fleet_json(
    router: &axum::Router,
    path: &str,
    bearer: &str,
    body: Value,
) -> (StatusCode, Value) {
    let resp = router
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn desktop_client_id_move_persists_and_retries_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let fleet_key = ["lane", "c", "desk", "fleet", "key"].join("-");
    let admin_key = ["lane", "c", "desk", "admin", "key"].join("-");
    let signing_key = ["lane", "c", "desk", "sign", "key"].join("-");
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new(signing_key),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(admin_key)),
            fleet: Some(Secret::new(fleet_key.clone())),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    // 1. Enroll legacy Desktop worker with nonempty legacy client_id.
    let (status, init) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &fleet_key,
        json!({
            "name": "my-desktop",
            "client_id": "legacy-desk-host",
            "url": "",
            "containers": [],
            "system_info": {"device_type": "desktop", "os": "macos"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "init: {init}");
    let worker_id = init["worker_id"].as_i64().unwrap();
    let own_key = init["worker_key"].as_str().unwrap().to_owned();

    // 2. Desktop 3.0 upgrade sends nonempty legacy client_id + new_client_id with OwnKey.
    let target_cid = "660e8400e29b41d4a716446655440001";
    let move_body = json!({
        "name": "my-desktop",
        "client_id": "legacy-desk-host",
        "new_client_id": target_cid,
        "url": "",
        "containers": [],
        "system_info": {"device_type": "desktop", "os": "macos"}
    });
    let (status, moved) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &own_key,
        move_body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "desktop move: {moved}");
    assert_eq!(moved["worker_id"], worker_id);
    assert_eq!(
        moved["client_id"], target_cid,
        "desktop move must acknowledge new_client_id"
    );

    // Verify durable persistence in SQLite.
    let stored_cid: String = store.with_connection(|conn| {
        conn.query_row(
            "SELECT client_id FROM workers WHERE id = ?1",
            [worker_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        stored_cid, target_cid,
        "workers.client_id must be durably updated for Desktop move"
    );

    // 3. Lost-reply retry with the same legacy client_id + new_client_id is idempotent.
    let (status, retry) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &own_key,
        move_body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "desktop retry: {retry}");
    assert_eq!(retry["worker_id"], worker_id);
    assert_eq!(retry["client_id"], target_cid);

    // 4. Collision: when target client_id already exists, keep legacy id and acknowledge it.
    let (status, other_init) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &fleet_key,
        json!({
            "name": "second-desktop",
            "client_id": "legacy-desk-2",
            "url": "",
            "containers": [],
            "system_info": {"device_type": "desktop", "os": "windows"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let other_key = other_init["worker_key"].as_str().unwrap().to_owned();
    let (status, collided) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &other_key,
        json!({
            "name": "second-desktop",
            "client_id": "legacy-desk-2",
            "new_client_id": target_cid,
            "url": "",
            "containers": [],
            "system_info": {"device_type": "desktop", "os": "windows"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "collision: {collided}");
    assert_eq!(
        collided["client_id"], "legacy-desk-2",
        "colliding desktop move must keep and acknowledge legacy client_id"
    );
}

#[tokio::test]
async fn heartbeat_fleet_exits_lists_other_boxes_public_ipv4_and_excludes_phones() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let fleet_key = ["lane", "c", "exits", "fleet", "key"].join("-");
    let admin_key = ["lane", "c", "exits", "admin", "key"].join("-");
    let signing_key = ["lane", "c", "exits", "sign", "key"].join("-");
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new(signing_key),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(admin_key)),
            fleet: Some(Secret::new(fleet_key.clone())),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    // Box A reports a public IPv4 egress.
    let (status, a_rep) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &fleet_key,
        json!({
            "name": "box-a",
            "client_id": "box-a",
            "containers": [],
            "system_info": {"device_type": "docker", "egress_ip": "81.61.1.9"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "box-a: {a_rep}");
    let a_key = a_rep["worker_key"].as_str().unwrap().to_owned();
    assert_eq!(a_rep["fleet_exits"], json!(["81.61.1.9"]));

    // Box B reports an IPv6-mapped public IPv4 egress; should be unwrapped and sorted.
    let (status, b_rep) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &fleet_key,
        json!({
            "name": "box-b",
            "client_id": "box-b",
            "containers": [],
            "system_info": {"device_type": "docker", "egress_ip": "::ffff:82.62.2.10"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "box-b: {b_rep}");
    let b_id = b_rep["worker_id"].as_i64().unwrap();
    let b_key = b_rep["worker_key"].as_str().unwrap().to_owned();
    assert_eq!(b_rep["fleet_exits"], json!(["81.61.1.9", "82.62.2.10"]));

    // Android phone reports a carrier IP: omitted from fleet_exits, and phone reply omits key.
    let (status, phone_rep) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &fleet_key,
        json!({
            "name": "phone-1",
            "containers": [],
            "system_info": {"device_type": "android", "os": "android", "egress_ip": "83.63.3.11"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "phone: {phone_rep}");
    assert!(
        phone_rep.get("fleet_exits").is_none(),
        "phone heartbeat must omit fleet_exits"
    );

    // Box B transiently loses egress_ip (lookup failure): last-known exit stays in fleet_exits.
    let (status, b_miss) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &b_key,
        json!({
            "name": "box-b",
            "client_id": "box-b",
            "containers": [],
            "system_info": {"device_type": "docker", "egress_ip": "100.64.0.5"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        b_miss["fleet_exits"],
        json!(["81.61.1.9", "82.62.2.10"]),
        "transient lookup miss must retain box-b's last known public exit and exclude phone/CGNAT"
    );

    // Removing Box B prunes its exit on the next heartbeat.
    store.with_connection_mut(|conn| {
        conn.execute("DELETE FROM workers WHERE id = ?1", [b_id])
            .unwrap();
    });
    let (status, a_after) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &a_key,
        json!({
            "name": "box-a",
            "client_id": "box-a",
            "containers": [],
            "system_info": {"device_type": "docker", "egress_ip": "81.61.1.9"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        a_after["fleet_exits"],
        json!(["81.61.1.9"]),
        "removed box's exit must be pruned from fleet_exits"
    );
}

#[tokio::test]
async fn heartbeat_sanitizes_malformed_entries_and_import_trims_dates() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let fleet_key = ["lane", "c", "minor", "fleet", "key"].join("-");
    let admin_key = ["lane", "c", "minor", "admin", "key"].join("-");
    let signing_key = ["lane", "c", "minor", "sign", "key"].join("-");
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new(signing_key),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(admin_key)),
            fleet: Some(Secret::new(fleet_key.clone())),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    // 1. Heartbeat with a valid container + a null entry and a malformed app entry must
    //    succeed (200), retain valid entries, and mark containers_listed / apps_listed false.
    let (status, rep) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &fleet_key,
        json!({
            "name": "box-sanitize",
            "client_id": "box-sanitize",
            "containers": [{"slug": "honeygain", "status": "running"}, null, {"slug": "  "}],
            "apps": [{"slug": "grass", "running": true}, 42],
            "system_info": {"device_type": "docker", "containers_listed": true, "apps_listed": true}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "sanitized heartbeat: {rep}");
    let own_key = rep["worker_key"].as_str().unwrap().to_owned();
    let (containers_raw, apps_raw, sys_raw): (String, String, String) =
        store.with_connection(|conn| {
            conn.query_row(
                "SELECT containers, apps, system_info FROM workers WHERE client_id = 'box-sanitize'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        });
    let containers: Value = serde_json::from_str(&containers_raw).unwrap();
    let apps: Value = serde_json::from_str(&apps_raw).unwrap();
    let sys: Value = serde_json::from_str(&sys_raw).unwrap();
    assert_eq!(containers.as_array().unwrap().len(), 1);
    assert_eq!(containers[0]["slug"], "honeygain");
    assert_eq!(apps.as_array().unwrap().len(), 1);
    assert_eq!(apps[0]["slug"], "grass");
    assert_eq!(sys["containers_listed"], json!(false));
    assert_eq!(sys["apps_listed"], json!(false));

    // Confirm OwnKey before earnings import.
    let (status, _) = post_fleet_json(
        &routers.fleet,
        "/api/workers/heartbeat",
        &own_key,
        json!({"name": "box-sanitize", "client_id": "box-sanitize", "containers": []}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 2. Earnings import with leading/trailing whitespace around date must trim, validate, and store trimmed date.
    let yesterday = (chrono::Utc::now().date_naive() - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let (status, imp) = post_fleet_json(
        &routers.fleet,
        "/api/workers/earnings-import",
        &own_key,
        json!({
            "client_id": "box-sanitize",
            "readings": [
                {"slug": "honeygain", "date": format!("  {yesterday}  "), "balance": 3.5, "currency": "USD"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "trimmed date import: {imp}");
    assert_eq!(imp["imported"], 1);
    let stored_date: String = store.with_connection(|conn| {
        conn.query_row(
            "SELECT date FROM earnings WHERE source = 'box-sanitize' AND platform = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(stored_date, yesterday);

    // Future date (even with spaces) is still rejected with 422.
    let tomorrow = (chrono::Utc::now().date_naive() + chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let (status, _) = post_fleet_json(
        &routers.fleet,
        "/api/workers/earnings-import",
        &own_key,
        json!({
            "client_id": "box-sanitize",
            "readings": [
                {"slug": "honeygain", "date": format!(" {tomorrow} "), "balance": 1.0, "currency": "USD"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

fn worker_ids(store: &ServerStore) -> Vec<(i64, String)> {
    store.with_connection(|conn| {
        conn.prepare("SELECT id, client_id FROM workers ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

const FLEET_KEY: &str = "fleet-key-for-moves";
const OLD_PHONE: &str = "Google Pixel 7 (a1b2c3d4)";
const INSTALL_ID: &str = "770e8400e29b41d4a716446655440002";

fn fleet_server() -> (tempfile::TempDir, Arc<ServerStore>, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("sign-key-for-moves"),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new("admin-key-for-moves")),
            fleet: Some(Secret::new(FLEET_KEY)),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    (dir, store, routers.fleet)
}

async fn beat(router: &axum::Router, bearer: &str, body: Value) -> (StatusCode, Value) {
    post_fleet_json(router, "/api/workers/heartbeat", bearer, body).await
}

fn phone_report() -> Value {
    json!({
        "name": OLD_PHONE,
        "containers": [],
        "system_info": {"device_type": "android", "os": "Android"}
    })
}

fn moving(mut report: Value) -> Value {
    report["new_client_id"] = json!(INSTALL_ID);
    report
}

#[tokio::test]
async fn a_removed_phone_comes_back_under_its_install_id() {
    let (_dir, store, fleet) = fleet_server();
    let (status, first) = beat(&fleet, FLEET_KEY, phone_report()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let key = first["worker_key"].as_str().unwrap().to_owned();
    assert_eq!(beat(&fleet, &key, phone_report()).await.0, StatusCode::OK);
    store
        .delete_worker_tx(first["worker_id"].as_i64().unwrap())
        .unwrap();

    // Its own key went with the row, so it signs in with the shared key again.
    let (status, _) = beat(&fleet, &key, moving(phone_report())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, back) = beat(&fleet, FLEET_KEY, moving(phone_report())).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["client_id"], INSTALL_ID);
    let row = back["worker_id"].as_i64().unwrap();
    assert_eq!(worker_ids(&store), [(row, INSTALL_ID.to_owned())]);

    // A lost reply, and then the new key: one worker all the time.
    let (status, again) = beat(&fleet, FLEET_KEY, moving(phone_report())).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["worker_key"], back["worker_key"]);
    let key = back["worker_key"].as_str().unwrap();
    let (status, settled) = beat(&fleet, key, moving(phone_report())).await;
    assert_eq!(status, StatusCode::OK, "{settled}");
    assert_eq!(settled["client_id"], INSTALL_ID);
    assert_eq!(worker_ids(&store), [(row, INSTALL_ID.to_owned())]);

    // From here on the shared key does not speak for it.
    let (status, _) = beat(&fleet, FLEET_KEY, moving(phone_report())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_shared_key_moves_no_worker() {
    let desktop = json!({
        "name": "desk",
        "client_id": "legacy-desk",
        "containers": [],
        "system_info": {"device_type": "desktop", "os": "macos"}
    });
    let server = json!({"name": "nas", "containers": [], "system_info": {"os": "Linux"}});
    for (report, old) in [
        (phone_report(), OLD_PHONE),
        (desktop, "legacy-desk"),
        (server, "nas"),
    ] {
        let (_dir, store, fleet) = fleet_server();
        let (status, first) = beat(&fleet, FLEET_KEY, report.clone()).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        let (status, kept) = beat(&fleet, FLEET_KEY, moving(report)).await;
        assert_eq!(status, StatusCode::OK, "{old}: {kept}");
        assert_eq!(kept["client_id"], old);
        assert_eq!(kept["worker_key"], first["worker_key"]);
        let row = first["worker_id"].as_i64().unwrap();
        assert_eq!(worker_ids(&store), [(row, old.to_owned())]);
    }
}

#[tokio::test]
async fn after_the_move_a_phone_reports_under_its_install_id_with_a_new_name() {
    let (_dir, store, fleet) = fleet_server();
    let (_, first) = beat(&fleet, FLEET_KEY, phone_report()).await;
    let key = first["worker_key"].as_str().unwrap();
    let (status, moved) = beat(&fleet, key, moving(phone_report())).await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["client_id"], INSTALL_ID);

    let mut report = phone_report();
    report["client_id"] = json!(INSTALL_ID);
    report["name"] = json!("Google Pixel 7 (770e8400)");
    let (status, next) = beat(&fleet, key, report).await;
    assert_eq!(status, StatusCode::OK, "{next}");
    assert_eq!(next["worker_id"], first["worker_id"]);
    let row = first["worker_id"].as_i64().unwrap();
    assert_eq!(worker_ids(&store), [(row, INSTALL_ID.to_owned())]);
    let name: String = store.with_connection(|conn| {
        conn.query_row("SELECT name FROM workers", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(name, "Google Pixel 7 (770e8400)");
}

/// The worker's own key, and still a report that cannot move it: it goes on under its old id.
#[tokio::test]
async fn a_move_that_cannot_happen_leaves_the_worker_as_it_was() {
    let with_id = |mut report: Value, field: &str, id: &str| {
        report[field] = json!(id);
        report
    };
    let bad_shape = |id: &str| with_id(phone_report(), "new_client_id", id);
    let server = json!({"name": "nas", "containers": [], "system_info": {"os": "Linux"}});
    let named_server = with_id(server.clone(), "client_id", "nas");
    let named_phone = with_id(phone_report(), "client_id", "phone-1");
    for (report, asking, old) in [
        (phone_report(), bad_shape("short"), OLD_PHONE),
        (phone_report(), bad_shape(&"A".repeat(32)), OLD_PHONE),
        (phone_report(), bad_shape(&"g".repeat(32)), OLD_PHONE),
        (
            phone_report(),
            bad_shape(&format!("{}-", "0".repeat(31))),
            OLD_PHONE,
        ),
        // Only a phone without an id, or a desktop, moves.
        (server.clone(), moving(server), "nas"),
        (named_server.clone(), moving(named_server), "nas"),
        (named_phone.clone(), moving(named_phone), "phone-1"),
    ] {
        let (_dir, store, fleet) = fleet_server();
        let (status, first) = beat(&fleet, FLEET_KEY, report).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        let key = first["worker_key"].as_str().unwrap();
        let (status, kept) = beat(&fleet, key, asking.clone()).await;
        assert_eq!(status, StatusCode::OK, "{asking}: {kept}");
        assert_eq!(kept["client_id"], old, "{asking}");
        let row = first["worker_id"].as_i64().unwrap();
        assert_eq!(worker_ids(&store), [(row, old.to_owned())], "{asking}");
    }

    // The id belongs to another phone.
    let (_dir, store, fleet) = fleet_server();
    let (_, first) = beat(&fleet, FLEET_KEY, phone_report()).await;
    let other = with_id(phone_report(), "client_id", INSTALL_ID);
    let (status, taken) = beat(&fleet, FLEET_KEY, other).await;
    assert_eq!(status, StatusCode::OK, "{taken}");
    let key = first["worker_key"].as_str().unwrap();
    let (status, kept) = beat(&fleet, key, moving(phone_report())).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["client_id"], OLD_PHONE);
    assert_eq!(
        worker_ids(&store),
        [
            (first["worker_id"].as_i64().unwrap(), OLD_PHONE.to_owned()),
            (taken["worker_id"].as_i64().unwrap(), INSTALL_ID.to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_removed_desktop_pairs_again_with_a_token_under_its_new_id() {
    let (_dir, store, fleet) = fleet_server();
    // A token takes only an id of this shape.
    let old_id = "880e8400e29b41d4a716446655440003";
    let report = moving(json!({
        "name": "desk",
        "client_id": old_id,
        "containers": [],
        "system_info": {"device_type": "desktop", "os": "macos"}
    }));
    let tokens = ["cpe_move_one", "cpe_move_two"];
    for token in tokens {
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO enrollment_tokens (name, token_hash, upgrade_mode, expires_at) \
                 VALUES (?1, ?2, 'announce', datetime('now', '+1 hour'))",
                [token, &cashpilot_enrollment_api::command::token_hash(token)],
            )
            .unwrap();
        });
    }
    let bound = |token: &str| -> Option<String> {
        store.with_connection(|conn| {
            conn.query_row(
                "SELECT client_id FROM enrollment_tokens WHERE name = ?1",
                [token],
                |r| r.get(0),
            )
            .unwrap()
        })
    };

    // While its old worker is there, a token neither moves it nor is used up.
    let old = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id) VALUES ('desk', '', ?1)",
            [old_id],
        )
        .unwrap();
        conn.last_insert_rowid()
    });
    let (status, _) = beat(&fleet, tokens[0], report.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(worker_ids(&store), [(old, old_id.to_owned())]);
    assert_eq!(bound(tokens[0]), None);

    store.delete_worker_tx(old).unwrap();
    let (status, back) = beat(&fleet, tokens[0], report.clone()).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["client_id"], INSTALL_ID);
    let row = back["worker_id"].as_i64().unwrap();
    assert_eq!(worker_ids(&store), [(row, INSTALL_ID.to_owned())]);
    assert_eq!(bound(tokens[0]).as_deref(), Some(INSTALL_ID));

    // A lost reply gets the same key. Another token gets none.
    let (status, again) = beat(&fleet, tokens[0], report.clone()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["worker_key"], back["worker_key"]);
    let (status, _) = beat(&fleet, tokens[1], report.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Its own key then goes on under the new id.
    let key = back["worker_key"].as_str().unwrap();
    let (status, settled) = beat(&fleet, key, report).await;
    assert_eq!(status, StatusCode::OK, "{settled}");
    assert_eq!(settled["client_id"], INSTALL_ID);
    assert_eq!(worker_ids(&store), [(row, INSTALL_ID.to_owned())]);
}

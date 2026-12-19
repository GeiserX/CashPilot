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
        scheduler_running: false,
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

        // 4. SharedFleetKey MUST be refused (403) when attempting a new_client_id merge.
        let (status, _) = tls_post(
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
        assert_eq!(status, StatusCode::FORBIDDEN);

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
        let (status, imp) = tls_post(
            addr,
            Method::POST,
            "/api/workers/earnings-import",
            Some(&format!("Bearer {own_key}")),
            json!({
                "client_id": "550e8400e29b41d4a716446655440000",
                "readings": [
                    {"slug": "honeygain", "date": "2026-12-18", "balance": 7.25, "currency": "USD"}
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

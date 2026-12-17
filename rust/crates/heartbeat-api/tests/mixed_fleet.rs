use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
};

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_fleet::worker::{Account, Registry};
#[cfg(unix)]
use cashpilot_fleet_tls::{cert::verify_pinned_chain, listener::FleetListener, parse_endpoint_id};
use cashpilot_heartbeat_api::{ActivityMode, AuthKeyKind, Caller, Receipt, routes_v4};
#[cfg(unix)]
#[allow(deprecated)]
use rustls::crypto::ring::default_provider;
#[cfg(unix)]
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    version::TLS13,
};
use serde_json::{Value, json};
#[cfg(unix)]
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
#[cfg(unix)]
use tokio_rustls::TlsConnector;
use tower::ServiceExt;

fn empty_account() -> Account {
    Account {
        measured_usd: BTreeMap::new(),
        shared: BTreeSet::new(),
    }
}

async fn post_v4_with_key(
    app: &axum::Router,
    caller_id: &str,
    key_kind: AuthKeyKind,
    body: Value,
) -> (StatusCode, Option<Receipt>, Value) {
    let req = Request::post("/api/workers/heartbeat")
        .header(header::CONTENT_TYPE, "application/json")
        .extension(Caller {
            client_id: caller_id.into(),
            activity: ActivityMode::Disabled,
            key_kind,
        })
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let receipt = resp.extensions().get::<Receipt>().cloned();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, receipt, json)
}

async fn post_v4(
    app: &axum::Router,
    caller_id: &str,
    body: Value,
) -> (StatusCode, Option<Receipt>, Value) {
    post_v4_with_key(app, caller_id, AuthKeyKind::OwnKey, body).await
}

#[tokio::test]
async fn matrix_row_17_and_32_protocol_skew_and_new_client_id_merges() {
    let app = routes_v4(Registry::new(10), empty_account());

    // 1. 3.7 worker (no top-level protocol) -> 200, no false skew warning.
    let (status, receipt, body) = post_v4(
        &app,
        "worker-37",
        json!({"name": "worker-37", "system_info": {"version": "3.7.0", "device_type": "docker"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!receipt.unwrap().version_skew);
    assert_eq!(body["protocol"], 1);

    // 2. Future protocol integer -> 200 (never refuses), version_skew = true.
    let (status, receipt, body) = post_v4(
        &app,
        "worker-future",
        json!({"name": "worker-future", "protocol": 99}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(receipt.unwrap().version_skew);
    assert_eq!(body["protocol"], 1);

    // 3. Android phone merge (client_id == "", old id in name, device_type == "android").
    let phone_old = "Pixel 8 (12345678)";
    let phone_uuid = "11111111111111111111111111111111";
    let (s1, _, b1) = post_v4(
        &app,
        phone_old,
        json!({"name": phone_old, "system_info": {"device_type": "android"}}),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    let phone_wid = b1["worker_id"].as_u64().unwrap();

    let (s2, _, b2) = post_v4(
        &app,
        phone_old,
        json!({"name": phone_old, "new_client_id": phone_uuid, "system_info": {"device_type": "android"}}),
    )
    .await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["worker_id"], phone_wid);
    assert_eq!(b2["client_id"], phone_uuid);

    // Lost-reply retry for Android phone (caller authenticated as moved new_client_id) -> idempotent.
    let (s3, _, b3) = post_v4(
        &app,
        phone_uuid,
        json!({"name": phone_old, "new_client_id": phone_uuid, "system_info": {"device_type": "android"}}),
    )
    .await;
    assert_eq!(s3, StatusCode::OK);
    assert_eq!(b3["worker_id"], phone_wid);
    assert_eq!(b3["client_id"], phone_uuid);

    // 4. Desktop 3.0 merge (matrix row 32): exact desktop match + lost-reply retry.
    let desk_old = "sergio-macbook.local";
    let desk_uuid = "22222222222222222222222222222222";
    let (s1, _, b1) = post_v4(
        &app,
        desk_old,
        json!({"name": desk_old, "client_id": desk_old, "system_info": {"device_type": "desktop"}}),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    let desk_wid = b1["worker_id"].as_u64().unwrap();

    let merge_payload = json!({
        "name": desk_old,
        "client_id": desk_old,
        "new_client_id": desk_uuid,
        "protocol": 1,
        "system_info": {"device_type": "desktop"}
    });
    let (s2, _, b2) = post_v4(&app, desk_old, merge_payload.clone()).await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["worker_id"], desk_wid);
    assert_eq!(b2["client_id"], desk_uuid);
    assert!(b2.get("warning").is_none());

    // Lost-reply retry (caller authenticated as moved new_client_id) -> idempotent, same worker_id.
    let (s3, _, b3) = post_v4(&app, desk_uuid, merge_payload).await;
    assert_eq!(s3, StatusCode::OK);
    assert_eq!(b3["worker_id"], desk_wid);
    assert_eq!(b3["client_id"], desk_uuid);

    // 5. Desktop 3.0 zero-match merge -> fresh row allocated directly under the uuid.
    let fresh_uuid = "33333333333333333333333333333333";
    let (sf, _, bf) = post_v4(
        &app,
        "never-seen.local",
        json!({
            "name": "never-seen.local",
            "client_id": "never-seen.local",
            "new_client_id": fresh_uuid,
            "system_info": {"device_type": "desktop"}
        }),
    )
    .await;
    assert_eq!(sf, StatusCode::OK);
    assert_eq!(bf["client_id"], fresh_uuid);

    // 6. Desktop 3.0 type-mismatch merge against existing docker row -> refused with warning.
    let mismatch_uuid = "44444444444444444444444444444444";
    let (sm, _, bm) = post_v4(
        &app,
        "worker-37",
        json!({
            "name": "worker-37",
            "client_id": "worker-37",
            "new_client_id": mismatch_uuid,
            "system_info": {"device_type": "desktop"}
        }),
    )
    .await;
    assert_eq!(sm, StatusCode::OK);
    assert_eq!(bm["client_id"], "worker-37");
    assert!(bm["warning"].as_str().unwrap().contains("refused"));
}

#[cfg(unix)]
#[derive(Debug)]
struct PinVerifier([u8; 32]);

#[cfg(unix)]
impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let mut chain = vec![end_entity.as_ref().to_vec()];
        chain.extend(intermediates.iter().map(|c| c.as_ref().to_vec()));
        verify_pinned_chain(&chain, |k| k == &self.0)
            .map(|_| ServerCertVerified::assertion())
            .map_err(|e| rustls::Error::General(e.0))
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 forbidden".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        #[allow(deprecated)]
        let algs = default_provider().signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, &algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        #[allow(deprecated)]
        let algs = default_provider().signature_verification_algorithms;
        algs.supported_schemes()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn matrix_row_17_pinned_tls13_heartbeat_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let app = routes_v4(Registry::new(1), empty_account()).layer(axum::Extension(Caller {
        client_id: "pinned-phone".into(),
        activity: ActivityMode::Disabled,
        key_kind: AuthKeyKind::OwnKey,
    }));

    let mut listener = FleetListener::start(
        dir.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        Some(8080),
        app,
    )
    .await;
    let eid = listener.status().endpoint_id.unwrap();
    let pin = parse_endpoint_id(&eid).unwrap();
    let addr = listener.bound_addr().unwrap();

    #[allow(deprecated)]
    let provider = Arc::new(default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinVerifier(pin)))
        .with_no_client_auth();
    let stream = TcpStream::connect(addr).await.unwrap();
    let mut tls = TlsConnector::from(Arc::new(cfg))
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap();

    let payload = r#"{"name":"pinned-phone","protocol":1}"#;
    let req = format!(
        "POST /api/workers/heartbeat HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    tls.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    tls.read_to_end(&mut resp).await.unwrap();
    let text = String::from_utf8_lossy(&resp);
    assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
    assert!(text.contains(r#""protocol":1"#), "{text}");

    listener.stop().await;
}

#[tokio::test]
async fn merge_auth_blocks_takeover_by_new_client_id_and_refused_merge_creates_no_second_row() {
    let app = routes_v4(Registry::new(1), empty_account());

    // 1. Victim phone "Pixel 7 (a1b2c3d4)" registers first (worker_id = 1).
    let (status, _, victim_body) = post_v4(
        &app,
        "Pixel 7 (a1b2c3d4)",
        json!({
            "name": "Pixel 7 (a1b2c3d4)",
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(victim_body["worker_id"], 1);
    // Finding 10: phones do not receive desktop_commands feature in receive_v4.
    assert_eq!(victim_body["features"], json!([]));

    // 2. Reviewer probe (Finding 1): attacker authenticated only as attacker_uuid
    // tries to take over victim's row while "Pixel 7 (a1b2c3d4)" still exists.
    let attacker_uuid = "abcdef0123456789abcdef0123456789";
    let (status, _, _) = post_v4(
        &app,
        attacker_uuid,
        json!({
            "name": "Pixel 7 (a1b2c3d4)",
            "new_client_id": attacker_uuid,
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "caller authenticated only as new_client_id must not take over an existing row"
    );

    // Victim's row must be completely untouched (still worker_id 1 under its old id).
    let (status, _, victim_after) = post_v4(
        &app,
        "Pixel 7 (a1b2c3d4)",
        json!({
            "name": "Pixel 7 (a1b2c3d4)",
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(victim_after["worker_id"], 1);

    // 3. Finding 2: when old row is gone and target new_client_id exists with a different
    // device_type, the refused merge must NOT create a second worker under old_id.
    let desktop_uuid = "11223344556677889900aabbccddeeff";
    let (status, _, desk_body) = post_v4(
        &app,
        desktop_uuid,
        json!({
            "name": "Desktop",
            "client_id": desktop_uuid,
            "system_info": {"device_type": "desktop"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(desk_body["worker_id"], 2);

    // Mateo probe (b): unknown caller "evil" tries to take over already-moved Desktop row V.
    let (status, _, _) = post_v4(
        &app,
        "evil",
        json!({
            "name": "evil",
            "client_id": "evil",
            "new_client_id": desktop_uuid,
            "system_info": {"device_type": "desktop"}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "mateo probe (b): unknown caller must not take over an already-moved Desktop row"
    );

    // Mateo probe (c): unknown caller with Android body (no client_id) tries to take over moved Android row.
    let phone_v = "55555555555555555555555555555555";
    let (status, _, _) = post_v4(
        &app,
        phone_v,
        json!({
            "name": "Victim Phone",
            "client_id": phone_v,
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = post_v4(
        &app,
        "evil-android",
        json!({
            "name": "evil-android",
            "new_client_id": phone_v,
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "mateo probe (c): unknown caller must not take over an already-moved Android row"
    );

    // Shared fleet key must NEVER be allowed to merge a row.
    let (status, _, _) = post_v4_with_key(
        &app,
        "Pixel 7 (a1b2c3d4)",
        AuthKeyKind::SharedFleetKey,
        json!({
            "name": "Pixel 7 (a1b2c3d4)",
            "new_client_id": "66666666666666666666666666666666",
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "shared fleet key must never authorize a new_client_id merge"
    );

    // Caller authenticated as desktop_uuid (lost-reply branch) sending mismatched Android body -> 409, no second row.
    let (status, _, _) = post_v4(
        &app,
        desktop_uuid,
        json!({
            "name": "Ghost Phone",
            "new_client_id": desktop_uuid,
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "refused merge when old row is absent must fail instead of allocating a second row"
    );

    // Registry collision test (kills M1a): both old and new already exist -> merge refused with warning.
    let (status, _, col_body) = post_v4(
        &app,
        "Pixel 7 (a1b2c3d4)",
        json!({
            "name": "Pixel 7 (a1b2c3d4)",
            "new_client_id": phone_v,
            "system_info": {"os": "Android"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(col_body["worker_id"], 1);
    assert_eq!(col_body["client_id"], "Pixel 7 (a1b2c3d4)");
    assert!(
        col_body["warning"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );

    // Confirm no worker was allocated for any refused merge (next fresh worker gets id 4).
    let (status, _, next_body) = post_v4(&app, "fresh-box", json!({"name": "fresh-box"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(next_body["worker_id"], 4);
}

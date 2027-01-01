#[cfg(unix)]
use std::sync::Arc;
use std::{
    fs,
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
    routing::post,
};
use cashpilot_fleet_tls::{
    IDENTITY_KEY_FILE, StatusState, TLS_CHAIN_FILE, TLS_KEY_FILE,
    cert::verify_pinned_chain,
    identity::{IdentityError, load_identity},
    listener::{FleetListener, handle_fleet_request},
    parse_endpoint_id, short_id,
};
#[cfg(unix)]
#[allow(deprecated)]
use rustls::crypto::ring::default_provider;
#[cfg(unix)]
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{ServerName, UnixTime},
    version::TLS13,
};
use rustls_pki_types::{CertificateDer, pem::PemObject};
use serde_json::json;
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio_rustls::TlsConnector;

fn py3x_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/py3x")
}

fn wrap_pkcs8_pem(der: &[u8]) -> Vec<u8> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let label = ["PRIVATE", "KEY"].join(" ");
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out.into_bytes()
}

const ED25519_PKCS8_V1_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// Derive the exact same synthetic Ed25519 identity key PEM as the 3.x fixture
/// (RFC 8410 PKCS#8 v1, seed = SHA-256(label)).
fn derive_py3x_identity_pem(label: &str) -> Vec<u8> {
    let seed = ring::digest::digest(&ring::digest::SHA256, label.as_bytes());
    let mut der = [0u8; 48];
    der[..16].copy_from_slice(&ED25519_PKCS8_V1_PREFIX);
    der[16..].copy_from_slice(seed.as_ref());
    wrap_pkcs8_pem(&der)
}

/// Derive the exact same synthetic P-256 leaf key PEM as the 3.x fixture
/// (RFC 5958 PKCS#8 v1 wrapping SEC1 ECPrivateKey with curve OID + uncompressed public key).
fn derive_py3x_leaf_pem(label: &str, leaf_pub_uncompressed: &[u8]) -> Vec<u8> {
    const P256_PKCS8_PREFIX: [u8; 36] = [
        0x30, 0x81, 0x87, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d,
        0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x6d, 0x30,
        0x6b, 0x02, 0x01, 0x01, 0x04, 0x20,
    ];
    const P256_PKCS8_MID: [u8; 5] = [0xa1, 0x44, 0x03, 0x42, 0x00];
    // For the fixed label `cashpilot-fleet-fixture-leaf-v1`, SHA-256(label) < SECP256R1_ORDER - 1,
    // so `(int(hash) % (n - 1)) + 1` is big-endian `hash + 1`.
    let hash = ring::digest::digest(&ring::digest::SHA256, label.as_bytes());
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(hash.as_ref());
    for byte in scalar.iter_mut().rev() {
        let (next, carry) = byte.overflowing_add(1);
        *byte = next;
        if !carry {
            break;
        }
    }
    assert_eq!(leaf_pub_uncompressed.len(), 65);
    let mut der = Vec::with_capacity(138);
    der.extend_from_slice(&P256_PKCS8_PREFIX);
    der.extend_from_slice(&scalar);
    der.extend_from_slice(&P256_PKCS8_MID);
    der.extend_from_slice(leaf_pub_uncompressed);
    wrap_pkcs8_pem(&der)
}

#[test]
fn reads_real_python_3x_identity_and_chain_byte_compatibly() {
    use x509_parser::prelude::{FromDer, X509Certificate};

    let fixture = py3x_fixture_dir();
    let expected_eid = fs::read_to_string(fixture.join("endpoint_id.txt"))
        .expect("fixture endpoint_id.txt")
        .trim()
        .to_owned();
    let sums: std::collections::BTreeMap<String, String> =
        fs::read_to_string(fixture.join("sha256sums.txt"))
            .expect("fixture sha256sums.txt")
            .lines()
            .filter_map(|line| {
                let (digest, name) = line.split_once("  ")?;
                Some((name.to_owned(), digest.to_owned()))
            })
            .collect();
    let id_label = "cashpilot-fleet-fixture-identity-v1";
    let leaf_label = "cashpilot-fleet-fixture-leaf-v1";

    // Extract the public 65-byte P-256 point from the committed public `.tls_chain.pem`.
    let original_chain = fs::read(fixture.join(TLS_CHAIN_FILE)).unwrap();
    let chain_certs: Vec<Vec<u8>> = CertificateDer::pem_slice_iter(&original_chain)
        .map(|c| c.unwrap().as_ref().to_vec())
        .collect();
    let (_, leaf_x509) = X509Certificate::from_der(&chain_certs[0]).unwrap();
    let leaf_pub = leaf_x509.public_key().subject_public_key.data.as_ref();

    // Derive both synthetic private keys at runtime and assert byte-for-byte SHA-256 parity
    // with the PEMs Python 3.x `cryptography` wrote (no private keys committed in git).
    let id_pem = derive_py3x_identity_pem(id_label);
    let leaf_pem = derive_py3x_leaf_pem(leaf_label, leaf_pub);
    assert_eq!(
        hex::encode(ring::digest::digest(&ring::digest::SHA256, &id_pem)),
        sums["identity_pem"],
        "derived Ed25519 PEM must match Python 3.x byte-for-byte"
    );
    assert_eq!(
        hex::encode(ring::digest::digest(&ring::digest::SHA256, &leaf_pem)),
        sums["leaf_pem"],
        "derived P-256 PEM must match Python 3.x byte-for-byte"
    );

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(IDENTITY_KEY_FILE), &id_pem).unwrap();
    fs::write(tmp.path().join(TLS_KEY_FILE), &leaf_pem).unwrap();
    fs::write(tmp.path().join(TLS_CHAIN_FILE), &original_chain).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            tmp.path().join(IDENTITY_KEY_FILE),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        fs::set_permissions(
            tmp.path().join(TLS_KEY_FILE),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let ident = load_identity(tmp.path()).expect("load 3.x identity");
        assert_eq!(ident.endpoint_id(), expected_eid);
        assert_eq!(short_id(&ident.endpoint_id()).len(), 10);
    }
    #[cfg(not(unix))]
    {
        let err = load_identity(tmp.path()).unwrap_err();
        assert!(
            matches!(err, IdentityError::LooseKey { .. }),
            "non-Unix must refuse existing identity without private ACL enforcement: {err:?}"
        );
        assert_eq!(short_id(&expected_eid).len(), 10);
    }

    // Existing valid 3.x leaf & chain must be kept untouched.
    assert_eq!(
        fs::read(tmp.path().join(TLS_CHAIN_FILE)).unwrap(),
        original_chain
    );

    // Pin verification succeeds for the 3.x chain and rejects a wrong pin.
    let raw_pin = parse_endpoint_id(&expected_eid).unwrap();
    let certs: Vec<Vec<u8>> = CertificateDer::pem_file_iter(tmp.path().join(TLS_CHAIN_FILE))
        .unwrap()
        .map(|c| c.unwrap().as_ref().to_vec())
        .collect();
    assert_eq!(
        verify_pinned_chain(&certs, |k| k == &raw_pin).unwrap(),
        expected_eid
    );
    let mut wrong_pin = raw_pin;
    wrong_pin[0] ^= 0xff;
    assert!(verify_pinned_chain(&certs, |k| k == &wrong_pin).is_err());
}

#[cfg(unix)]
#[test]
fn identity_created_once_persists_and_broken_key_is_never_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let first = load_identity(tmp.path()).unwrap();
    let second = load_identity(tmp.path()).unwrap();
    assert_eq!(first.endpoint_id(), second.endpoint_id());

    // Corrupting .identity_key must return BrokenKey and leave the file intact.
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_path = bad_dir.path().join(IDENTITY_KEY_FILE);
    fs::write(&bad_path, b"not a pem key\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bad_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let err = load_identity(bad_dir.path()).unwrap_err();
    assert!(matches!(err, IdentityError::BrokenKey { .. }));
    assert_eq!(fs::read(&bad_path).unwrap(), b"not a pem key\n");
}

#[cfg(not(unix))]
#[tokio::test]
async fn non_unix_refuses_before_minting_and_keeps_listener_nonfatal() {
    let tmp = tempfile::tempdir().unwrap();
    let err = load_identity(tmp.path()).unwrap_err();
    assert!(
        matches!(err, IdentityError::LooseKey { .. }),
        "expected LooseKey on non-Unix, got {err:?}"
    );
    assert!(!tmp.path().join(IDENTITY_KEY_FILE).exists());
    assert!(!tmp.path().join(TLS_KEY_FILE).exists());
    assert!(!tmp.path().join(TLS_CHAIN_FILE).exists());

    // FleetListener::start records LooseKey without taking down the dashboard.
    let listener = FleetListener::start(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        Some(8080),
        Router::new(),
    )
    .await;
    assert_eq!(listener.status().state, StatusState::LooseKey);
    assert!(listener.bound_addr().is_none());
    assert!(!tmp.path().join(IDENTITY_KEY_FILE).exists());
}

#[cfg(unix)]
#[derive(Debug)]
struct PinnedVerifier {
    expected_pin: [u8; 32],
}

#[cfg(unix)]
impl ServerCertVerifier for PinnedVerifier {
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
        verify_pinned_chain(&chain, |k| k == &self.expected_pin)
            .map(|_| ServerCertVerified::assertion())
            .map_err(|e| rustls::Error::General(e.0))
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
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

#[tokio::test]
async fn listener_off_conflict_and_route_filter_work_on_all_platforms() {
    let tmp = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route(
            "/api/workers/heartbeat",
            post(|| async { Json(json!({"status": "ok"})) }),
        )
        .route(
            "/api/workers/earnings-import",
            post(|| async { Json(json!({"imported": 1})) }),
        );

    // Off mode does not bind.
    let off = FleetListener::start(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        None,
        Some(8080),
        app.clone(),
    )
    .await;
    assert_eq!(off.status().state, StatusState::Off);

    // Port conflict with dashboard does not panic or take down dashboard.
    let conflict = FleetListener::start(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(8080),
        Some(8080),
        app.clone(),
    )
    .await;
    assert_eq!(conflict.status().state, StatusState::ListenerFailed);

    // Route filter unit checks: raw percent-encoded path and GET are rejected with 404; closed returns 503.
    let open = AtomicBool::new(false);
    let encoded = handle_fleet_request(
        app.clone(),
        &open,
        Request::builder()
            .method(Method::POST)
            .uri("/api/workers/%68eartbeat")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(encoded.status(), StatusCode::NOT_FOUND);

    let get_hb = handle_fleet_request(
        app.clone(),
        &open,
        Request::builder()
            .method(Method::GET)
            .uri("/api/workers/heartbeat")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(get_hb.status(), StatusCode::NOT_FOUND);

    let closed = AtomicBool::new(true);
    let closed_resp = handle_fleet_request(
        app,
        &closed,
        Request::builder()
            .method(Method::POST)
            .uri("/api/workers/heartbeat")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(closed_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = to_bytes(closed_resp.into_body(), 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("The fleet port is closed"));
}

#[cfg(unix)]
#[tokio::test]
async fn listener_speaks_tls13_verifies_pin_and_filters_routes() {
    let tmp = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route(
            "/api/workers/heartbeat",
            post(|| async { Json(json!({"status": "ok"})) }),
        )
        .route(
            "/api/workers/earnings-import",
            post(|| async { Json(json!({"imported": 1})) }),
        );

    // Real TLS 1.3 listener on ephemeral port.
    let mut listener = FleetListener::start(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        Some(8080),
        app.clone(),
    )
    .await;
    let status = listener.status();
    assert_eq!(status.state, StatusState::Running);
    let eid = status.endpoint_id.clone().unwrap();
    let pin = parse_endpoint_id(&eid).unwrap();
    let addr = listener.bound_addr().unwrap();

    // Connect with pinned TLS 1.3 verifier.
    #[allow(deprecated)]
    let provider = Arc::new(default_provider());
    let client_cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier { expected_pin: pin }))
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));
    let stream = TcpStream::connect(addr).await.unwrap();
    let mut tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap();
    tls.write_all(b"POST /api/workers/heartbeat HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut resp = Vec::new();
    tls.read_to_end(&mut resp).await.unwrap();
    let text = String::from_utf8_lossy(&resp);
    assert!(
        text.starts_with("HTTP/1.1 200 OK"),
        "unexpected response: {text}"
    );
    assert!(
        text.contains(r#"{"status":"ok"}"#),
        "unexpected body: {text}"
    );

    listener.stop().await;
    assert_eq!(
        listener.status().state,
        StatusState::Off,
        "intentional stop must report Off, not ListenerFailed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn dropping_listener_without_stop_releases_port_and_closes_existing_connection() {
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let app = Router::new().route(
        "/api/workers/heartbeat",
        post(|| async { Json(json!({"status": "ok"})) }),
    );
    let listener = FleetListener::start(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        Some(8080),
        app,
    )
    .await;
    let status = listener.status();
    assert_eq!(status.state, StatusState::Running);
    let pin = parse_endpoint_id(&status.endpoint_id.unwrap()).unwrap();
    let addr = listener.bound_addr().unwrap();

    #[allow(deprecated)]
    let provider = Arc::new(default_provider());
    let client_cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier { expected_pin: pin }))
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));
    let stream = TcpStream::connect(addr).await.unwrap();
    let mut tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap();

    // First request on keep-alive connection succeeds.
    tls.write_all(
        b"POST /api/workers/heartbeat HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
    )
    .await
    .unwrap();
    let first_text = tokio::time::timeout(Duration::from_secs(2), read_http_response(&mut tls))
        .await
        .expect("first response timeout");
    assert!(
        first_text.starts_with("HTTP/1.1 200 OK"),
        "unexpected first response: {first_text}"
    );

    // Drop listener handle without calling stop().
    drop(listener);

    // Existing keep-alive connection must immediately get 503 with Connection: close.
    tls.write_all(
        b"POST /api/workers/heartbeat HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
    )
    .await
    .unwrap();
    let mut second_resp = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), tls.read_to_end(&mut second_resp))
        .await
        .expect("closed connection should finish after 503")
        .unwrap();
    let second_text = String::from_utf8_lossy(&second_resp);
    assert!(
        second_text.starts_with("HTTP/1.1 503 Service Unavailable"),
        "expected 503 on existing connection after drop, got: {second_text}"
    );
    assert!(
        second_text.contains("The fleet port is closed"),
        "expected closed detail, got: {second_text}"
    );
    assert!(
        second_text
            .to_ascii_lowercase()
            .contains("connection: close"),
        "expected Connection: close header, got: {second_text}"
    );

    // Listening socket must be released promptly once the accept task observes channel closure.
    let mut rebound = false;
    for _ in 0..100 {
        if tokio::net::TcpListener::bind(addr).await.is_ok() {
            rebound = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        rebound,
        "dropping FleetListener without stop() must release the bound TCP port {addr}"
    );
}

fn is_3x_identity_der(der: &[u8]) -> bool {
    der.len() == 48 && der.starts_with(&ED25519_PKCS8_V1_PREFIX)
}

#[test]
fn identity_format_rejects_wrong_length_and_version() {
    let mut der = [0u8; 49];
    der[..16].copy_from_slice(&ED25519_PKCS8_V1_PREFIX);
    assert!(is_3x_identity_der(&der[..48]));
    assert!(!is_3x_identity_der(&der[..47]));
    assert!(!is_3x_identity_der(&der));
    der[4] = 1; // PKCS#8 v2 version field
    assert!(!is_3x_identity_der(&der[..48]));
}

#[cfg(unix)]
#[test]
fn rust_written_identity_and_chain_match_the_3x_file_contract() {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use rustls_pki_types::PrivatePkcs8KeyDer;
    use x509_parser::prelude::{FromDer, X509Certificate};

    let tmp = tempfile::tempdir().unwrap();
    let ident = load_identity(tmp.path()).unwrap();
    // Read with the names and key encodings used by the 3.x reader. Derive the
    // endpoint from the file independently of the in-memory Rust identity.
    let der = PrivatePkcs8KeyDer::from_pem_file(tmp.path().join(".identity_key")).unwrap();
    // The parser also accepts v2. The 3.x writer emitted only v1.
    let bytes = der.secret_pkcs8_der();
    assert!(
        is_3x_identity_der(bytes),
        "expected 48-byte Ed25519 PKCS#8 v1"
    );
    let key = Ed25519KeyPair::from_pkcs8_maybe_unchecked(bytes).unwrap();
    let eid = hex::encode(key.public_key().as_ref());
    assert_eq!(eid, ident.endpoint_id());
    let pin = parse_endpoint_id(&eid).unwrap();
    let path = tmp.path().join(".tls_chain.pem");
    let original = fs::read(&path).unwrap();
    let chain: Vec<_> = CertificateDer::pem_slice_iter(&original)
        .map(|c| c.unwrap().as_ref().to_vec())
        .collect();
    assert_eq!(verify_pinned_chain(&chain, |k| k == &pin).unwrap(), eid);
    let (_, leaf) = X509Certificate::from_der(&chain[0]).unwrap();
    let leaf_key =
        rcgen::KeyPair::from_pem(&fs::read_to_string(tmp.path().join(".tls_key")).unwrap())
            .unwrap();
    assert_eq!(leaf.public_key().raw, leaf_key.public_key_der());
    assert_eq!(load_identity(tmp.path()).unwrap().endpoint_id(), eid);
    assert!(fs::read(path).unwrap() == original, "replaced a valid leaf");

    let mut reversed = chain;
    reversed.reverse();
    assert!(verify_pinned_chain(&reversed, |k| k == &pin).is_err());
}

#[test]
fn certs_match_3x_not_after_and_sha1_ski_aki() {
    use cashpilot_fleet_tls::cert::{build_identity_cert, build_leaf_cert};
    use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ED25519};
    use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
    use x509_parser::prelude::{FromDer, ParsedExtension, X509Certificate};

    let ident_key = KeyPair::generate_for(&PKCS_ED25519).unwrap();
    let raw_pub: [u8; 32] = ident_key.public_key_raw().try_into().unwrap();
    let ident_cert = build_identity_cert(&ident_key).unwrap();
    let leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let leaf_cert = build_leaf_cert(&ident_key, &ident_cert, &leaf_key).unwrap();

    let (_, leaf) = X509Certificate::from_der(leaf_cert.der()).unwrap();
    let (_, ca) = X509Certificate::from_der(ident_cert.der()).unwrap();

    // Finding 7: notAfter is 9999-12-31T23:59:59Z on both certs.
    for cert in [&leaf, &ca] {
        let na = cert.validity().not_after.to_datetime();
        assert_eq!(na.year(), 9999);
        assert_eq!(na.month() as u8, 12);
        assert_eq!(na.day(), 31);
        assert_eq!(na.hour(), 23);
        assert_eq!(na.minute(), 59);
        assert_eq!(na.second(), 59);
    }

    // Finding 7: SKI/AKI use SHA-1 of the subjectPublicKey bit string.
    let expected_ca_ski = digest(&SHA1_FOR_LEGACY_USE_ONLY, &raw_pub);
    let ca_ski = ca
        .extensions()
        .iter()
        .find_map(|ext| match ext.parsed_extension() {
            ParsedExtension::SubjectKeyIdentifier(ski) => Some(ski.0),
            _ => None,
        })
        .expect("identity cert SKI");
    assert_eq!(ca_ski, expected_ca_ski.as_ref());

    let leaf_aki = leaf
        .extensions()
        .iter()
        .find_map(|ext| match ext.parsed_extension() {
            ParsedExtension::AuthorityKeyIdentifier(aki) => {
                aki.key_identifier.as_ref().map(|k| k.0)
            }
            _ => None,
        })
        .expect("leaf cert AKI");
    assert_eq!(leaf_aki, expected_ca_ski.as_ref());
}

#[test]
fn verify_pinned_chain_rejects_forged_leaf_bad_self_sig_and_non_p256_leaf() {
    use cashpilot_fleet_tls::cert::{build_identity_cert, build_leaf_cert, verify_pinned_chain};
    use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384, PKCS_ED25519};

    let ident_key = KeyPair::generate_for(&PKCS_ED25519).unwrap();
    let raw: [u8; 32] = ident_key.public_key_raw().try_into().unwrap();
    let ident_cert = build_identity_cert(&ident_key).unwrap();
    let leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let leaf_cert = build_leaf_cert(&ident_key, &ident_cert, &leaf_key).unwrap();

    let leaf_der = leaf_cert.der().to_vec();
    let ident_der = ident_cert.der().to_vec();

    // Baseline passes.
    assert!(verify_pinned_chain(&[leaf_der.clone(), ident_der.clone()], |k| k == &raw).is_ok());

    // M5: forged leaf signature (flip a byte in the trailing signature).
    let mut forged_leaf = leaf_der.clone();
    let last = forged_leaf.len() - 1;
    forged_leaf[last] ^= 0xff;
    let err = verify_pinned_chain(&[forged_leaf, ident_der.clone()], |k| k == &raw).unwrap_err();
    assert!(
        err.to_string().contains("leaf is not signed"),
        "unexpected error for M5: {err}"
    );

    // M6: bad identity self-signature (flip a byte in the trailing signature).
    let mut bad_ident = ident_der.clone();
    let last = bad_ident.len() - 1;
    bad_ident[last] ^= 0xff;
    let err = verify_pinned_chain(&[leaf_der.clone(), bad_ident], |k| k == &raw).unwrap_err();
    assert!(
        err.to_string().contains("self-signature"),
        "unexpected error for M6: {err}"
    );

    // M7: non-P-256 leaf (P-384 signed by the pinned Ed25519 identity).
    let p384_leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384).unwrap();
    let p384_leaf = build_leaf_cert(&ident_key, &ident_cert, &p384_leaf_key).unwrap();
    let err =
        verify_pinned_chain(&[p384_leaf.der().to_vec(), ident_der], |k| k == &raw).unwrap_err();
    assert!(
        err.to_string().contains("not P-256"),
        "unexpected error for M7: {err}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn listener_refuses_tls12_client_hello() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let mut listener = FleetListener::start(
        dir.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        None,
        axum::Router::new(),
    )
    .await;
    let addr = listener.bound_addr().expect("bound addr");

    // Hardened TLS 1.2 ClientHello offering an ECDSA suite + P-256 extensions that a
    // TLS 1.2-capable server with our P-256 leaf WOULD accept (answering ServerHello [0x16, 0x03, 0x03]),
    // so this test is guaranteed to fail if TLS 1.2 is ever enabled.
    #[rustfmt::skip]
    let tls12_client_hello: &[u8] = &[
        0x16, 0x03, 0x01, 0x00, 0x45, // Handshake record, legacy TLS 1.0, len 69 (0x45)
        0x01, 0x00, 0x00, 0x41,       // ClientHello, len 65 (0x41)
        0x03, 0x03,                   // client_version = TLS 1.2
        // 32 bytes random
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
        0x00,                         // session_id len = 0
        0x00, 0x02, 0xc0, 0x2b,       // cipher_suites: TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
        0x01, 0x00,                   // compression: null
        0x00, 0x16,                   // extensions len = 22
        0x00, 0x0a, 0x00, 0x04, 0x00, 0x02, 0x00, 0x17, // supported_groups: secp256r1
        0x00, 0x0d, 0x00, 0x04, 0x00, 0x02, 0x04, 0x03, // signature_algorithms: ecdsa_secp256r1_sha256
        0x00, 0x0b, 0x00, 0x02, 0x01, 0x00,             // ec_point_formats: uncompressed
    ];

    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    tcp.write_all(tls12_client_hello).await.unwrap();
    // A whole alert record is 7 bytes: 5-byte header, then level and description.
    let mut resp = [0u8; 7];
    tokio::time::timeout(std::time::Duration::from_secs(5), tcp.read_exact(&mut resp))
        .await
        .expect("TLS alert timeout")
        .unwrap();
    // Server must refuse TLS 1.2 specifically with fatal alert 70 (protocol_version).
    assert!(
        resp[0] == 0x15 && resp[5] == 2 && resp[6] == 70,
        "expected fatal protocol_version(70) alert for TLS 1.2 ClientHello, got {resp:?}"
    );

    listener.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn listener_closes_idle_tcp_connection_after_handshake_timeout() {
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    let dir = tempfile::tempdir().unwrap();
    let mut listener = FleetListener::start_with_timeouts(
        dir.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        None,
        axum::Router::new(),
        Duration::from_millis(150),
        Duration::from_secs(10),
    )
    .await;
    let addr = listener.bound_addr().expect("bound addr");

    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut buf = [0u8; 16];
    let read_res = tokio::time::timeout(Duration::from_secs(2), tcp.read(&mut buf))
        .await
        .expect("idle connection should be closed promptly after handshake timeout")
        .expect("read on idle socket");
    assert_eq!(read_res, 0, "expected EOF after handshake timeout");

    listener.stop().await;
}

/// Read one complete HTTP/1.1 response framed by `Content-Length`.
#[cfg(unix)]
async fn read_http_response<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map(|v| v.trim().parse().unwrap())
                .unwrap_or(0);
            if buf.len() >= end + 4 + len {
                assert_eq!(buf.len(), end + 4 + len, "extra bytes after the response");
                return String::from_utf8_lossy(&buf).into_owned();
            }
        }
        let n = stream.read(&mut chunk).await.unwrap();
        assert!(n > 0, "connection closed mid-response");
        buf.extend_from_slice(&chunk[..n]);
    }
}

// load_identity refuses before minting off Unix (no ACL hardening).
#[cfg(unix)]
#[test]
fn damaged_chain_pem_block_is_repaired_on_next_load() {
    let tmp = tempfile::tempdir().unwrap();
    let first = load_identity(tmp.path()).unwrap();
    let chain_path = tmp.path().join(TLS_CHAIN_FILE);
    let mut chain = fs::read(&chain_path).unwrap();
    chain.extend_from_slice(b"-----BEGIN CERTIFICATE-----\nMIIB\n");
    fs::write(&chain_path, &chain).unwrap();

    let second = load_identity(tmp.path()).unwrap();
    assert_eq!(second.endpoint_id(), first.endpoint_id());
    assert_ne!(
        fs::read(&chain_path).unwrap(),
        chain,
        "damaged chain must be rewritten"
    );
    cashpilot_fleet_tls::listener::server_config(&second)
        .expect("repaired pair must build a TLS config");
}

// load_identity refuses before minting off Unix (no ACL hardening).
#[cfg(unix)]
#[test]
fn clean_chain_is_not_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    load_identity(tmp.path()).unwrap();
    let chain_path = tmp.path().join(TLS_CHAIN_FILE);
    let before = fs::read(&chain_path).unwrap();
    load_identity(tmp.path()).unwrap();
    assert_eq!(fs::read(&chain_path).unwrap(), before);
}

// load_identity refuses before minting off Unix (no ACL hardening).
#[cfg(unix)]
#[test]
fn tls_config_uses_the_pair_checked_at_load_not_the_files_later() {
    let tmp = tempfile::tempdir().unwrap();
    let id = load_identity(tmp.path()).unwrap();
    // Another start rewrites the files after this one checked them.
    fs::write(tmp.path().join(TLS_KEY_FILE), b"not a key").unwrap();
    fs::write(tmp.path().join(TLS_CHAIN_FILE), b"not a chain").unwrap();
    cashpilot_fleet_tls::listener::server_config(&id)
        .expect("TLS config must come from the checked bytes");
}

#[cfg(unix)]
#[tokio::test]
async fn stalled_request_body_is_closed_after_idle_timeout() {
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let app = Router::new().route(
        "/api/workers/heartbeat",
        post(|Json(v): Json<serde_json::Value>| async move { Json(v) }),
    );
    let mut listener = FleetListener::start_with_timeouts(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        None,
        app,
        Duration::from_secs(10),
        Duration::from_millis(300),
    )
    .await;
    let status = listener.status();
    assert_eq!(status.state, StatusState::Running);
    let pin = parse_endpoint_id(&status.endpoint_id.unwrap()).unwrap();
    let addr = listener.bound_addr().unwrap();

    #[allow(deprecated)]
    let provider = Arc::new(default_provider());
    let client_cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier { expected_pin: pin }))
        .with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(client_cfg));
    let stream = TcpStream::connect(addr).await.unwrap();
    let mut tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap();

    tls.write_all(
        b"POST /api/workers/heartbeat HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 100000\r\n\r\n{",
    )
    .await
    .unwrap();
    // The server must end the stalled upload; without an idle deadline this hangs.
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), tls.read_to_end(&mut rest))
        .await
        .expect("stalled body must be closed by the server");

    listener.stop().await;
}

#[cfg(unix)]
async fn connect_pinned(listener: &FleetListener) -> tokio_rustls::client::TlsStream<TcpStream> {
    let status = listener.status();
    assert_eq!(status.state, StatusState::Running);
    let pin = parse_endpoint_id(&status.endpoint_id.unwrap()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(default_provider());
    let client_cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier { expected_pin: pin }))
        .with_no_client_auth();
    let stream = TcpStream::connect(listener.bound_addr().unwrap())
        .await
        .unwrap();
    TlsConnector::from(Arc::new(client_cfg))
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
        .unwrap()
}

/// A stop drains the fleet port like 3.x (app/fleet_tls.py:108, uvicorn's 4 s grace at
/// :1105): a request in flight when stop is called still gets its answer, and one still
/// running after the deadline is cut off so stop returns.
#[cfg(unix)]
#[tokio::test]
async fn stop_drains_in_flight_requests_and_cuts_off_hung_ones_after_the_deadline() {
    use std::time::{Duration, Instant};
    use tokio::sync::Notify;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (on_enter, on_release) = (Arc::clone(&entered), Arc::clone(&release));
    let on_enter_hung = Arc::clone(&entered);
    let app = Router::new()
        .route(
            "/api/workers/heartbeat",
            post(move || {
                let (on_enter, on_release) = (Arc::clone(&on_enter), Arc::clone(&on_release));
                async move {
                    on_enter.notify_one();
                    on_release.notified().await;
                    Json(json!({"status": "ok"}))
                }
            }),
        )
        .route(
            "/api/workers/earnings-import",
            post(move || {
                let on_enter = Arc::clone(&on_enter_hung);
                async move {
                    on_enter.notify_one();
                    std::future::pending::<Json<serde_json::Value>>().await
                }
            }),
        );

    // 1. An in-flight request finishes when stop is called during it.
    let tmp = tempfile::tempdir().unwrap();
    let listener = FleetListener::start(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        None,
        app.clone(),
    )
    .await;
    let mut tls = connect_pinned(&listener).await;
    tls.write_all(b"POST /api/workers/heartbeat HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("the request reached the handler");
    let started = Instant::now();
    let mut listener = listener;
    let stopper = tokio::spawn(async move {
        listener.stop().await;
        listener
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !stopper.is_finished(),
        "stop returned while a request was still in flight"
    );
    release.notify_one();
    let mut resp = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), tls.read_to_end(&mut resp))
        .await
        .expect("the drained request must be answered")
        .unwrap();
    let text = String::from_utf8_lossy(&resp);
    assert!(
        text.starts_with("HTTP/1.1 200 OK"),
        "unexpected response: {text}"
    );
    let listener = tokio::time::timeout(Duration::from_secs(3), stopper)
        .await
        .expect("stop must return once the request is done")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "stop waited past a finished request: {:?}",
        started.elapsed()
    );
    assert_eq!(listener.status().state, StatusState::Off);

    // 2. A hung request is cut off after the deadline, and stop returns.
    let tmp = tempfile::tempdir().unwrap();
    let mut listener = FleetListener::start(
        tmp.path(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some(0),
        None,
        app,
    )
    .await;
    let mut tls = connect_pinned(&listener).await;
    tls.write_all(b"POST /api/workers/earnings-import HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("the request reached the handler");
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(8), listener.stop())
        .await
        .expect("stop must not wait for a hung request forever");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(3500),
        "stop cut off the request before the 4 s grace: {waited:?}"
    );
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), tls.read_to_end(&mut rest))
        .await
        .expect("the hung connection must be closed after the deadline");
    assert!(
        !String::from_utf8_lossy(&rest).starts_with("HTTP/1.1 200"),
        "a cut-off request must not be answered as a success"
    );
}

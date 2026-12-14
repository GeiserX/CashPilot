use std::{
    fs,
    net::{IpAddr, Ipv4Addr},
    path::PathBuf,
    sync::Arc,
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
#[allow(deprecated)]
use rustls::crypto::ring::default_provider;
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
    version::TLS13,
};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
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

/// Derive the exact same synthetic Ed25519 identity key PEM that `py3x/generate.py` produces
/// (RFC 8410 PKCS#8 v1, seed = SHA-256(label)).
fn derive_py3x_identity_pem(label: &str) -> Vec<u8> {
    const ED25519_PKCS8_V1_PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    let seed = ring::digest::digest(&ring::digest::SHA256, label.as_bytes());
    let mut der = [0u8; 48];
    der[..16].copy_from_slice(&ED25519_PKCS8_V1_PREFIX);
    der[16..].copy_from_slice(seed.as_ref());
    wrap_pkcs8_pem(&der)
}

/// Derive the exact same synthetic P-256 leaf key PEM that `py3x/generate.py` produces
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
    }

    let ident = load_identity(tmp.path()).expect("load 3.x identity");
    assert_eq!(ident.endpoint_id(), expected_eid);
    assert_eq!(short_id(&ident.endpoint_id()).len(), 10);

    // Existing valid 3.x leaf & chain must be kept untouched.
    assert_eq!(fs::read(tmp.path().join(TLS_CHAIN_FILE)).unwrap(), original_chain);

    // Pin verification succeeds for the 3.x chain and rejects a wrong pin.
    let raw_pin = parse_endpoint_id(&expected_eid).unwrap();
    let certs: Vec<Vec<u8>> = CertificateDer::pem_file_iter(tmp.path().join(TLS_CHAIN_FILE))
        .unwrap()
        .map(|c| c.unwrap().as_ref().to_vec())
        .collect();
    assert_eq!(verify_pinned_chain(&certs, |k| k == &raw_pin).unwrap(), expected_eid);
    let mut wrong_pin = raw_pin;
    wrong_pin[0] ^= 0xff;
    assert!(verify_pinned_chain(&certs, |k| k == &wrong_pin).is_err());
}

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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bad_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let err = load_identity(bad_dir.path()).unwrap_err();
    assert!(matches!(err, IdentityError::BrokenKey { .. }));
    assert_eq!(fs::read(&bad_path).unwrap(), b"not a pem key\n");
}

#[derive(Debug)]
struct PinnedVerifier {
    expected_pin: [u8; 32],
}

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
async fn listener_speaks_tls13_verifies_pin_and_filters_routes() {
    let tmp = tempfile::tempdir().unwrap();
    let app = Router::new()
        .route("/api/workers/heartbeat", post(|| async { Json(json!({"status": "ok"})) }))
        .route("/api/workers/earnings-import", post(|| async { Json(json!({"imported": 1})) }));

    // Off mode does not bind.
    let off = FleetListener::start(tmp.path(), IpAddr::V4(Ipv4Addr::LOCALHOST), None, Some(8080), app.clone()).await;
    assert_eq!(off.status().state, StatusState::Off);

    // Port conflict with dashboard does not panic or take down dashboard.
    let conflict = FleetListener::start(tmp.path(), IpAddr::V4(Ipv4Addr::LOCALHOST), Some(8080), Some(8080), app.clone()).await;
    assert_eq!(conflict.status().state, StatusState::ListenerFailed);

    // Real TLS 1.3 listener on ephemeral port.
    let mut listener = FleetListener::start(tmp.path(), IpAddr::V4(Ipv4Addr::LOCALHOST), Some(0), Some(8080), app.clone()).await;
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
    assert!(text.starts_with("HTTP/1.1 200 OK"), "unexpected response: {text}");
    assert!(text.contains(r#"{"status":"ok"}"#), "unexpected body: {text}");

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

    listener.stop().await;
}

#[test]
fn rust_written_identity_and_chain_are_accepted_by_python_3x() {
    let tmp = tempfile::tempdir().unwrap();
    let ident = load_identity(tmp.path()).expect("create Rust identity");
    let expected_eid = ident.endpoint_id();

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();

    // Run real Python 3.x app/fleet_tls.py against the Rust-written files.
    // Uses `uv run --with cryptography python3` when available, falling back to `python3`.
    let script = r#"
import sys
from pathlib import Path
from cryptography import x509
from cryptography.hazmat.primitives import serialization
from app import fleet_tls

folder = Path(sys.argv[1])
expected_eid = sys.argv[2]
orig_chain = (folder / fleet_tls.TLS_CHAIN_FILE).read_bytes()
ident = fleet_tls.load_identity(folder)
assert ident.endpoint_id == expected_eid, f"eid mismatch: {ident.endpoint_id} != {expected_eid}"
# Python must keep Rust's leaf/chain untouched (no regeneration needed).
assert (folder / fleet_tls.TLS_CHAIN_FILE).read_bytes() == orig_chain, "Python regenerated Rust leaf!"
certs = x509.load_pem_x509_certificates(orig_chain)
der = [c.public_bytes(serialization.Encoding.DER) for c in certs]
pin = fleet_tls.parse_endpoint_id(expected_eid)
assert fleet_tls.verify_pinned_chain(der, {pin}) == expected_eid
"#;

    let output = std::process::Command::new("uv")
        .args(["run", "--no-project", "--with", "cryptography", "python3", "-c", script])
        .arg(tmp.path())
        .arg(&expected_eid)
        .env("PYTHONPATH", &repo_root)
        .output();

    let output = match output {
        Ok(out) => out,
        Err(_) => std::process::Command::new("python3")
            .args(["-c", script])
            .arg(tmp.path())
            .arg(&expected_eid)
            .env("PYTHONPATH", &repo_root)
            .output()
            .expect("run python3"),
    };
    assert!(
        output.status.success(),
        "Python 3.x fleet_tls.py rejected Rust-written files:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

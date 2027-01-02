//! docs/fleet-transport.md section 12: what each end of a pinned link refuses, in both roles.
#![cfg(unix)]

use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};

use axum::{Extension, Json, Router, routing::post};
use cashpilot_fleet_tls::{
    FleetPeer,
    cert::{build_identity_cert, build_leaf_cert},
    identity::{Identity, load_identity},
    listener::FleetListener,
    parse_endpoint_id,
    pinned::{Clients, LinkFailure, client_config, link_failure, peer_endpoint_id, server_config},
};
use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384, PKCS_ED25519};
#[allow(deprecated)]
use rustls::crypto::ring::default_provider;
use rustls::{
    ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme, SupportedProtocolVersion,
    client::{
        ResolvesClientCert,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::{ClientHello, ResolvesServerCert},
    sign::{CertifiedKey, SigningKey},
    version::{TLS12, TLS13},
};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const SOON: Duration = Duration::from_secs(5);

fn name() -> ServerName<'static> {
    ServerName::try_from("192.0.2.1").unwrap()
}

struct Box_ {
    _dir: tempfile::TempDir,
    id: Identity,
}

impl Box_ {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let id = load_identity(dir.path()).unwrap();
        Self { _dir: dir, id }
    }

    fn pin(&self) -> [u8; 32] {
        *self.id.raw_public_key()
    }
}

/// A chain and a leaf key that no honest box would send.
#[derive(Clone, Debug)]
struct Forged(Arc<CertifiedKey>);

impl Forged {
    #[allow(deprecated)]
    fn new(chain: Vec<CertificateDer<'static>>, key: &KeyPair) -> Self {
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let key: Arc<dyn SigningKey> = default_provider()
            .key_provider
            .load_private_key(key)
            .unwrap();
        Self(Arc::new(CertifiedKey::new(chain, key)))
    }
}

impl ResolvesServerCert for Forged {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

impl ResolvesClientCert for Forged {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// The other end of a forged link must not be the reason it fails, so it trusts anything.
#[derive(Debug)]
struct TrustAll;

impl ServerCertVerifier for TrustAll {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    #[allow(deprecated)]
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[allow(deprecated)]
fn forged_client(forged: Forged, version: &'static SupportedProtocolVersion) -> ClientConfig {
    ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_protocol_versions(&[version])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(TrustAll))
        .with_client_cert_resolver(Arc::new(forged))
}

#[allow(deprecated)]
fn forged_server(forged: Forged, version: &'static SupportedProtocolVersion) -> ServerConfig {
    ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_protocol_versions(&[version])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(forged))
}

/// Shake hands, then send one byte each way, so both ends have finished. Returns the peer id
/// the server saw, or what each end failed with. The third value counts request bytes that
/// reached the server.
async fn link(client: ClientConfig, server: ServerConfig) -> Result<Option<String>, String> {
    let (near, far) = tokio::io::duplex(64 * 1024);
    let client = async move {
        let mut tls = TlsConnector::from(Arc::new(client))
            .connect(name(), near)
            .await
            .map_err(|e| format!("client: {e}"))?;
        tls.write_all(b"x").await.map_err(|e| e.to_string())?;
        tls.flush().await.map_err(|e| e.to_string())?;
        let n = tls
            .read(&mut [0; 1])
            .await
            .map_err(|e| format!("client read: {e}"))?;
        (n == 1)
            .then_some(())
            .ok_or_else(|| "client: closed".to_owned())
    };
    let server = async move {
        let mut tls = TlsAcceptor::from(Arc::new(server))
            .accept(far)
            .await
            .map_err(|e| format!("server: {e}"))?;
        let peer = peer_endpoint_id(tls.get_ref().1.peer_certificates());
        tls.read_exact(&mut [0; 1])
            .await
            .map_err(|e| format!("server read: {e}"))?;
        tls.write_all(b"y").await.map_err(|e| e.to_string())?;
        tls.flush().await.map_err(|e| e.to_string())?;
        Ok::<_, String>(peer)
    };
    let (client, server) = tokio::time::timeout(SOON, async { tokio::join!(client, server) })
        .await
        .expect("a refused handshake must end");
    match (client, server) {
        (Ok(()), Ok(peer)) => Ok(peer),
        (client, server) => Err(format!("{client:?} / {server:?}")),
    }
}

struct Keys {
    identity: KeyPair,
    leaf: KeyPair,
}

impl Keys {
    fn new() -> Self {
        Self {
            identity: KeyPair::generate_for(&PKCS_ED25519).unwrap(),
            leaf: KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap(),
        }
    }

    fn pin(&self) -> [u8; 32] {
        self.identity.public_key_raw().try_into().unwrap()
    }

    fn chain_with(&self, leaf: &KeyPair) -> Vec<CertificateDer<'static>> {
        let identity = build_identity_cert(&self.identity).unwrap();
        let leaf = build_leaf_cert(&self.identity, &identity, leaf).unwrap();
        vec![leaf.der().clone(), identity.der().clone()]
    }

    fn chain(&self) -> Vec<CertificateDer<'static>> {
        self.chain_with(&self.leaf)
    }
}

fn break_signature(cert: &CertificateDer<'static>) -> CertificateDer<'static> {
    let mut der = cert.as_ref().to_vec();
    *der.last_mut().unwrap() ^= 0xff;
    der.into()
}

/// Every chain of section 12 that must fail, for the identity `keys` which the other end pins.
fn forgeries(keys: &Keys) -> Vec<(&'static str, Forged)> {
    let good = keys.chain();
    let other = Keys::new();
    let p384 = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384).unwrap();
    let ed = KeyPair::generate_for(&PKCS_ED25519).unwrap();
    let forged = |chain: Vec<CertificateDer<'static>>| Forged::new(chain, &keys.leaf);
    vec![
        (
            // Another box's own leaf, sent with the pinned box's identity certificate.
            "a leaf signed by another key",
            Forged::new(vec![other.chain()[0].clone(), good[1].clone()], &other.leaf),
        ),
        (
            "a leaf with a P-384 key",
            Forged::new(keys.chain_with(&p384), &p384),
        ),
        (
            "a leaf with an Ed25519 key",
            Forged::new(keys.chain_with(&ed), &ed),
        ),
        ("one certificate", forged(vec![good[0].clone()])),
        (
            "three certificates",
            forged(vec![good[0].clone(), good[1].clone(), good[1].clone()]),
        ),
        (
            "an identity certificate with a broken self-signature",
            forged(vec![good[0].clone(), break_signature(&good[1])]),
        ),
        (
            "a peer that does not hold the leaf's key",
            Forged::new(good.clone(), &other.leaf),
        ),
    ]
}

#[tokio::test]
async fn both_ends_accept_the_pinned_peer_and_see_its_id() {
    let (ui, worker) = (Box_::new(), Box_::new());
    let client = |pin| client_config(&worker.id, pin).unwrap();
    for clients in [Clients::AnyIdentity, Clients::Only(worker.pin())] {
        let peer = link(client(ui.pin()), server_config(&ui.id, clients).unwrap()).await;
        assert_eq!(peer, Ok(Some(worker.id.endpoint_id())), "{clients:?}");
    }
    // The hand-made chains below are refused for what is wrong with them, not for being made
    // by hand.
    let keys = Keys::new();
    let good = || Forged::new(keys.chain(), &keys.leaf);
    let server = server_config(&ui.id, Clients::Only(keys.pin())).unwrap();
    link(forged_client(good(), &TLS13), server).await.unwrap();
    link(client(keys.pin()), forged_server(good(), &TLS13))
        .await
        .unwrap();
}

#[tokio::test]
async fn both_ends_refuse_an_unpinned_identity() {
    let (ui, worker, other) = (Box_::new(), Box_::new(), Box_::new());
    let client = client_config(&worker.id, ui.pin()).unwrap();
    let only_other = server_config(&ui.id, Clients::Only(other.pin())).unwrap();
    link(client.clone(), only_other).await.unwrap_err();
    // The worker checks the server before it sends a byte of the request.
    let err = link(
        client,
        server_config(&other.id, Clients::AnyIdentity).unwrap(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with(r#"Err("client: "#), "{err}");
}

#[tokio::test]
async fn both_ends_refuse_every_forged_chain() {
    let (ui, worker, keys) = (Box_::new(), Box_::new(), Keys::new());
    for (what, forged) in forgeries(&keys) {
        for clients in [Clients::AnyIdentity, Clients::Only(keys.pin())] {
            let server = server_config(&ui.id, clients).unwrap();
            let got = link(forged_client(forged.clone(), &TLS13), server).await;
            assert!(
                got.is_err(),
                "a server ({clients:?}) accepted {what}: {got:?}"
            );
        }
        let client = client_config(&worker.id, keys.pin()).unwrap();
        let got = link(client, forged_server(forged, &TLS13)).await;
        assert!(got.is_err(), "a client accepted {what}: {got:?}");
    }
}

#[tokio::test]
async fn both_ends_refuse_tls_1_2() {
    let (ui, worker, keys) = (Box_::new(), Box_::new(), Keys::new());
    let good = || Forged::new(keys.chain(), &keys.leaf);
    // The two test ends do speak TLS 1.2 to each other.
    link(forged_client(good(), &TLS12), forged_server(good(), &TLS12))
        .await
        .unwrap();
    let server = server_config(&ui.id, Clients::AnyIdentity).unwrap();
    link(forged_client(good(), &TLS12), server)
        .await
        .unwrap_err();
    let client = client_config(&worker.id, keys.pin()).unwrap();
    link(client, forged_server(good(), &TLS12))
        .await
        .unwrap_err();
}

#[tokio::test]
async fn a_server_issues_no_session_ticket() {
    let (ui, worker) = (Box_::new(), Box_::new());
    let server = server_config(&ui.id, Clients::AnyIdentity).unwrap();
    assert_eq!(server.send_tls13_tickets, 0);
    assert!(!server.ticketer.enabled());
    let mut client = client_config(&worker.id, ui.pin()).unwrap();
    // A client that would use a ticket if it got one.
    client.resumption = rustls::client::Resumption::in_memory_sessions(8);
    let (client, server) = (Arc::new(client), Arc::new(server));
    for _ in 0..2 {
        let (near, far) = tokio::io::duplex(64 * 1024);
        let (c, s) = tokio::join!(
            async {
                let mut tls = TlsConnector::from(client.clone())
                    .connect(name(), near)
                    .await
                    .unwrap();
                tls.write_all(b"x").await.unwrap();
                tls.flush().await.unwrap();
                tls.read_exact(&mut [0; 1]).await.unwrap();
                tls.get_ref().1.handshake_kind()
            },
            async {
                let mut tls = TlsAcceptor::from(server.clone()).accept(far).await.unwrap();
                tls.read_exact(&mut [0; 1]).await.unwrap();
                tls.write_all(b"y").await.unwrap();
                tls.flush().await.unwrap();
                tls.get_ref().1.handshake_kind()
            }
        );
        for kind in [c, s] {
            assert_ne!(kind, Some(rustls::HandshakeKind::Resumed));
        }
    }
}

#[test]
fn an_endpoint_id_is_64_hex_characters() {
    let good = "5a".repeat(32);
    assert_eq!(parse_endpoint_id(&good), Ok([0x5a; 32]));
    assert_eq!(parse_endpoint_id(&good.to_uppercase()), Ok([0x5a; 32]));
    for bad in [
        &good[..63],
        &format!("{good}a"),
        &format!("{}g", &good[..63]),
        "",
    ] {
        assert!(parse_endpoint_id(bad).is_err(), "{bad:?}");
    }
}

#[tokio::test]
async fn a_link_failure_names_another_key_and_a_closed_port_apart() {
    let (ui, worker, other) = (Box_::new(), Box_::new(), Box_::new());
    let connect = |config: ClientConfig, far_config: Option<ServerConfig>| async move {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            match far_config {
                Some(config) => {
                    let _ = TlsAcceptor::from(Arc::new(config)).accept(tcp).await;
                }
                None => {
                    let _ = tcp.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
                    let _ = tcp.read(&mut [0; 512]).await;
                }
            }
        });
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let err = TlsConnector::from(Arc::new(config))
            .connect(name(), tcp)
            .await
            .unwrap_err();
        server.await.unwrap();
        link_failure(&err)
    };
    let client = client_config(&worker.id, ui.pin()).unwrap();
    let wrong = server_config(&other.id, Clients::AnyIdentity).unwrap();
    assert_eq!(
        connect(client.clone(), Some(wrong)).await,
        LinkFailure::WrongKey
    );
    assert_eq!(connect(client, None).await, LinkFailure::Handshake);
    let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
    assert_eq!(link_failure(&refused), LinkFailure::Unreachable);
}

async fn answer<S: AsyncRead + AsyncWrite + Unpin>(tls: &mut S, path: &str) -> String {
    let request = format!("POST {path} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n");
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    let mut chunk = [0; 1024];
    while !out.ends_with(b"}") {
        let n = tokio::time::timeout(SOON, tls.read(&mut chunk))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "closed after {:?}", String::from_utf8_lossy(&out));
        out.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn the_fleet_port_tells_the_handler_who_called_and_ends_a_worker_s_connections() {
    let dir = tempfile::tempdir().unwrap();
    let who = post(|Extension(peer): Extension<FleetPeer>| async move {
        peer.connection.set_owner("worker 7");
        Json(json!({"id": peer.endpoint_id}))
    });
    let app = Router::new()
        .route("/api/workers/heartbeat", who.clone())
        .route("/api/workers/retire", who);
    let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut listener = FleetListener::start(dir.path(), localhost, Some(0), None, app).await;
    let addr = listener.bound_addr().unwrap();
    let pin = parse_endpoint_id(&listener.status().endpoint_id.unwrap()).unwrap();
    let worker = Box_::new();

    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut with_cert = TlsConnector::from(Arc::new(client_config(&worker.id, pin).unwrap()))
        .connect(name(), tcp)
        .await
        .unwrap();
    for path in ["/api/workers/heartbeat", "/api/workers/retire"] {
        let got = answer(&mut with_cert, path).await;
        assert!(got.contains(&worker.id.endpoint_id()), "{path}: {got}");
    }

    // A phone sends no certificate.
    #[allow(deprecated)]
    let phone = ClientConfig::builder_with_provider(Arc::new(default_provider()))
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(TrustAll))
        .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut without = TlsConnector::from(Arc::new(phone))
        .connect(name(), tcp)
        .await
        .unwrap();
    let got = answer(&mut without, "/api/workers/heartbeat").await;
    assert!(got.contains(r#"{"id":null}"#), "{got}");

    assert_eq!(listener.peers().close("worker 7"), 2);
    for tls in [&mut with_cert, &mut without] {
        let end = tokio::time::timeout(SOON, tls.read(&mut [0; 8])).await;
        // Cut without a TLS goodbye, or an end of stream: either way it is over.
        assert!(!matches!(end.expect("ended at once"), Ok(n) if n > 0));
    }
    listener.stop().await;
}

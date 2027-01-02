//! TLS 1.3 with a pinned identity on both ends (docs/fleet-transport.md sections 5 and 7).
//!
//! Names, dates and certificate authorities play no part: the peer's `[leaf, identity]` chain
//! must verify, the identity key must be the pinned one, and the handshake proves the leaf key.

use std::{error::Error as StdError, fmt, io, sync::Arc};

#[allow(deprecated)]
use rustls::crypto::ring::default_provider;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig,
    SignatureScheme,
    client::{
        Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, verify_tls13_signature},
    server::{
        NoServerSessionStorage,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    version::TLS13,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject};

use crate::{cert::verify_pinned_chain, identity::Identity};

const ALPN: &[u8] = b"http/1.1";

#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(default_provider())
}

fn check_chain(
    end_entity: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    pinned: impl Fn(&[u8; 32]) -> bool,
) -> Result<String, rustls::Error> {
    let chain: Vec<Vec<u8>> = std::iter::once(end_entity)
        .chain(intermediates)
        .map(|c| c.as_ref().to_vec())
        .collect();
    verify_pinned_chain(&chain, pinned).map_err(|_| {
        rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
    })
}

fn no_tls12() -> rustls::Error {
    rustls::Error::General("TLS 1.2 is not used on a fleet link".into())
}

#[derive(Debug)]
struct PinnedServer {
    pin: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        check_chain(end_entity, intermediates, |key| *key == self.pin)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(no_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Which client certificates a handshake lets through. A client that sends none always gets
/// through: the request handler decides what it may do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Clients {
    /// Any well-formed chain. The server's fleet port learns the id a box asks to pair with;
    /// the handler must check it against that box's pin.
    AnyIdentity,
    /// Only this identity. The worker's port, which knows one server.
    Only([u8; 32]),
}

#[derive(Debug)]
struct PinnedClients {
    clients: Clients,
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for PinnedClients {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        check_chain(end_entity, intermediates, |key| match &self.clients {
            Clients::AnyIdentity => true,
            Clients::Only(pin) => key == pin,
        })?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(no_tls12())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

type ChainAndKey = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

fn chain_and_key(identity: &Identity) -> io::Result<ChainAndKey> {
    let chain = CertificateDer::pem_slice_iter(identity.tls_chain_pem())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| io::Error::other(format!("load TLS chain: {e}")))?;
    let key = PrivateKeyDer::from_pem_slice(identity.tls_key_pem().as_bytes())
        .map_err(|e| io::Error::other(format!("load TLS key: {e}")))?;
    Ok((chain, key))
}

/// The client side of a fleet link: accept only the server with the identity `server_pin`, and
/// present this process's own `[leaf, identity]` chain.
pub fn client_config(identity: &Identity, server_pin: [u8; 32]) -> io::Result<ClientConfig> {
    let (chain, key) = chain_and_key(identity)?;
    let provider = provider();
    let mut cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&TLS13])
        .map_err(|e| io::Error::other(format!("TLS 1.3 config: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServer {
            pin: server_pin,
            provider,
        }))
        .with_client_auth_cert(chain, key)
        .map_err(|e| io::Error::other(format!("TLS cert/key pair: {e}")))?;
    cfg.alpn_protocols = vec![ALPN.to_vec()];
    // A resumed session would skip the certificate exchange.
    cfg.resumption = Resumption::disabled();
    Ok(cfg)
}

/// The server side of a fleet link: TLS 1.3 only, no session tickets, `[leaf, identity]` sent,
/// and a client certificate asked for but not required.
pub fn server_config(identity: &Identity, clients: Clients) -> io::Result<ServerConfig> {
    let (chain, key) = chain_and_key(identity)?;
    let provider = provider();
    let mut cfg = ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&TLS13])
        .map_err(|e| io::Error::other(format!("TLS 1.3 config: {e}")))?
        .with_client_cert_verifier(Arc::new(PinnedClients { clients, provider }))
        .with_single_cert(chain, key)
        .map_err(|e| io::Error::other(format!("TLS cert/key pair: {e}")))?;
    cfg.alpn_protocols = vec![ALPN.to_vec()];
    // A resumed session would skip the certificate exchange, so a removed box could come back.
    cfg.send_tls13_tickets = 0;
    cfg.session_storage = Arc::new(NoServerSessionStorage {});
    Ok(cfg)
}

/// The endpoint id of the peer in a finished handshake, or `None` when it sent no certificate.
/// The verifiers above checked the chain already; it is checked again here so that no other
/// verifier can ever make this return an unproven id.
pub fn peer_endpoint_id(chain: Option<&[CertificateDer<'_>]>) -> Option<String> {
    let (leaf, rest) = chain?.split_first()?;
    check_chain(leaf, rest, |_| true).ok()
}

/// Why a connection to a pinned peer failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkFailure {
    /// Something answered with another identity than the pinned one.
    WrongKey,
    /// Something answered, but the TLS handshake failed for another reason.
    Handshake,
    /// No connection: refused, unreachable, timed out, or no such name.
    Unreachable,
}

impl fmt::Display for LinkFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongKey => "the peer answered with another key",
            Self::Handshake => "the TLS handshake failed",
            Self::Unreachable => "the peer cannot be reached",
        })
    }
}

/// Find the TLS error in a client error and its sources.
pub fn link_failure(err: &(dyn StdError + 'static)) -> LinkFailure {
    fn tls(err: &(dyn StdError + 'static)) -> Option<LinkFailure> {
        if let Some(tls) = err.downcast_ref::<rustls::Error>() {
            return Some(match tls {
                rustls::Error::InvalidCertificate(_) => LinkFailure::WrongKey,
                _ => LinkFailure::Handshake,
            });
        }
        // `io::Error::source` skips the error it wraps, so look inside.
        let inner = err.downcast_ref::<io::Error>()?.get_ref()?;
        tls(inner)
    }
    let mut current = Some(err);
    for _ in 0..16 {
        let Some(err) = current else { break };
        if let Some(found) = tls(err) {
            return found;
        }
        current = err.source();
    }
    LinkFailure::Unreachable
}

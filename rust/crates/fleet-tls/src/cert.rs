//! X.509 certificate generation and pinned-chain verification compatible with `app/fleet_tls.py`.
//!
//! Matches 3.x on PEM key/chain formats, deterministic identity serial, `notBefore`/`notAfter`
//! (`2026-01-01T00:00:00Z`..`9999-12-31T23:59:59Z`), RFC 5280 SHA-1 SKI/AKI, extensions, and
//! bidirectional pinning verification. X.509 extension ordering is determined by `rcgen` and may
//! differ from Python's `cryptography` byte layout.

use std::{fmt, time::Duration};

use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, Ia5String, IsCa, KeyIdMethod, KeyUsagePurpose, SanType, SerialNumber,
    date_time_ymd,
};
use ring::{
    digest::{SHA1_FOR_LEGACY_USE_ONLY, digest},
    signature::{ED25519, UnparsedPublicKey},
};
use x509_parser::{
    oid_registry::{OID_KEY_TYPE_EC_PUBLIC_KEY, OID_SIG_ED25519},
    prelude::FromDer,
};

/// secp256r1 / prime256v1
const OID_PRIME256V1: &str = "1.2.840.10045.3.1.7";

use crate::{SHORT_ID_LEN, endpoint_id};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinError(pub String);

impl fmt::Display for PinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PinError {}

/// Deterministic serial number for the identity certificate: `(raw[:16] >> 1) or 1`.
pub fn identity_serial(raw_public_key: &[u8; 32]) -> [u8; 16] {
    let mut first = [0u8; 16];
    first.copy_from_slice(&raw_public_key[..16]);
    let val = u128::from_be_bytes(first) >> 1;
    let serial = if val == 0 { 1 } else { val };
    serial.to_be_bytes()
}

fn random_leaf_serial() -> Result<[u8; 16], PinError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| PinError(format!("random serial failed: {e}")))?;
    // Ensure positive ASN.1 integer and non-zero.
    bytes[0] &= 0x7f;
    if bytes.iter().all(|&b| b == 0) {
        bytes[15] = 1;
    }
    Ok(bytes)
}

fn sha1_key_id(key: &rcgen::KeyPair) -> Vec<u8> {
    digest(&SHA1_FOR_LEGACY_USE_ONLY, key.public_key_raw())
        .as_ref()
        .to_vec()
}

fn common_params(
    eid: &str,
    serial: [u8; 16],
    subject_key: &rcgen::KeyPair,
) -> Result<CertificateParams, PinError> {
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, eid);
    params.distinguished_name = dn;
    params.subject_alt_names = vec![SanType::URI(
        Ia5String::try_from(format!("cashpilot://{eid}"))
            .map_err(|e| PinError(format!("invalid SAN URI: {e}")))?,
    )];
    params.not_before = date_time_ymd(2026, 1, 1);
    params.not_after = date_time_ymd(9999, 12, 31) + Duration::from_secs(23 * 3600 + 59 * 60 + 59);
    params.serial_number = Some(SerialNumber::from_slice(&serial));
    params.key_identifier_method = KeyIdMethod::PreSpecified(sha1_key_id(subject_key));
    Ok(params)
}

/// Build the self-signed Ed25519 identity certificate (CA, pathlen 0, keyCertSign only).
pub fn build_identity_cert(identity: &rcgen::KeyPair) -> Result<Certificate, PinError> {
    let raw: [u8; 32] = identity
        .public_key_raw()
        .try_into()
        .map_err(|_| PinError("identity key is not 32-byte Ed25519".into()))?;
    let eid = endpoint_id(&raw);
    let mut params = common_params(&eid, identity_serial(&raw), identity)?;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    params.use_authority_key_identifier_extension = false;
    params
        .self_signed(identity)
        .map_err(|e| PinError(format!("failed to sign identity certificate: {e}")))
}

/// Build the P-256 TLS leaf certificate signed by the Ed25519 identity key.
pub fn build_leaf_cert(
    identity: &rcgen::KeyPair,
    ident_cert: &Certificate,
    leaf_key: &rcgen::KeyPair,
) -> Result<Certificate, PinError> {
    let raw: [u8; 32] = identity
        .public_key_raw()
        .try_into()
        .map_err(|_| PinError("identity key is not 32-byte Ed25519".into()))?;
    let eid = endpoint_id(&raw);
    let mut params = common_params(&eid, random_leaf_serial()?, leaf_key)?;
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    params.use_authority_key_identifier_extension = true;
    params
        .signed_by(leaf_key, ident_cert, identity)
        .map_err(|e| PinError(format!("failed to sign leaf certificate: {e}")))
}

/// Checks 1 to 5 of docs/fleet-transport.md section 5.2 on a DER certificate chain `[leaf, identity]`.
pub fn verify_pinned_chain(
    chain_der: &[Vec<u8>],
    pinned: impl Fn(&[u8; 32]) -> bool,
) -> Result<String, PinError> {
    if chain_der.len() != 2 {
        return Err(PinError(format!(
            "want 2 certificates, got {}",
            chain_der.len()
        )));
    }
    let (_, leaf) = x509_parser::certificate::X509Certificate::from_der(&chain_der[0])
        .map_err(|e| PinError(format!("certificate does not parse: {e}")))?;
    let (_, ident) = x509_parser::certificate::X509Certificate::from_der(&chain_der[1])
        .map_err(|e| PinError(format!("certificate does not parse: {e}")))?;

    if ident.public_key().algorithm.algorithm != OID_SIG_ED25519 {
        return Err(PinError("identity certificate key is not Ed25519".into()));
    }
    let raw: [u8; 32] = ident
        .public_key()
        .subject_public_key
        .data
        .as_ref()
        .try_into()
        .map_err(|_| PinError("identity certificate key is not 32-byte Ed25519".into()))?;

    let eid = endpoint_id(&raw);
    if !pinned(&raw) {
        return Err(PinError(format!(
            "identity {} is not pinned",
            &eid[..SHORT_ID_LEN]
        )));
    }

    let verifier = UnparsedPublicKey::new(&ED25519, &raw);
    verifier
        .verify(
            ident.tbs_certificate.as_ref(),
            ident.signature_value.as_ref(),
        )
        .map_err(|_| PinError("identity certificate self-signature does not verify".into()))?;
    verifier
        .verify(leaf.tbs_certificate.as_ref(), leaf.signature_value.as_ref())
        .map_err(|_| PinError("leaf is not signed by the pinned identity".into()))?;

    let leaf_alg = &leaf.public_key().algorithm;
    let is_p256 = leaf_alg.algorithm == OID_KEY_TYPE_EC_PUBLIC_KEY
        && leaf_alg
            .parameters
            .as_ref()
            .and_then(|p| p.as_oid().ok())
            .is_some_and(|oid| oid.to_id_string() == OID_PRIME256V1);
    if !is_p256 {
        return Err(PinError("leaf key is not P-256".into()));
    }

    Ok(eid)
}

/// Extract SubjectPublicKeyInfo DER from a certificate DER.
pub(crate) fn cert_spki_der(cert_der: &[u8]) -> Result<Vec<u8>, PinError> {
    let (_, cert) = x509_parser::certificate::X509Certificate::from_der(cert_der)
        .map_err(|e| PinError(format!("certificate does not parse: {e}")))?;
    Ok(cert.public_key().raw.to_vec())
}

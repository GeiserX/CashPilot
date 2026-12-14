#!/usr/bin/env python3
"""Generate deterministic 3.x Python fleet_tls.py interop fixtures without committing private keys.

Derives both synthetic test keys from fixed low-entropy labels, builds the public
certificate chain with CashPilot 3.x `app.fleet_tls`, and writes ONLY public outputs:
  - endpoint_id.txt  (64-hex Ed25519 public key)
  - .tls_chain.pem   (public leaf + identity X.509 certificates; no private material)
  - key_hashes.json  (SHA-256 hex digests of Python 3.x's PKCS#8 PEM encodings)

The Rust test derives the same keys at runtime, asserts byte-for-byte SHA-256 parity
with `key_hashes.json`, and loads the temporary folder through `cashpilot_fleet_tls`.
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519

REPO_ROOT = Path(__file__).resolve().parents[6]
sys.path.insert(0, str(REPO_ROOT))
from app import fleet_tls  # noqa: E402

IDENTITY_LABEL = "cashpilot-fleet-fixture-identity-v1"
LEAF_LABEL = "cashpilot-fleet-fixture-leaf-v1"
SECP256R1_ORDER = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551


def main() -> None:
    out_dir = Path(__file__).resolve().parent

    id_seed = hashlib.sha256(IDENTITY_LABEL.encode("ascii")).digest()
    identity = ed25519.Ed25519PrivateKey.from_private_bytes(id_seed)
    id_pem = identity.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    )

    leaf_hash = hashlib.sha256(LEAF_LABEL.encode("ascii")).digest()
    leaf_scalar = (int.from_bytes(leaf_hash, "big") % (SECP256R1_ORDER - 1)) + 1
    leaf_key = ec.derive_private_key(leaf_scalar, ec.SECP256R1())
    leaf_pem = leaf_key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    )

    ident_cert = fleet_tls.build_identity_cert(identity)
    leaf_cert = fleet_tls.build_leaf_cert(identity, leaf_key)
    chain_pem = (
        leaf_cert.public_bytes(serialization.Encoding.PEM)
        + ident_cert.public_bytes(serialization.Encoding.PEM)
    )
    eid = fleet_tls.endpoint_id(identity.public_key())

    (out_dir / "endpoint_id.txt").write_text(eid + "\n", encoding="ascii")
    (out_dir / ".tls_chain.pem").write_bytes(chain_pem)
    (out_dir / "sha256sums.txt").write_text(
        f"{hashlib.sha256(id_pem).hexdigest()}  identity_pem\n"
        f"{hashlib.sha256(leaf_pem).hexdigest()}  leaf_pem\n",
        encoding="ascii",
    )


if __name__ == "__main__":
    main()

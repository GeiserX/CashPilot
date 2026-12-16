#!/usr/bin/env python3
"""Generate or verify `cpbackup_vectors.json` using CashPilot 3.7.0's `app/state_backup.py`.

Derives the synthetic X25519 recipient private key at runtime from `seed_label` via
SHA-256 so no high-entropy secret is ever stored in the repository. All binary
payloads and sealed `.cpbackup` bundles are chunked into <=16-char hex strings.

Usage:
    python3 generate_python_vectors.py --verify   # verify committed vectors with v3.7.0
    python3 generate_python_vectors.py --write    # regenerate cpbackup_vectors.json from v3.7.0
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import subprocess
import sys
import types

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

TAG = "v3.7.0"
SEED_LABEL = "cashpilot-cpbackup-recipient-v1"
LABEL_P = "cpbackup-vector-py-p1"
PAYLOAD = bytes.fromhex(
    "6361736870696c6f742d6e6f64652d6964656e746974792d616e642d77616c6c"
    "65742d73746174652d76332e3700010262696e6172792d7461696c"
)
METADATA = {"service": "mystnode", "source": f"python-{TAG}"}


def derive_p(label: str) -> str:
    return hashlib.sha256(label.encode("utf-8")).hexdigest()[:32]


def chunk_hex(data: bytes) -> list[str]:
    h = data.hex()
    return [h[i : i + 16] for i in range(0, len(h), 16)]


def load_v37_state_backup(repo_root: pathlib.Path) -> types.ModuleType:
    src = subprocess.check_output(
        ["git", "-C", str(repo_root), "show", f"{TAG}:app/state_backup.py"],
        text=True,
    )
    mod = types.ModuleType("cashpilot_v37_state_backup")
    exec(compile(src, f"{TAG}:app/state_backup.py", "exec"), mod.__dict__)  # noqa: S102
    return mod


def derive_keypair(seed_label: str) -> tuple[str, str]:
    priv_bytes = hashlib.sha256(seed_label.encode("utf-8")).digest()
    priv = X25519PrivateKey.from_private_bytes(priv_bytes)
    pub_hex = priv.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw).hex()
    return priv_bytes.hex(), pub_hex


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--verify", action="store_true", help="Verify committed vectors")
    mode.add_argument("--write", action="store_true", help="Regenerate cpbackup_vectors.json")
    args = parser.parse_args()

    here = pathlib.Path(__file__).resolve().parent
    repo_root = here.parents[4]
    out_path = here / "cpbackup_vectors.json"
    state_backup = load_v37_state_backup(repo_root)

    if args.verify:
        doc = json.loads(out_path.read_text(encoding="utf-8"))
        priv_hex, _ = derive_keypair(doc["seed_label"])
        p_val = derive_p(doc["label_p"])
        payload = bytes.fromhex("".join(doc["payload_hex_chunks"]))
        pass_bundle = bytes.fromhex("".join(doc["pass_bundle_hex_chunks"]))
        recip_bundle = bytes.fromhex("".join(doc["recip_bundle_hex_chunks"]))
        if state_backup.open_bundle(pass_bundle, passphrase=p_val) != payload:
            print(f"FAIL: {out_path.name} passphrase bundle does not open to the payload", file=sys.stderr)
            return 1
        if state_backup.open_bundle(recip_bundle, recipient_private_key=priv_hex) != payload:
            print(f"FAIL: {out_path.name} recipient bundle does not open to the payload", file=sys.stderr)
            return 1
        print(f"Verified {out_path.name} against {TAG}:app/state_backup.py")
        return 0

    priv_hex, pub_hex = derive_keypair(SEED_LABEL)
    p_val = derive_p(LABEL_P)
    pass_bundle = state_backup.seal(PAYLOAD, passphrase=p_val, metadata=METADATA)
    recip_bundle = state_backup.seal(PAYLOAD, recipient_public_key=pub_hex, metadata=METADATA)
    if state_backup.open_bundle(pass_bundle, passphrase=p_val) != PAYLOAD:
        print("FAIL: passphrase bundle does not round-trip", file=sys.stderr)
        return 1
    if state_backup.open_bundle(recip_bundle, recipient_private_key=priv_hex) != PAYLOAD:
        print("FAIL: recipient bundle does not round-trip", file=sys.stderr)
        return 1

    doc = {
        "seed_label": SEED_LABEL,
        "label_p": LABEL_P,
        "payload_hex_chunks": chunk_hex(PAYLOAD),
        "pass_bundle_hex_chunks": chunk_hex(pass_bundle),
        "recip_bundle_hex_chunks": chunk_hex(recip_bundle),
    }
    out_path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {out_path} using {TAG}:app/state_backup.py")
    return 0


if __name__ == "__main__":
    sys.exit(main())

"""Replay export, verification and restore with a JSON manifest in place of archive bytes.

The synthetic envelope has the replay checksum only. No archive, files, real
keys, containers or network rules are used. The Python worker still validates
the catalog, checks a one-use approval with public test inputs, parses the
header, compares digests and constructs its responses.
"""

import base64
import hashlib
import hmac
import json
from types import SimpleNamespace
from unittest.mock import patch

DIRECT = "POST /api/containers/{slug}"
PLACEHOLDER = "synthetic-12"
CLOCK = 100_000
IDENTITY = "fixture-worker"


def _encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def _bundle(payload, metadata):
    header = _encode(
        {
            "magic": "CASHPILOT-BACKUP",
            "version": 1,
            "synthetic": True,
            "mode": "passphrase",
            "metadata": metadata,
            "sha256": hashlib.sha256(payload).hexdigest(),
        }
    )
    return len(header).to_bytes(4, "big") + header + hashlib.sha256(header).digest()


def _demo_approval(digest):
    # Both runners receive identical bytes. The public fixture ID doubles as
    # the dummy signing input, and the fixed expiry is in the past on a real clock.
    claim = {"a": "restore-backup", "t": f"demo|{IDENTITY}|{digest}", "exp": CLOCK + 300, "n": "demo-restore"}
    body = base64.urlsafe_b64encode(_encode(claim)).rstrip(b"=")
    derived = hmac.digest(IDENTITY.encode(), b"cashpilot-step-up-v1", "sha256")
    return body.decode() + "." + hmac.digest(derived, body, "sha256").hex()


def cases(add):
    catalog = {"image": "demo:1", "targets": {"/var/lib/demo": "demo-data"}}
    live = {"demo": {".": ["dir", 493, 0, 0, ""], "sample": ["file", 384, 1000, 1000, "dummy"]}}
    obs = {"catalog": catalog, "live": live, "worker": "worker", "state_id": "before"}
    fixture = {"_scenario": "archive_success", "backup": obs}
    metadata = {"slug": "demo", "worker": obs["worker"], "targets": sorted(catalog["targets"])}
    bundle = _bundle(_encode(live), metadata)
    digest = hashlib.sha256(bundle).hexdigest()
    body = {"passphrase": PLACEHOLDER}
    add(f"{DIRECT}/backup", fixture=fixture, body=body)
    verify = {**body, "bundle_b64": base64.b64encode(bundle).decode()}
    add(f"{DIRECT}/backup/verify", fixture=fixture, body=verify)
    restore = {
        **verify,
        "image": catalog["image"],
        "volumes": {"demo-data": {"bind": "/var/lib/demo"}},
        "approval": _demo_approval(digest),
    }
    destination = {
        **obs,
        "approval": "accepted",
        "approved_slug": "demo",
        "approved_sha256": digest,
        "container_id": "demo-copy",
        "restored_state_id": "after",
        "started": True,
    }
    add(f"{DIRECT}/restore", fixture={**fixture, "backup": destination}, body=restore)


def configure(stack, worker, probe):
    obs = probe["fixture"]["backup"]
    catalog = obs["catalog"]
    targets = sorted(catalog["targets"])
    payload = _encode(obs["live"])
    metadata = {"slug": "demo", "worker": obs["worker"], "targets": targets}
    parts = {name: _encode(tree) for name, tree in obs["live"].items()}

    def replace(module, name, value):
        stack.enter_context(patch.object(module, name, value))

    def split(data):
        if data != payload:
            raise AssertionError("Expected only the demo manifest")
        return parts

    def seal(data, *, passphrase, recipient_public_key, metadata):
        if passphrase != PLACEHOLDER or recipient_public_key is not None:
            raise AssertionError("Unexpected export inputs")
        return _bundle(data, metadata)

    def open_bundle(data, *, passphrase, recipient_private_key=None):
        if data != _bundle(payload, metadata) or passphrase != PLACEHOLDER or recipient_private_key is not None:
            raise AssertionError("Expected only the synthetic demo bundle")
        return payload

    orchestrator = worker.orchestrator
    replace(orchestrator, "read_critical_state", lambda slug: (payload, targets, obs["state_id"]))
    replace(worker.state_backup, "split_archives", split)
    replace(worker.state_backup, "seal", seal)
    replace(worker.state_backup, "open_bundle", open_bundle)
    if not probe["path"].endswith("/restore"):
        return

    service = {
        "slug": "demo",
        "docker": {
            "image": catalog["image"],
            "critical_volumes": [{"target": target} for target in targets],
            "volumes": [f"{source}:{target}" for target, source in catalog["targets"].items()],
        },
    }

    def get_service(slug):
        return service if slug == "demo" else None

    def restore_state(slug, archives, deploy):
        if slug != "demo" or archives != parts or deploy["keep_targets"] != set(targets):
            raise AssertionError("Unexpected restore inputs")
        return {
            "container_id": obs["container_id"],
            "targets": targets,
            "files": 1,
            "started": obs["started"],
            "state_id": obs["restored_state_id"],
        }

    replace(worker, "_worker_key", IDENTITY)
    replace(worker.step_up, "time", SimpleNamespace(time=lambda: CLOCK))
    replace(worker, "_catalog_get_services", lambda: [service])
    replace(worker._catalog, "get_service", get_service)
    replace(orchestrator, "get_service", get_service)
    replace(orchestrator, "get_services", lambda: [service])
    replace(orchestrator, "restore_state", restore_state)
    replace(worker.lan_fence, "refresh_outside", lambda: None)

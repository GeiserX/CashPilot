"""Password step-up: the owner re-enters their password before one sensitive action.

A signed-in session is not enough for an action that can take or destroy
something that cannot be recovered (a wallet, a node identity). A stolen
session cookie, or the ``CASHPILOT_ADMIN_API_KEY`` pasted into some dashboard,
must not be able to do it alone. So such an action asks for the password again,
and the worker that carries it out checks a short-lived approval the UI signs
only after that password check.

Two halves, one module, so the UI and the worker cannot drift apart:

* ``app.deps.require_step_up`` runs on the UI. It checks that the caller is a
  signed-in owner (never an API key: uid 0 has no password to re-enter), counts
  the try against the login rate limit, checks the password and writes an
  audit row.
* :func:`sign` and :func:`check` are the approval the worker verifies. It is an
  HMAC over the action, the target, an expiry and a nonce, keyed with this
  worker's own per-worker key. Only the UI and that worker hold that key: the
  shared fleet key an owner can reveal is not it, and a worker still on the
  shared key accepts no approval at all. :func:`check` refuses an approval that
  has expired, that names another action or target, or that was already used.

How a later feature uses it (backup export, restore, a route switch): pick an
action name, build the target string from what the action touches, call
``await deps.require_step_up(request, password, action=..., target=...)`` in the
UI route, and when a worker carries the action out, send it ``sign(key, action,
target)`` and have the worker call ``check``. This module is stdlib only, so the
worker image (Dockerfile.worker) carries it without any UI module.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
import secrets
import threading
import time
from typing import Any

from app.i18n import t

#: Deploying a service that keeps irreplaceable state (``critical_volumes`` in
#: its YAML) other than as the catalog says: another image, command, env key or
#: mount. Target: :func:`deploy_target` of the exact spec sent to the worker.
ACTION_CUSTOM_IMAGE = "deploy-custom-image"

#: Restoring a backup file into a new container on one worker (issue #741).
#: Target: :func:`restore_target`.
ACTION_RESTORE = "restore-backup"

#: Running a service from the box's own IP after it was routed through a proxy
#: there (app/route_gate.py). Target: the service's slug.
ACTION_LEAVE_ROUTE = "leave-route"

#: Deleting a service's critical volumes (a node identity, a wallet) with the
#: rest of its data, on one worker. Also the delete of a restore that did not
#: finish: the worker deletes every volume of the service there, and the UI
#: cannot see which ones held a working node. Target: :func:`delete_target`;
#: the UI's own audit row names the box by its id instead (``slug|worker_id``).
ACTION_DELETE_CRITICAL = "delete-critical-volumes"

#: Reading a node's wallet seed phrase back from its own file on one worker
#: (app/wallet_seed.py). Target: :func:`reveal_target`.
ACTION_REVEAL_WALLET_SEED = "reveal-wallet-seed"

#: Downloading every device id in the ledger unmasked (Settings > Device ids).
#: The UI checks the password alone: no worker takes part. Target: "device ids".
ACTION_EXPORT_IDENTITIES = "export-device-ids"

#: Showing the credential encryption key once, to copy it into a secret store
#: (Settings > Credential encryption key). The UI checks the password alone.
#: Target: "credential encryption key".
ACTION_REVEAL_ENCRYPTION_KEY = "reveal-encryption-key"

#: Deleting the data folder's copy of that key once the same key comes from
#: outside it. The UI checks the password alone. Target as above.
ACTION_REMOVE_KEY_COPY = "remove-key-copy"

#: Setting the password of an owner account, and making somebody an owner. The
#: UI checks the password alone: no worker takes part. Target: ``user <id>``.
ACTION_SET_OWNER_PASSWORD = "set-owner-password"
ACTION_MAKE_OWNER = "make-owner"

#: The request header that carries an approval on a request with no JSON body
#: (the DELETE of a service with its critical data).
APPROVAL_HEADER = "X-CashPilot-Step-Up"

#: How long an approval stays valid. Long enough for a slow pull before the
#: worker checks it (the check runs before the pull), short enough that one seen
#: in a log is useless soon after. The UI and the worker clocks must agree to
#: within this much.
APPROVAL_TTL_SECONDS = 300

#: An approval claiming to live longer than this is refused whatever its
#: signature: nothing in this codebase mints one that long.
_MAX_TTL_SECONDS = 900

# Domain separation: the approval key is derived from the worker key, never the
# key itself, so an approval can never be replayed as a bearer token or the other
# way round.
_KEY_LABEL = b"cashpilot-step-up-v1"


def deploy_target(slug: str, image: str, command: str | None, env: Any, volumes: Any) -> str:
    """The approval target of one deploy: ``slug|image|sha256`` of its command, env and mounts.

    Binding the whole spec, not just the image, means an approval for one
    container cannot carry a different command, env or mount onto the wallet.
    The UI computes it from the spec it sends and the worker from the spec it
    received, so both normalise the same way: strings only, keys sorted.
    """
    body = {
        "command": command or None,
        "env": {str(k): str(v) for k, v in dict(env or {}).items()},
        "volumes": {
            str(source): {str(k): str(v) for k, v in dict(mount or {}).items()}
            for source, mount in dict(volumes or {}).items()
        },
    }
    digest = hashlib.sha256(json.dumps(body, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    return f"{slug}|{image}|{digest}"


def restore_target(slug: str, worker_client_id: str, bundle_sha256: str) -> str:
    """The approval target of one restore: this service, on this worker, from this exact file.

    The worker recomputes the file's SHA-256 from the bytes it received, so an
    approval for one file cannot carry another one, and one given for one box
    names that box even before its key is checked.
    """
    return f"{slug}|{worker_client_id}|{bundle_sha256}"


def delete_target(slug: str, worker_client_id: str, critical_set: str | None = None) -> str:
    """The approval target of one delete of critical data: this service, on this worker.

    ``critical_set`` is the set of critical volumes the owner reviewed, as the
    worker's refusal named it (orchestrator.critical_set). With it, the
    approval covers those volumes and no other: the worker deletes nothing when
    the critical volumes mounted at the delete differ.
    """
    if critical_set is None:
        return f"{slug}|{worker_client_id}"
    return f"{slug}|{worker_client_id}|{hashlib.sha256(critical_set.encode()).hexdigest()}"


def reveal_target(slug: str, worker_client_id: str) -> str:
    """The approval target of one seed reveal: this service, on this worker."""
    return f"{slug}|{worker_client_id}"


class StepUpError(Exception):
    """An approval that must not be honoured. The message is safe to show."""


def _derive(worker_key: str) -> bytes:
    return hmac.new(worker_key.encode(), _KEY_LABEL, hashlib.sha256).digest()


def _b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def _unb64(text: str) -> bytes:
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def sign(worker_key: str, action: str, target: str, ttl: int = APPROVAL_TTL_SECONDS, now: float | None = None) -> str:
    """An approval for one ``action`` on one ``target``, for the worker holding ``worker_key``."""
    if not worker_key:
        raise StepUpError(t("err.step_up.no_per_worker_key_sign"))
    issued = int(now if now is not None else time.time())
    payload = {"a": action, "t": target, "exp": issued + int(ttl), "n": secrets.token_hex(16)}
    body = _b64(json.dumps(payload, separators=(",", ":"), sort_keys=True).encode())
    mac = hmac.new(_derive(worker_key), body.encode(), hashlib.sha256).hexdigest()
    return f"{body}.{mac}"


# Nonces of approvals already honoured, with their expiry, so one approval
# carries one action. In memory only: a worker restart forgets them, and an
# approval lives minutes, so the window that opens is a restart inside those
# minutes by someone who already saw the approval on the wire.
_used: dict[str, int] = {}
_used_lock = threading.Lock()


def check(worker_key: str | None, token: str | None, action: str, target: str, now: float | None = None) -> None:
    """Raise :class:`StepUpError` unless ``token`` approves ``action`` on ``target`` right now."""
    if not worker_key:
        raise StepUpError(t("err.step_up.worker_still_shared_fleet_key"))
    if not token or not isinstance(token, str) or token.count(".") != 1:
        raise StepUpError(t("err.step_up.password_confirmation_missing_malformed"))
    body, mac = token.split(".")
    expected = hmac.new(_derive(worker_key), body.encode(), hashlib.sha256).hexdigest()
    if not hmac.compare_digest(mac, expected):
        raise StepUpError(t("err.step_up.password_confirmation_not_signed_worker"))
    try:
        payload: Any = json.loads(_unb64(body))
    except (ValueError, UnicodeDecodeError):
        raise StepUpError(t("err.step_up.password_confirmation_malformed")) from None
    if not isinstance(payload, dict):
        raise StepUpError(t("err.step_up.password_confirmation_malformed"))
    current = int(now if now is not None else time.time())
    exp = payload.get("exp")
    if not isinstance(exp, int) or exp <= current:
        raise StepUpError(t("err.step_up.password_confirmation_has_expired_confirm"))
    if exp - current > _MAX_TTL_SECONDS:
        raise StepUpError(t("err.step_up.password_confirmation_claims_too_long"))
    if payload.get("a") != action or payload.get("t") != target:
        raise StepUpError(t("err.step_up.password_confirmation_given_another_action"))
    nonce = payload.get("n")
    if not isinstance(nonce, str) or not nonce:
        raise StepUpError(t("err.step_up.password_confirmation_malformed"))
    with _used_lock:
        for seen in [n for n, until in _used.items() if until <= current]:
            del _used[seen]
        if nonce in _used:
            raise StepUpError(t("err.step_up.password_confirmation_already_used_confirm"))
        _used[nonce] = exp

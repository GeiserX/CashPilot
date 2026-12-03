"""One-time enrollment tokens and the bootstrap command of Add a box.

A new server joins the fleet with a token the owner makes in the dashboard,
not with the shared fleet key (docs/research/fleet-upgrades-and-onboarding.md,
Part B). The dashboard keeps only the token's SHA-256. A token enrols one new
worker id, once, within TOKEN_TTL; the heartbeat that presents it gets that
worker's own key back, exactly as the shared key's enrolment does.

Everything here is pure so the rules can be tested on their own: what a token
looks like, which client ids it may enrol, which field values the command
accepts, and the command itself. The command is pasted into a root shell on
the new server, so every value that reaches it is checked against a narrow
grammar first, and the .env goes through a quoted heredoc that expands nothing.
"""

from __future__ import annotations

import hashlib
import ipaddress
import re
import secrets
from datetime import timedelta
from urllib.parse import urlsplit

from app import cleartext, version

#: Every token starts with this, so the heartbeat can tell one from a key.
TOKEN_PREFIX = "cpe_"
#: How long an unused token may be claimed.
TOKEN_TTL = timedelta(hours=1)
#: Unused, unexpired tokens one dashboard may hold at once.
MAX_LIVE_TOKENS = 20
#: The port the worker image listens on (Dockerfile.worker CMD).
WORKER_PORT = 8081
#: Where the bootstrap takes docker-compose.worker.yml from.
RAW_BASE = "https://raw.githubusercontent.com/GeiserX/CashPilot"

#: The shape app/worker_api.py gives a new worker's client id: uuid4().hex.
#: A token enrols nothing else: not a name, not the legacy name-as-id of an
#: old worker, not the reserved "server" id the dashboard uses for itself.
_CLIENT_ID = re.compile(r"[0-9a-f]{32}")
_NAME = re.compile(r"[A-Za-z0-9._-]{1,64}")
#: A DNS name for the worker URL: labels of letters, digits and hyphens.
_HOSTNAME = re.compile(
    r"(?=.{1,253}$)([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*"
)
_CGNAT = ipaddress.ip_network("100.64.0.0/10")


class InvalidField(ValueError):
    """A wizard field the command will not carry. ``field`` names it for the page."""

    def __init__(self, field: str) -> None:
        super().__init__(field)
        self.field = field


def new_token() -> str:
    return TOKEN_PREFIX + secrets.token_urlsafe(32)


def token_hash(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def looks_like_token(bearer: str) -> bool:
    return bearer.startswith(TOKEN_PREFIX) and len(bearer) > len(TOKEN_PREFIX)


def client_id_ok(cid: str) -> bool:
    return bool(_CLIENT_ID.fullmatch(cid or ""))


def check_name(name: str) -> str:
    name = (name or "").strip()
    if not _NAME.fullmatch(name):
        raise InvalidField("name")
    return name


def check_ui_url(raw: str) -> str:
    """The dashboard URL the new worker will call, as ``scheme://host[:port]``.

    No path, query, fragment or user info: the worker appends /api/... to it, so
    any of them would send the heartbeat somewhere else. Plain http only where
    the worker itself would send its key (app/cleartext.py), and never to a
    loopback address, which on the new server is that server.
    """
    raw = (raw or "").strip().rstrip("/")
    if not raw or any(c.isspace() or c in "'\"`$\\" for c in raw):
        raise InvalidField("ui_url")
    try:
        parts = urlsplit(raw)
        port = parts.port
    except ValueError:
        raise InvalidField("ui_url") from None
    host = parts.hostname or ""
    if (
        parts.scheme not in ("http", "https")
        or not host
        or parts.username is not None
        or parts.password is not None
        or parts.path
        or parts.query
        or parts.fragment
        or "?" in raw
        or "#" in raw
        or (port is not None and not 1 <= port <= 65535)
        or not cleartext.bearer_allowed(raw)
        or _loopback(host)
    ):
        raise InvalidField("ui_url")
    if not (_HOSTNAME.fullmatch(host) or _ip(host) is not None):
        raise InvalidField("ui_url")
    netloc = f"[{host}]" if ":" in host else host
    return f"{parts.scheme}://{netloc}" + (f":{port}" if port is not None else "")


def check_bind_ip(raw: str) -> str:
    """The new server's own private IPv4 address, where its worker API listens.

    Private or Tailscale (100.64.0.0/10) only: the worker API takes
    commands, so it never listens on a public address or on every interface.
    IPv4 because the compose file writes it as ``ADDR:8081:8081``.
    """
    ip = _ip((raw or "").strip())
    if not isinstance(ip, ipaddress.IPv4Address):
        raise InvalidField("address")
    if ip.is_loopback or ip.is_unspecified or ip.is_multicast or ip.is_reserved or ip.is_link_local:
        raise InvalidField("address")
    if not (ip.is_private or ip in _CGNAT):
        raise InvalidField("address")
    return str(ip)


def check_worker_host(raw: str, bind_ip: str) -> str:
    """The host the dashboard uses to reach the worker: the bind IP, or a name for it."""
    host = (raw or "").strip().rstrip(".")
    if not host:
        return bind_ip
    if (
        not _HOSTNAME.fullmatch(host)
        or _ip(host) is not None
        or _loopback(host)
        or not cleartext.cleartext_allowed(host)
    ):
        # A name the dashboard may send its key to over plain http: a private
        # suffix (.lan, .ts.net and the rest) or a single label.
        raise InvalidField("hostname")
    return host


def compose_ref(running: str | None = None) -> str:
    """The git ref whose docker-compose.worker.yml matches this dashboard."""
    value = running if running is not None else version.current()
    return f"v{value.removeprefix('v')}" if version.release_tuple(value) else "main"


def build_command(
    *, token: str, name: str, ui_url: str, bind_ip: str, worker_host: str, managed: bool, ref: str
) -> str:
    """The block the owner pastes on the new server. Every value is pre-checked.

    A subshell with ``set -e``: one failed step stops the rest, and an error
    never closes the owner's own shell. ``mkdir`` without ``-p`` refuses an
    existing folder, so the block never overwrites an install.
    """
    if not looks_like_token(token) or not re.fullmatch(r"[A-Za-z0-9_-]+", token):
        raise InvalidField("token")
    if not re.fullmatch(r"v\d+(\.\d+)*|main", ref):
        raise InvalidField("ref")
    env = [
        f"CASHPILOT_UI_URL={ui_url}",
        f"CASHPILOT_ENROLL_TOKEN={token}",
        f"CASHPILOT_WORKER_NAME={name}",
        f"CASHPILOT_WORKER_URL=http://{worker_host}:{WORKER_PORT}",
        f"CASHPILOT_WORKER_BIND_ADDR={bind_ip}",
    ]
    lines = [
        "(",
        "set -e",
        "mkdir cashpilot-worker",
        "cd cashpilot-worker",
        f"curl -fsSLO {RAW_BASE}/{ref}/docker-compose.worker.yml",
        "cat > .env <<'EOF'",
        *env,
        "EOF",
    ]
    if managed:
        lines.append("printf 'CASHPILOT_COMPOSE_DIR=%s\\n' \"$PWD\" >> .env")
    lines += ["docker compose -f docker-compose.worker.yml up -d", ")"]
    return "\n".join(lines) + "\n"


def _ip(host: str) -> ipaddress.IPv4Address | ipaddress.IPv6Address | None:
    try:
        return ipaddress.ip_address(host)
    except ValueError:
        return None


def _loopback(host: str) -> bool:
    ip = _ip(host)
    return host.lower() == "localhost" or host.lower().endswith(".localhost") or (ip is not None and ip.is_loopback)

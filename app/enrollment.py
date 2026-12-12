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
#: The socket proxy's policy file next to docker-compose.worker.yml
#: (app/socket_policy.py POLICY_FILE; tests/test_enrollment_tokens.py holds them equal).
POLICY_FILE = "cashpilot-socket-policy.yaml"

#: The shape app/worker_api.py gives a new worker's client id: uuid4().hex.
#: A token enrols nothing else: not a name, not the legacy name-as-id of an
#: old worker, not the reserved "server" id the dashboard uses for itself.
_CLIENT_ID = re.compile(r"[0-9a-f]{32}")
_NAME = re.compile(r"[A-Za-z0-9._-]{1,64}")
#: A DNS name for the worker URL: labels of letters, digits and hyphens.
_HOSTNAME = re.compile(
    r"(?=.{1,253}$)([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)*"
)
#: The last label of a name that a URL parser or inet_aton reads as IPv4:
#: 127.1, 2130706433, 0x7f.1 and 0 are all addresses, not names.
_NUMERIC_LABEL = re.compile(r"0x[0-9a-f]*|[0-9]+")
#: 0.0.0.0/8 reaches this host on Linux.
_THIS_NETWORK = ipaddress.ip_network("0.0.0.0/8")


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
    # "%" opens an IPv6 zone, which names an interface of the host that parses
    # it, so it means nothing on the new server and carries free text.
    if not raw or any(c.isspace() or not c.isprintable() or c in "'\"`$\\%" for c in raw):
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
    # The networks the dashboard sends its key to over plain http (10/8,
    # 172.16/12, 192.168/16, 100.64/10). Python's is_private also covers
    # documentation and benchmark ranges, where the worker could never take a command.
    if ip.is_loopback or ip.is_unspecified or ip.is_multicast or ip.is_reserved or ip.is_link_local:
        raise InvalidField("address")
    if not cleartext.cleartext_allowed(str(ip)):
        raise InvalidField("address")
    return str(ip)


def check_worker_host(raw: str, bind_ip: str) -> str:
    """The host the dashboard uses to reach the worker: the bind IP, or a name for it."""
    raw = (raw or "").strip()
    if not raw:
        return bind_ip
    # One trailing dot is the root of a fully qualified name; more is a typo.
    host = raw.removesuffix(".")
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
    value = (running if running is not None else version.current()).strip()
    return f"v{value.removeprefix('v')}" if version.release_tuple(value) else "main"


def build_command(
    *, token: str, name: str, ui_url: str, bind_ip: str, worker_host: str, managed: bool, ref: str
) -> str:
    """The block the owner pastes on the new server. Every value is pre-checked.

    A subshell with ``set -e``: one failed step stops the rest, and an error
    never closes the owner's own shell. The block stops when a worker container
    already runs on the server, and ``mkdir`` without ``-p`` refuses an existing
    folder, so it never overwrites an install. The compose file is downloaded
    before the folder is made, so a failed download leaves nothing behind.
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
        # Compose names the project after the folder, so a worker installed in
        # another cashpilot-worker folder would be recreated with this .env.
        "if docker container inspect cashpilot-worker >/dev/null 2>&1; then",
        "  echo 'CashPilot: a worker already runs on this server.' >&2; exit 1",
        "fi",
    ]
    if managed:
        # The .env line below is unquoted, so $, #, spaces, commas and quotes
        # in the path would change its meaning. Stop before anything is written.
        lines += [
            'case "$PWD" in *[!A-Za-z0-9/._-]*)',
            "  echo 'CashPilot: run this in a folder whose path has only letters, digits and / . _ -' >&2; exit 1;;",
            "esac",
        ]
    lines += [
        # Downloaded before the folder exists, so a failed download leaves
        # nothing behind and the same block runs again. A compose file that
        # reads the proxy's policy from POLICY_FILE gets that file from the
        # same ref; an older one carries the policy inline and has none.
        "tmp=$(mktemp)",
        "pol=$(mktemp)",
        f'curl -fsSL -o "$tmp" {RAW_BASE}/{ref}/docker-compose.worker.yml || {{ rm -f "$tmp" "$pol"; exit 1; }}',
        f'if grep -q "file: ./{POLICY_FILE}" "$tmp"; then',
        f'  curl -fsSL -o "$pol" {RAW_BASE}/{ref}/{POLICY_FILE} || {{ rm -f "$tmp" "$pol"; exit 1; }}',
        "fi",
        'mkdir cashpilot-worker || { rm -f "$tmp" "$pol"; exit 1; }',
        "cd cashpilot-worker",
        'mv "$tmp" docker-compose.worker.yml',
        # The proxy reads the public policy through a bind mount, even when
        # the operator who ran mktemp has a different uid from the proxy.
        f'if [ -s "$pol" ]; then chmod 0644 "$pol"; mv "$pol" {POLICY_FILE}; else rm -f "$pol"; fi',
        # The .env holds the token until the worker claims it: owner only.
        "umask 077",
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
    """Whether ``host`` is, or may be, the server the command runs on, in any spelling."""
    host = host.lower().rstrip(".")
    if host == "localhost" or host.endswith(".localhost"):
        return True
    ip = _ip(host)
    if ip is None:
        return bool(_NUMERIC_LABEL.fullmatch(host.rsplit(".", 1)[-1]))
    if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped is not None:
        ip = ip.ipv4_mapped
    return ip.is_loopback or ip.is_unspecified or (ip.version == 4 and ip in _THIS_NETWORK)

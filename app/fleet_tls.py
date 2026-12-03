"""The UI's fleet identity and its TLS fleet port (docs/fleet-transport.md, step 2a).

Step 2a ships server authentication only. The UI holds an Ed25519 identity key
and a P-256 TLS leaf signed by it, and opens a second listener, the fleet port
(``CASHPILOT_FLEET_PORT``, default 8443). That listener speaks TLS 1.3 only,
sends the chain ``[leaf, identity certificate]``, asks no client for a
certificate and issues no session tickets. It serves exactly the two box routes,
``POST /api/workers/heartbeat`` and ``POST /api/workers/earnings-import``,
through the same app, so their handlers, bearer checks and middleware are the
ones port 8080 runs. Every other path answers 404.

A box or a phone that pins the UI's endpoint id (the 64 hex characters of the
identity public key) can then tell the real UI from anyone else on the path.
Port 8080 keeps serving everything as before, the box routes included.

Failure here never takes the dashboard down. A key file that does not parse
or cannot be read, a data folder that cannot be written, or a port that cannot
be bound closes the fleet port only: the log names the cause and the fix,
and the Fleet page shows it (``status()``).
"""

from __future__ import annotations

import asyncio
import contextlib
import datetime as dt
import logging
import os
import secrets
import socket
import ssl
import sys
from collections.abc import Callable, Collection, Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

logger = logging.getLogger(__name__)

IDENTITY_KEY_FILE = ".identity_key"
TLS_KEY_FILE = ".tls_key"
TLS_CHAIN_FILE = ".tls_chain.pem"

DEFAULT_FLEET_PORT = 8443

#: The only routes the fleet port serves. Both are POST.
FLEET_ROUTES = frozenset({"/api/workers/heartbeat", "/api/workers/earnings-import"})

#: Section 4.1: both certificates share this validity, and nothing checks it.
NOT_BEFORE = dt.datetime(2026, 1, 1, 0, 0, 0, tzinfo=dt.UTC)
NOT_AFTER = dt.datetime(9999, 12, 31, 23, 59, 59, tzinfo=dt.UTC)

SHORT_ID_LEN = 10


class IdentityKeyError(Exception):
    """The identity key file exists but is not an Ed25519 PKCS#8 PEM key."""

    def __init__(self, path: Path, detail: str) -> None:
        super().__init__(f"{path}: {detail}")
        self.path = path
        self.detail = detail


class IdentityKeyUnreadable(Exception):
    """The identity key file exists but this process cannot read it (permissions, owner)."""

    def __init__(self, path: Path, detail: str) -> None:
        super().__init__(f"{path}: {detail}")
        self.path = path
        self.detail = detail


class PinError(Exception):
    """A peer chain failed one of the checks of section 5.2."""


def data_dir() -> Path:
    return Path(os.getenv("CASHPILOT_DATA_DIR", "/data"))


# --------------------------------------------------------------------------
# Endpoint ids (section 3.2)
# --------------------------------------------------------------------------


def endpoint_id(public_key: Ed25519PublicKey) -> str:
    """The 32 raw public key bytes as 64 lowercase hex characters."""
    return public_key.public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw).hex()


def short_id(eid: str) -> str:
    """The first 10 hex characters: for reading only, never for comparing."""
    return eid[:SHORT_ID_LEN]


def parse_endpoint_id(value: str, setting: str = "CASHPILOT_UI_KEY") -> bytes:
    """Section 3.2 parsing: trim, lowercase, exactly 64 hex characters, else refuse."""
    text = (value or "").strip().lower()
    if len(text) != 64 or any(c not in "0123456789abcdef" for c in text):
        raise ValueError(f"{setting} must be the 64 hex characters of an endpoint id")
    return bytes.fromhex(text)


# --------------------------------------------------------------------------
# Files (section 3.3)
# --------------------------------------------------------------------------


def _write_new(path: Path, data: bytes, mode: int, *, replace: bool) -> bool:
    """Write ``data`` to ``path`` through an O_EXCL temporary file, fsync, then rename.

    With ``replace=False`` an existing ``path`` is never touched: the file is
    linked into place, which fails if another start got there first, and the
    function returns False so the caller loads the winner's file.
    """
    folder = path.parent
    tmp = folder / f"{path.name}.{secrets.token_hex(6)}.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    try:
        try:
            os.fchmod(fd, mode)  # the umask (077 in the image) must not narrow 0644
            view = memoryview(data)
            while view:  # os.write may write less than it was given
                view = view[os.write(fd, view) :]
            os.fsync(fd)
        finally:
            os.close(fd)
        if replace:
            os.replace(tmp, path)
            won = True
        else:
            try:
                os.link(tmp, path)
                won = True
            except FileExistsError:
                won = False
            except OSError:
                # A filesystem without hard links: rename, still never over a file.
                won = not path.exists()
                if won:
                    os.rename(tmp, path)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(tmp)
    with contextlib.suppress(OSError):
        dfd = os.open(folder, os.O_RDONLY)
        try:
            os.fsync(dfd)
        finally:
            os.close(dfd)
    return won


def _load_identity_key(path: Path) -> Ed25519PrivateKey:
    try:
        pem = path.read_bytes()
    except OSError as exc:
        # The file is there but not ours to read: say so, and leave it alone.
        raise IdentityKeyUnreadable(path, exc.strerror or str(exc)) from None
    try:
        key = serialization.load_pem_private_key(pem, password=None)
    except (ValueError, TypeError) as exc:
        raise IdentityKeyError(path, f"not a PEM private key ({type(exc).__name__})") from None
    if not isinstance(key, Ed25519PrivateKey):
        raise IdentityKeyError(path, "not an Ed25519 key")
    return key


def load_or_create_identity(folder: Path) -> Ed25519PrivateKey:
    """The identity key, made once at first run and never replaced by this code.

    A file that exists but does not parse raises ``IdentityKeyError``, and one
    that cannot be read raises ``IdentityKeyUnreadable``; either way the file
    stays exactly as it is.
    """
    path = folder / IDENTITY_KEY_FILE
    if path.exists():
        return _load_identity_key(path)
    key = Ed25519PrivateKey.generate()
    pem = key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
    if not _write_new(path, pem, 0o600, replace=False):
        # Another start wrote it between our check and our link: use that one.
        return _load_identity_key(path)
    logger.info("Created this UI's fleet identity key in %s", path)
    return key


# --------------------------------------------------------------------------
# Certificates (section 4)
# --------------------------------------------------------------------------


def _name(eid: str) -> x509.Name:
    return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, eid)])


def _san(eid: str) -> x509.SubjectAlternativeName:
    return x509.SubjectAlternativeName([x509.UniformResourceIdentifier(f"cashpilot://{eid}")])


def identity_serial(public_key: Ed25519PublicKey) -> int:
    raw = public_key.public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    return (int.from_bytes(raw[:16], "big") >> 1) or 1


def build_identity_cert(key: Ed25519PrivateKey) -> x509.Certificate:
    """Section 4.1: self-signed, CA with pathlen 0, keyCertSign only."""
    pub = key.public_key()
    eid = endpoint_id(pub)
    return (
        x509.CertificateBuilder()
        .subject_name(_name(eid))
        .issuer_name(_name(eid))
        .public_key(pub)
        .serial_number(identity_serial(pub))
        .not_valid_before(NOT_BEFORE)
        .not_valid_after(NOT_AFTER)
        .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
        .add_extension(
            x509.KeyUsage(
                digital_signature=False,
                content_commitment=False,
                key_encipherment=False,
                data_encipherment=False,
                key_agreement=False,
                key_cert_sign=True,
                crl_sign=False,
                encipher_only=False,
                decipher_only=False,
            ),
            critical=True,
        )
        .add_extension(x509.SubjectKeyIdentifier.from_public_key(pub), critical=False)
        .add_extension(_san(eid), critical=False)
        .sign(key, None)
    )


def build_leaf_cert(identity: Ed25519PrivateKey, leaf_key: ec.EllipticCurvePrivateKey) -> x509.Certificate:
    """Section 4.2: a P-256 key, signed by the identity key, for TLS only."""
    eid = endpoint_id(identity.public_key())
    leaf_pub = leaf_key.public_key()
    serial = int.from_bytes(secrets.token_bytes(16), "big") or 1
    return (
        x509.CertificateBuilder()
        .subject_name(_name(eid))
        .issuer_name(_name(eid))
        .public_key(leaf_pub)
        .serial_number(serial)
        .not_valid_before(NOT_BEFORE)
        .not_valid_after(NOT_AFTER)
        .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
        .add_extension(
            x509.KeyUsage(
                digital_signature=True,
                content_commitment=False,
                key_encipherment=False,
                data_encipherment=False,
                key_agreement=False,
                key_cert_sign=False,
                crl_sign=False,
                encipher_only=False,
                decipher_only=False,
            ),
            critical=True,
        )
        .add_extension(
            x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH, ExtendedKeyUsageOID.CLIENT_AUTH]),
            critical=False,
        )
        .add_extension(
            x509.AuthorityKeyIdentifier(
                key_identifier=x509.SubjectKeyIdentifier.from_public_key(identity.public_key()).digest,
                authority_cert_issuer=None,
                authority_cert_serial_number=None,
            ),
            critical=False,
        )
        .add_extension(x509.SubjectKeyIdentifier.from_public_key(leaf_pub), critical=False)
        .add_extension(_san(eid), critical=False)
        .sign(identity, None)
    )


def _same_key(a: Any, b: Any) -> bool:
    fmt = (serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo)
    return a.public_bytes(*fmt) == b.public_bytes(*fmt)


def _leaf_matches(identity: Ed25519PrivateKey, key_path: Path, chain_path: Path) -> bool:
    """Do the leaf key and chain on disk belong together and to this identity?"""
    try:
        leaf_key = serialization.load_pem_private_key(key_path.read_bytes(), password=None)
        certs = x509.load_pem_x509_certificates(chain_path.read_bytes())
    except (OSError, ValueError, TypeError):
        return False
    if not isinstance(leaf_key, ec.EllipticCurvePrivateKey) or len(certs) != 2:
        return False
    leaf, ident = certs
    if not _same_key(ident.public_key(), identity.public_key()):
        return False
    if not _same_key(leaf.public_key(), leaf_key.public_key()):
        return False
    try:
        leaf.verify_directly_issued_by(ident)
    except (ValueError, TypeError, InvalidSignature):
        return False
    return True


def ensure_leaf(identity: Ed25519PrivateKey, folder: Path) -> tuple[Path, Path]:
    """The TLS leaf key and chain, made again together when missing or mismatched."""
    key_path = folder / TLS_KEY_FILE
    chain_path = folder / TLS_CHAIN_FILE
    if _leaf_matches(identity, key_path, chain_path):
        return key_path, chain_path
    leaf_key = ec.generate_private_key(ec.SECP256R1())
    leaf = build_leaf_cert(identity, leaf_key)
    ident = build_identity_cert(identity)
    key_pem = leaf_key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    )
    chain_pem = leaf.public_bytes(serialization.Encoding.PEM) + ident.public_bytes(serialization.Encoding.PEM)
    # Key first: a start that stops between the two writes leaves a mismatched
    # pair, which the next start repairs by making both again.
    _write_new(key_path, key_pem, 0o600, replace=True)
    _write_new(chain_path, chain_pem, 0o644, replace=True)
    logger.info("Made a new fleet TLS leaf in %s", chain_path)
    return key_path, chain_path


@dataclass(frozen=True)
class Identity:
    key: Ed25519PrivateKey
    tls_key_path: Path
    tls_chain_path: Path

    @property
    def endpoint_id(self) -> str:
        return endpoint_id(self.key.public_key())


def load_identity(folder: Path | None = None) -> Identity:
    folder = folder or data_dir()
    key = load_or_create_identity(folder)
    key_path, chain_path = ensure_leaf(key, folder)
    return Identity(key, key_path, chain_path)


# --------------------------------------------------------------------------
# Verifying by pin (section 5.2)
# --------------------------------------------------------------------------


def verify_pinned_chain(chain: list[bytes], pinned: Collection[bytes] | Callable[[bytes], bool]) -> str:
    """Checks 1 to 5 of section 5.2 on the DER chain a peer sent. Returns its endpoint id.

    Check 6, that the handshake completed, is the caller's: run this on the
    chain of a connection whose handshake finished.
    """
    if len(chain) != 2:
        raise PinError(f"want 2 certificates, got {len(chain)}")
    try:
        leaf = x509.load_der_x509_certificate(chain[0])
        ident = x509.load_der_x509_certificate(chain[1])
    except ValueError as exc:
        raise PinError(f"certificate does not parse: {exc}") from None
    pub = ident.public_key()
    if not isinstance(pub, Ed25519PublicKey):
        raise PinError("identity certificate key is not Ed25519")
    raw = pub.public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    ok = pinned(raw) if callable(pinned) else raw in pinned
    if not ok:
        raise PinError(f"identity {raw.hex()[:SHORT_ID_LEN]} is not pinned")
    try:
        pub.verify(ident.signature, ident.tbs_certificate_bytes)
    except InvalidSignature:
        raise PinError("identity certificate self-signature does not verify") from None
    try:
        pub.verify(leaf.signature, leaf.tbs_certificate_bytes)
    except InvalidSignature:
        raise PinError("leaf is not signed by the pinned identity") from None
    leaf_pub = leaf.public_key()
    if not isinstance(leaf_pub, ec.EllipticCurvePublicKey) or not isinstance(leaf_pub.curve, ec.SECP256R1):
        raise PinError("leaf key is not P-256")
    return raw.hex()


def pinning_client_context() -> ssl.SSLContext:
    """A client context for a first contact pinned by code (section 7.2, step 2).

    It verifies nothing by itself: the caller runs ``verify_pinned_chain`` on
    ``get_unverified_chain()`` once the handshake completes, and sends nothing
    before that passes.
    """
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    ctx.set_alpn_protocols(["http/1.1"])
    return ctx


# --------------------------------------------------------------------------
# The listener (sections 2, 5.1)
# --------------------------------------------------------------------------


def server_context(identity: Identity) -> ssl.SSLContext:
    """TLS 1.3 only, no session tickets, chain [leaf, identity], no client certificate request."""
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.num_tickets = 0
    ctx.verify_mode = ssl.CERT_NONE
    ctx.set_alpn_protocols(["http/1.1"])
    ctx.load_cert_chain(certfile=str(identity.tls_chain_path), keyfile=str(identity.tls_key_path))
    return ctx


def configured_port() -> int | None:
    """``CASHPILOT_FLEET_PORT``: the port, or None when it is ``off``."""
    raw = os.getenv("CASHPILOT_FLEET_PORT", "").strip().lower()
    if raw == "off":
        return None
    if not raw:
        return DEFAULT_FLEET_PORT
    try:
        port = int(raw)
    except ValueError:
        raise ValueError(f"CASHPILOT_FLEET_PORT must be a port number or off, not {raw!r}") from None
    if not 1 <= port <= 65535:
        raise ValueError(f"CASHPILOT_FLEET_PORT must be between 1 and 65535, not {port}")
    return port


def dashboard_host(argv: list[str] | None = None) -> str:
    """The address the dashboard listener was started on, so the fleet port binds the same.

    The image starts uvicorn with ``--host 0.0.0.0`` (Dockerfile CMD), and the
    compose files choose the host side with ``CASHPILOT_BIND_ADDR`` for both
    ports. Outside Docker this reads the same ``--host`` (or ``UVICORN_HOST``),
    and falls back to uvicorn's own default, loopback.
    """
    args = sys.argv if argv is None else argv
    for i, arg in enumerate(args):
        if arg == "--host" and i + 1 < len(args):
            return args[i + 1]
        if arg.startswith("--host="):
            return arg.split("=", 1)[1]
    return os.getenv("UVICORN_HOST", "").strip() or "127.0.0.1"


_NOT_FOUND = b'{"detail":"Not Found"}'


class FleetApp:
    """ASGI wrapper: the two box routes go to the real app, everything else is 404."""

    def __init__(self, app: Any) -> None:
        self.app = app

    async def __call__(self, scope: dict, receive: Any, send: Any) -> None:
        if scope["type"] == "http" and scope.get("method") == "POST" and scope.get("path") in FLEET_ROUTES:

            async def send_without_hsts(message: dict) -> None:
                # The app sets HSTS on https requests. A browser never belongs on
                # this port, and HSTS for the host would also force its 8080.
                if message["type"] == "http.response.start":
                    message = dict(message)
                    message["headers"] = [
                        (k, v) for k, v in message.get("headers", []) if k.lower() != b"strict-transport-security"
                    ]
                await send(message)

            await self.app(scope, receive, send_without_hsts)
            return
        if scope["type"] == "http":
            await send(
                {
                    "type": "http.response.start",
                    "status": 404,
                    "headers": [(b"content-type", b"application/json"), (b"content-length", b"%d" % len(_NOT_FOUND))],
                }
            )
            await send({"type": "http.response.body", "body": _NOT_FOUND})
            return
        if scope["type"] == "websocket":
            await send({"type": "websocket.close", "code": 1008})


# What the Fleet page shows. ``state`` is one of: not_started, off, running,
# broken_key, unreadable, unwritable, listener_failed.
_status: dict[str, Any] = {"state": "not_started"}


def status() -> dict[str, Any]:
    """The fleet identity and port, for the Fleet page."""
    out = dict(_status)
    eid = out.get("endpoint_id")
    out["short"] = short_id(eid) if eid else None
    return out


def _set_status(**fields: Any) -> None:
    _status.clear()
    _status.update(fields)


def _quiet_http_protocol() -> type:
    """uvicorn's own HTTP protocol, with no access log on the fleet port.

    ``uvicorn.Config(access_log=False)`` would do it by emptying the global
    ``uvicorn.access`` logger, which also silences the dashboard's access log.
    uvicorn's protocols decide per connection from that logger's handlers, so
    this one simply decides no.
    """
    from uvicorn.protocols.http.auto import AutoHTTPProtocol

    class _NoAccessLog(AutoHTTPProtocol):
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            super().__init__(*args, **kwargs)
            self.access_log = False

    return _NoAccessLog


def _make_server_class() -> type:
    import uvicorn

    class _FleetServer(uvicorn.Server):
        """A uvicorn server that leaves the process's signals to the dashboard server.

        The dashboard's own uvicorn owns SIGTERM and SIGINT. This one is
        stopped from the app's lifespan shutdown instead.
        """

        @contextlib.contextmanager
        def capture_signals(self) -> Iterator[None]:
            yield

    return _FleetServer


class FleetListener:
    """The fleet port, run as a second uvicorn server on the app's own event loop."""

    def __init__(self, app: Any, *, host: str | None = None, port: int | None = None, folder: Path | None = None):
        self.app = app
        self.host = host
        self.port = port
        self.folder = folder
        self.server: Any = None
        self.task: asyncio.Task | None = None
        self.bound_port: int | None = None

    async def start(self) -> None:
        """Open the fleet port. Never raises: a failure closes this port only."""
        try:
            await self._start()
        except Exception as exc:  # noqa: BLE001 - the dashboard must keep running
            logger.error("The fleet port did not open: %s. The dashboard keeps working on its own port.", exc)
            _set_status(state="listener_failed", port=self.port, error=str(exc), endpoint_id=_status.get("endpoint_id"))

    async def _start(self) -> None:
        if self.port is None:
            try:
                port = configured_port()
            except ValueError as exc:
                _set_status(state="listener_failed", port=None, error=str(exc))
                logger.error("%s. The fleet port stays closed.", exc)
                return
            if port is None:
                _set_status(state="off")
                logger.info("The fleet port is off (CASHPILOT_FLEET_PORT=off).")
                return
            self.port = port
        folder = self.folder or data_dir()
        try:
            identity = load_identity(folder)
        except IdentityKeyError as exc:
            _set_status(state="broken_key", port=self.port, path=str(exc.path), error=exc.detail)
            logger.error(
                "The fleet port stays closed: %s is not a valid identity key (%s). Restore it from your "
                "backup, or delete it and restart to make a new key; with a new key, every box or phone "
                "that checks this UI's key must be given the new one. CashPilot never replaces this file "
                "by itself.",
                exc.path,
                exc.detail,
            )
            return
        except IdentityKeyUnreadable as exc:
            _set_status(state="unreadable", port=self.port, path=str(exc.path), error=exc.detail)
            logger.error(
                "The fleet port stays closed: cannot read the identity key %s (%s). Fix the file's owner "
                "or permissions so CashPilot can read it, then restart. CashPilot never replaces this file "
                "by itself.",
                exc.path,
                exc.detail,
            )
            return
        except OSError as exc:
            _set_status(state="unwritable", port=self.port, path=str(folder), error=exc.strerror or str(exc))
            logger.error("The fleet port stays closed: could not write the fleet identity in %s: %s", folder, exc)
            return
        eid = identity.endpoint_id
        host = self.host or dashboard_host()
        try:
            ctx = server_context(identity)
            family = socket.AF_INET6 if ":" in host else socket.AF_INET
            sock = socket.create_server((host, self.port), family=family)
        except (OSError, ssl.SSLError) as exc:
            _set_status(state="listener_failed", port=self.port, error=str(exc), endpoint_id=eid)
            logger.error(
                "The fleet port %s:%s did not open: %s. The dashboard keeps working on its own port.",
                host,
                self.port,
                exc,
            )
            return
        self.bound_port = sock.getsockname()[1]

        import uvicorn

        config = uvicorn.Config(
            FleetApp(self.app),
            lifespan="off",
            log_config=None,  # the dashboard's uvicorn configured logging; leave it be
            http=_quiet_http_protocol(),
            ssl_context_factory=lambda _config, _default: ctx,
            timeout_graceful_shutdown=5,
        )
        self.server = _make_server_class()(config)
        self.task = asyncio.create_task(self._serve(sock, eid), name="fleet-port")
        for _ in range(500):  # up to 5 s; startup with a bound socket takes one loop turn
            if self.server.started or self.task.done():
                break
            await asyncio.sleep(0.01)
        if self.server.started:
            _set_status(state="running", port=self.bound_port, endpoint_id=eid)
            logger.info(
                "Fleet port open: https://%s:%s (TLS 1.3). This UI's key (CASHPILOT_UI_KEY): %s",
                host,
                self.bound_port,
                eid,
            )

    async def _serve(self, sock: socket.socket, eid: str) -> None:
        try:
            await self.server.serve(sockets=[sock])
        except (Exception, SystemExit) as exc:  # noqa: BLE001 - uvicorn exits the process on startup errors
            _set_status(state="listener_failed", port=self.port, error=str(exc) or type(exc).__name__, endpoint_id=eid)
            logger.error("The fleet port stopped: %s. The dashboard keeps working on its own port.", exc)
        finally:
            with contextlib.suppress(OSError):
                sock.close()

    async def stop(self) -> None:
        if self.server is None or self.task is None:
            return
        self.server.should_exit = True
        try:
            await asyncio.wait_for(asyncio.shield(self.task), timeout=10)
        except TimeoutError:
            self.task.cancel()
            with contextlib.suppress(BaseException):
                await self.task

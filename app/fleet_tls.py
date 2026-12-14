"""The UI's fleet identity and its TLS fleet port (docs/fleet-transport.md, step 2a).

Step 2a ships server authentication only. The UI holds an Ed25519 identity key
and a P-256 TLS leaf signed by it, and opens a second listener, the fleet port
(``CASHPILOT_FLEET_PORT``, default 8443). That listener speaks TLS 1.3 only,
sends the chain ``[leaf, identity certificate]``, asks no client for a
certificate and issues no session tickets. It serves exactly the two box routes,
``POST /api/workers/heartbeat`` and ``POST /api/workers/earnings-import``,
through the same app, so their handlers, bearer checks and middleware are the
ones port 8080 runs. Every other path answers 404.

No box or phone checks the key in step 2a. Once they pin the UI's endpoint id
(the 64 hex characters of the identity public key), in step 2b and the Android
app, they can tell the real UI from anyone else on the path.
Port 8080 keeps serving everything as before, the box routes included.

Failure here never takes the dashboard down. A key file that does not parse,
cannot be read or is readable by others and cannot be made 0600, a data folder
that cannot be written, a port that cannot be bound or is the dashboard's own,
a setup that hangs, a lock another process holds too long, or a fleet server
that stops closes the fleet port only:
the log names the cause and the fix, and the Fleet page shows it (``status()``).
"""

from __future__ import annotations

import asyncio
import contextlib
import datetime as dt
import errno
import ipaddress
import logging
import os
import secrets
import socket
import ssl
import sys
import threading
import time
from collections.abc import Callable, Collection, Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

try:
    import fcntl
except ImportError:  # pragma: no cover - Windows has no flock; the image is Linux
    fcntl = None  # type: ignore[assignment]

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
#: Held with flock while one process reads, makes or loads the files above, so
#: two starts on one /data never both publish an identity or mix two leaves.
LOCK_FILE = ".fleet_tls.lock"

DEFAULT_FLEET_PORT = 8443

#: The only routes the fleet port serves. Both are POST.
FLEET_ROUTES = frozenset({"/api/workers/heartbeat", "/api/workers/earnings-import"})

#: Section 4.1: both certificates share this validity, and nothing checks it.
NOT_BEFORE = dt.datetime(2026, 1, 1, 0, 0, 0, tzinfo=dt.UTC)
NOT_AFTER = dt.datetime(9999, 12, 31, 23, 59, 59, tzinfo=dt.UTC)

SHORT_ID_LEN = 10

#: How long the lifespan waits for the key files, the certificate and the bind
#: (run in a thread), and then for the fleet server to start. Past either, the
#: fleet port is listener_failed and the dashboard starts anyway.
SETUP_TIMEOUT = 10.0
STARTUP_TIMEOUT = 5.0

#: How long a start waits for the folder lock while another process holds it.
#: Shorter than SETUP_TIMEOUT, so a stuck holder ends as its own clear failure
#: that names the lock and the fix, after a short wait, instead of using the
#: whole setup timeout and reporting only that the setup was slow.
LOCK_TIMEOUT = 5.0
LOCK_POLL = 0.05

#: How long the fleet server, once it stops for any reason, waits for requests
#: still in the app (an earnings import still writing) before it cancels them.
#: ``stop()`` waits for this drain, so the lifespan never closes the database
#: under a request that is still running.
DRAIN_TIMEOUT = 2.0
#: How long the drain then waits for the cancelled requests to finish their
#: own cleanup before it gives up on them with a warning.
CANCEL_TIMEOUT = 1.0
#: How long ``stop()`` waits for the fleet server to shut down before it
#: cancels it. The drain is still waited for, within its own bounds, so
#: ``stop()`` takes at most STOP_TIMEOUT + DRAIN_TIMEOUT + CANCEL_TIMEOUT:
#: 8 s. Keep it there. Docker kills the container 10 s after it asks it to
#: stop (no stop_grace_period in the compose files), and the lifespan still
#: closes the scheduler and the database after this.
STOP_TIMEOUT = 5.0
#: uvicorn's own grace period for the fleet server, a little below
#: STOP_TIMEOUT: on a plain stop uvicorn cancels what is left and returns by
#: itself, and ``stop()`` cancels the server only when that path hangs.
GRACEFUL_TIMEOUT = 4

#: Directory fsync errors that only mean "this filesystem does not do that".
_FSYNC_UNSUPPORTED = frozenset({errno.EINVAL, errno.ENOTSUP, errno.EOPNOTSUPP})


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


class IdentityKeyExposed(Exception):
    """The identity key file is readable by other users, and this process cannot make it 0600."""

    def __init__(self, path: Path, detail: str) -> None:
        super().__init__(f"{path}: {detail}")
        self.path = path
        self.detail = detail


class FolderLockBusy(Exception):
    """Another process held the folder lock for longer than LOCK_TIMEOUT.

    Not an OSError on purpose: a held lock is not an unusable lock file, so it
    must never take the "continue without the lock" path. The fleet port stays
    closed instead.
    """

    def __init__(self, path: Path, waited: float) -> None:
        super().__init__(
            f"another process has held its lock file {path} for over {waited:g} s. "
            "Stop any other CashPilotClub that uses this data folder, then restart CashPilotClub"
        )
        self.path = path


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


@contextlib.contextmanager
def _folder_lock(folder: Path) -> Iterator[OSError | None]:
    """Hold an exclusive flock on ``folder/.fleet_tls.lock`` (0600) for the block.

    Yields None while the lock is held. When the lock file cannot be opened or
    locked (a read-only /data, a stale lock file of another user), it yields
    that error instead and holds nothing: the caller may then only read files
    and publish an identity through a hard link, which never replaces a file.
    When another process holds the lock for longer than ``LOCK_TIMEOUT``, it
    raises ``FolderLockBusy``, so the fleet port closes with a message that
    names the lock, instead of the setup timing out with no cause.
    flock belongs to the open file, so two opens contend even in one process.
    """
    fd: int | None = None
    error: OSError | None = None
    try:
        if fcntl is None:
            raise OSError(errno.ENOTSUP, "file locks are not supported here")
        fd = os.open(folder / LOCK_FILE, os.O_RDWR | os.O_CREAT, 0o600)
        deadline = time.monotonic() + LOCK_TIMEOUT
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:  # held by another open file
                # Never sleep past the deadline, and never try again once it
                # passed: a lock taken after LOCK_TIMEOUT is a wait without bound.
                remaining = deadline - time.monotonic()
                if remaining > 0:
                    time.sleep(min(LOCK_POLL, remaining))
                if time.monotonic() >= deadline:
                    os.close(fd)
                    fd = None
                    raise FolderLockBusy(folder / LOCK_FILE, LOCK_TIMEOUT) from None
    except OSError as exc:
        if fd is not None:
            os.close(fd)
            fd = None
        error = exc
        logger.warning("Could not lock %s (%s); the fleet files are only read or linked", folder / LOCK_FILE, exc)
    try:
        yield error
    finally:
        if fd is not None:
            os.close(fd)  # closing the file releases the lock


def _fsync_dir(folder: Path) -> None:
    """fsync the folder so a rename survives a crash. Only "not supported" is ignored."""
    if sys.platform == "win32":  # pragma: no cover - a folder cannot be opened for fsync there
        return
    try:
        dfd = os.open(folder, os.O_RDONLY)
    except OSError as exc:
        if exc.errno in _FSYNC_UNSUPPORTED:
            return
        raise
    try:
        os.fsync(dfd)
    except OSError as exc:
        if exc.errno not in _FSYNC_UNSUPPORTED:
            raise
    finally:
        os.close(dfd)


def _write_all(fd: int, data: bytes) -> None:
    view = memoryview(data)
    while view:  # os.write may write less than it was given
        view = view[os.write(fd, view) :]


def _create_exclusive(path: Path, data: bytes, mode: int) -> bool:
    """Create ``path`` with O_EXCL and write ``data`` into it. False when any file is already there."""
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    except FileExistsError:
        return False
    try:
        try:
            os.fchmod(fd, mode)
            _write_all(fd, data)
            os.fsync(fd)
        finally:
            os.close(fd)
    except BaseException:
        # This start made the file and holds the folder lock, so no other start
        # has read it: remove the partial file, or every later start would
        # find a key that does not parse and close the fleet port for good.
        with contextlib.suppress(FileNotFoundError):
            os.unlink(path)
        raise
    return True


def _write_new(path: Path, data: bytes, mode: int, *, replace: bool, locked: bool = True) -> bool:
    """Write ``data`` to ``path`` through an O_EXCL temporary file, fsync, then rename.

    With ``replace=False`` an existing ``path`` is never touched: the file is
    linked into place, which fails if another start got there first, and the
    function returns False so the caller loads the winner's file. When the
    link fails for another reason (a filesystem without hard links), the final
    name is created with O_EXCL and written in place, which also fails if any
    file is there, so it never replaces one either. A reader could see that
    file before it is whole, so only a start holding the folder lock does
    this (every locked reader waits for it); with ``locked=False`` it refuses.
    A failed write removes the partial file again. Only a crash during that
    write leaves a key that does not parse, which no start ever used: it closes
    the fleet port as a broken key, and deleting it is safe.
    """
    folder = path.parent
    tmp = folder / f"{path.name}.{secrets.token_hex(6)}.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    try:
        try:
            os.fchmod(fd, mode)  # the umask (077 in the image) must not narrow 0644
            _write_all(fd, data)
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
                # No hard links here. Never check-then-rename: rename replaces
                # a key another start may have published in between.
                if not locked:
                    raise
                won = _create_exclusive(path, data, mode)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(tmp)
    _fsync_dir(folder)
    return won


def _make_private(path: Path) -> bool:
    """A key file group or others can read is set to 0600. False when that cannot be done.

    Only the file's owner (or root) may chmod it; a file of another user, or
    one on a read-only filesystem, stays as it is.
    """
    st = os.stat(path)
    if not st.st_mode & 0o077:
        return True
    euid = os.geteuid()
    if st.st_uid != euid and euid != 0:
        return False
    try:
        os.chmod(path, 0o600)
    except OSError:
        return False
    logger.warning("%s was readable by other users (mode %03o); set it to 0600", path, st.st_mode & 0o777)
    return True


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
    try:
        private = _make_private(path)
        st = os.stat(path)
    except OSError as exc:
        raise IdentityKeyUnreadable(path, exc.strerror or str(exc)) from None
    if not private:
        raise IdentityKeyExposed(
            path,
            f"mode {st.st_mode & 0o777:03o}, owner uid {st.st_uid}, CashPilotClub runs as uid {os.geteuid()}",
        )
    return key


def load_or_create_identity(folder: Path, *, locked: bool = True) -> Ed25519PrivateKey:
    """The identity key, made once at first run and never replaced by this code.

    A file that exists but does not parse raises ``IdentityKeyError``, one
    that cannot be read raises ``IdentityKeyUnreadable``, and one others can
    read that cannot be made 0600 raises ``IdentityKeyExposed``; in every case
    the key stays exactly as it is. ``locked`` says the caller holds the
    folder lock (``load_identity`` takes it).
    """
    path = folder / IDENTITY_KEY_FILE
    if path.exists():
        return _load_identity_key(path)
    key = Ed25519PrivateKey.generate()
    pem = key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
    if not _write_new(path, pem, 0o600, replace=False, locked=locked):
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
    """Do the leaf key and chain on disk belong together and to this identity?

    The chain must pass the same checks a pinning peer runs on it
    (``verify_pinned_chain``), so a damaged signature is made again here rather
    than refused by every box. A leaf key others can read and this process
    cannot make 0600 does not match either: it is disposable, so it is replaced.
    """
    try:
        if not _make_private(key_path):
            return False
        leaf_key = serialization.load_pem_private_key(key_path.read_bytes(), password=None)
        certs = x509.load_pem_x509_certificates(chain_path.read_bytes())
    except (OSError, ValueError, TypeError):
        return False
    if not isinstance(leaf_key, ec.EllipticCurvePrivateKey) or len(certs) != 2:
        return False
    try:
        verify_pinned_chain(
            [c.public_bytes(serialization.Encoding.DER) for c in certs],
            {identity.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)},
        )
    except PinError:
        return False
    return _same_key(certs[0].public_key(), leaf_key.public_key())


def ensure_leaf(identity: Ed25519PrivateKey, folder: Path, *, locked: bool = True) -> tuple[Path, Path]:
    """The TLS leaf key and chain, made again together when missing or mismatched.

    Without the folder lock (``locked=False``) a matching pair is used but a
    new one is never written, since two starts could mix their two pairs.
    """
    key_path = folder / TLS_KEY_FILE
    chain_path = folder / TLS_CHAIN_FILE
    if _leaf_matches(identity, key_path, chain_path):
        return key_path, chain_path
    if not locked:
        lock = folder / LOCK_FILE
        raise OSError(
            errno.ENOLCK,
            f"the TLS leaf must be made again, which needs the lock file {lock}. "
            f"Fix the owner of {lock} or delete it, then restart CashPilotClub",
        )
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


def _load_identity_locked(folder: Path, lock_error: OSError | None) -> Identity:
    """Call with ``_folder_lock(folder)`` held (or its error, when it could not be taken)."""
    key = load_or_create_identity(folder, locked=lock_error is None)
    key_path, chain_path = ensure_leaf(key, folder, locked=lock_error is None)
    return Identity(key, key_path, chain_path)


def load_identity(folder: Path | None = None) -> Identity:
    folder = folder or data_dir()
    with _folder_lock(folder) as lock_error:
        return _load_identity_locked(folder, lock_error)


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

    The command line is parsed by uvicorn's own click command, so the answer
    is what uvicorn bound: the last ``--host`` wins in either form, and a
    ``--host=...`` that is the value of another option (``--app-dir
    --host=0.0.0.0``) is not taken as a host. Resilient parsing never prints
    or exits; an option left without its value is ignored.
    """
    import uvicorn  # uvicorn.main is the click command the uvicorn CLI runs

    args = sys.argv if argv is None else argv
    ctx = uvicorn.main.make_context("uvicorn", list(args[1:]), resilient_parsing=True)
    return ctx.params["host"]


def dashboard_port(argv: list[str] | None = None) -> int | None:
    """The port the dashboard listener was started on, read like ``dashboard_host``.

    Parsed by uvicorn's own click command, so the last ``--port`` wins in
    either form, a ``--port=...`` that is the value of another option is not
    taken as the port, and ``UVICORN_PORT`` then uvicorn's default 8000 apply
    as in uvicorn. The image CMD passes ``--port 8080``. None only when the
    value is not a number.

    A ``--uds`` or ``--fd`` does not make it None. uvicorn reads an
    ``--env-file`` after its own parse, so a ``UVICORN_UDS`` from that file is
    in the environment when this runs, while uvicorn itself still binds the TCP
    ``--port``. The fleet port binds first, during the lifespan, so it must
    never take that port. The cost: a fleet port equal to a port the dashboard
    does not use (it listens on a socket) is refused too.
    """
    import uvicorn  # uvicorn.main is the click command the uvicorn CLI runs

    args = sys.argv if argv is None else argv
    try:
        ctx = uvicorn.main.make_context("uvicorn", list(args[1:]), resilient_parsing=True)
    except Exception:  # a bad value click cannot convert, e.g. --port abc
        return None
    port = ctx.params.get("port")
    return port if isinstance(port, int) else None


_NOT_FOUND = b'{"detail":"Not Found"}'
_CLOSED = b'{"detail":"The fleet port is closed"}'


#: The request targets the fleet port forwards, byte for byte as they came on
#: the wire. uvicorn's ``path`` is percent-decoded, so ``/api/workers/%68eartbeat``
#: or ``/api%2Fworkers/heartbeat`` would match it; ``raw_path`` does not.
_FLEET_RAW_PATHS = frozenset(route.encode("ascii") for route in FLEET_ROUTES)


class FleetApp:
    """ASGI wrapper: the two box routes go to the real app, everything else is 404.

    A request is forwarded only when it is a POST whose literal path is one of
    the two routes. Any other spelling, method or scope gets the same 404, and
    a websocket is closed before it is accepted (uvicorn answers that with 403).

    Once ``closed`` is set (the fleet server stopped or failed), nothing is
    forwarded: every request gets 503 and its connection is closed. A
    connection that was still in its TLS handshake when the server failed can
    finish it later on any event loop (uvloop and Python 3.12 have no
    ``close_clients``), and it must not reach the app after the Fleet page says
    the port is closed.
    """

    def __init__(self, app: Any) -> None:
        self.app = app
        self.closed = False

    async def __call__(self, scope: dict, receive: Any, send: Any) -> None:
        if self.closed:
            if scope["type"] == "http":
                await send(
                    {
                        "type": "http.response.start",
                        "status": 503,
                        "headers": [
                            (b"content-type", b"application/json"),
                            (b"content-length", b"%d" % len(_CLOSED)),
                            (b"connection", b"close"),
                        ],
                    }
                )
                await send({"type": "http.response.body", "body": _CLOSED})
            elif scope["type"] == "websocket":
                await send({"type": "websocket.close", "code": 1008})
            return
        if (
            scope["type"] == "http"
            and scope.get("method") == "POST"
            and scope.get("raw_path") in _FLEET_RAW_PATHS
            and scope.get("path") in FLEET_ROUTES
        ):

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
# broken_key, unreadable, loose_key, unwritable, listener_failed.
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

        on_started: Callable[[], None] | None = None

        @contextlib.contextmanager
        def capture_signals(self) -> Iterator[None]:
            yield

        async def startup(self, sockets: list[socket.socket] | None = None) -> None:
            await super().startup(sockets=sockets)
            # The one place the fleet port becomes "running": inside the
            # serving task, once uvicorn has its listeners, before anything
            # in that task can fail.
            if self.started and not self.should_exit and self.on_started is not None:
                self.on_started()

    return _FleetServer


class _ListenerError(Exception):
    """The key loaded, but the TLS context or the socket did not: the port stays closed."""

    def __init__(self, eid: str, cause: OSError) -> None:
        super().__init__(str(cause))
        self.eid = eid


def _bind(host: str, port: int) -> list[socket.socket]:
    """The listening sockets of the fleet port, on the addresses the dashboard listens on.

    An IP address binds that one address, as before. A name binds every
    address it resolves to, the way uvicorn binds the dashboard (asyncio's
    ``create_server``): ``localhost`` is ``127.0.0.1`` and ``::1``. With port 0,
    every address gets the port the first one was given.
    """
    try:
        ipaddress.ip_address(host)
    except ValueError:
        pass
    else:
        family = socket.AF_INET6 if ":" in host else socket.AF_INET
        return [socket.create_server((host, port), family=family)]
    socks: list[socket.socket] = []
    seen: set[tuple[int, Any]] = set()
    try:
        for family, kind, proto, _name, addr in socket.getaddrinfo(
            host, port, socket.AF_UNSPEC, socket.SOCK_STREAM, 0, socket.AI_PASSIVE
        ):
            if (family, addr) in seen:
                continue
            seen.add((family, addr))
            try:
                sock = socket.socket(family, kind, proto)
            except OSError:
                continue  # a family this machine has no support for, as asyncio skips it
            socks.append(sock)
            if os.name not in ("nt", "cygwin"):
                sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            if family == socket.AF_INET6:
                # One socket per family, as asyncio does: an IPv6 one must not take IPv4 too.
                sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
            if port == 0 and len(socks) > 1:
                addr = (addr[0], socks[0].getsockname()[1], *addr[2:])
            sock.bind(addr)
            sock.listen()
        if not socks:
            raise OSError(f"{host} resolves to no address this machine can listen on")
    except BaseException:
        _close_sockets(socks)
        raise
    return socks


def _close_sockets(socks: list[socket.socket]) -> None:
    for sock in socks:
        with contextlib.suppress(OSError):
            sock.close()


def _prepare(folder: Path, host: str, port: int) -> tuple[Identity, ssl.SSLContext, list[socket.socket]]:
    """Everything blocking the fleet port needs, run in a thread.

    The key files are read, made or repaired and the certificate loaded under
    the folder lock, so another start cannot replace a file in between.
    """
    with _folder_lock(folder) as lock_error:
        identity = _load_identity_locked(folder, lock_error)
        try:
            ctx = server_context(identity)
        except OSError as exc:  # ssl.SSLError is an OSError
            raise _ListenerError(identity.endpoint_id, exc) from exc
    try:
        socks = _bind(host, port)
    except OSError as exc:
        raise _ListenerError(identity.endpoint_id, exc) from exc
    return identity, ctx, socks


def _prepare_in_thread(folder: Path, host: str, port: int) -> asyncio.Future:
    """Run ``_prepare`` on its own daemon thread and give its result to this loop.

    Not the loop's default executor: the loop waits for that one when it
    closes, up to 300 s, so a setup stuck in an ``fsync`` would hold the
    process exit long after the lifespan gave up on it. Nothing waits for a
    daemon thread.
    """
    loop = asyncio.get_running_loop()
    fut: asyncio.Future = loop.create_future()

    def settle(result: Any, exc: BaseException | None) -> None:
        if fut.done():  # nobody takes the result: it must not keep the port
            if result is not None:
                _close_sockets(result[2])
        elif exc is not None:
            fut.set_exception(exc)
        else:
            fut.set_result(result)

    def run() -> None:
        result, error = None, None
        try:
            result = _prepare(folder, host, port)
        except BaseException as exc:  # noqa: BLE001 - handed to the awaiting task
            error = exc
        try:
            loop.call_soon_threadsafe(settle, result, error)
        except RuntimeError:  # the loop closed meanwhile
            if result is not None:
                _close_sockets(result[2])

    threading.Thread(target=run, name="fleet-port-setup", daemon=True).start()
    return fut


def _close_late_socket(fut: asyncio.Future) -> None:
    """A setup that finished after the lifespan gave up on it must not keep its port."""
    if fut.cancelled() or fut.exception() is not None:
        return
    _close_sockets(fut.result()[2])


class FleetListener:
    """The fleet port, run as a second uvicorn server on the app's own event loop."""

    def __init__(self, app: Any, *, host: str | None = None, port: int | None = None, folder: Path | None = None):
        self.app = app
        self.host = host
        self.port = port
        self.folder = folder
        self.server: Any = None
        self.fleet_app: FleetApp | None = None
        self.task: asyncio.Task | None = None
        self.bound_port: int | None = None
        self.stopping = False
        self.drain: asyncio.Task | None = None
        self._stop_task: asyncio.Task | None = None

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
        dash = dashboard_port()
        if self.port and self.port == dash:
            # Opened first, the fleet port would take the dashboard's own port,
            # and the dashboard would then fail to bind and exit.
            error = (
                f"CASHPILOT_FLEET_PORT is {self.port}, the dashboard's own port ({dash}); "
                "set CASHPILOT_FLEET_PORT to another port"
            )
            _set_status(state="listener_failed", port=self.port, error=error)
            logger.error("%s. The fleet port stays closed and the dashboard keeps its port.", error)
            return
        folder = self.folder or data_dir()
        host = self.host or dashboard_host()
        fut = _prepare_in_thread(folder, host, self.port)
        try:
            identity, ctx, socks = await asyncio.wait_for(asyncio.shield(fut), SETUP_TIMEOUT)
        except TimeoutError:
            fut.add_done_callback(_close_late_socket)
            error = f"its key files, certificate and socket were not ready within {SETUP_TIMEOUT:g} s"
            _set_status(state="listener_failed", port=self.port, error=error)
            logger.error("The fleet port did not open: %s. The dashboard keeps working on its own port.", error)
            return
        except FolderLockBusy as exc:
            _set_status(state="listener_failed", port=self.port, error=str(exc))
            logger.error("The fleet port stays closed: %s. The dashboard keeps working on its own port.", exc)
            return
        except IdentityKeyError as exc:
            _set_status(state="broken_key", port=self.port, path=str(exc.path), error=exc.detail)
            logger.error(
                "The fleet port stays closed: %s is not a valid identity key (%s). Restore it from your "
                "backup, or delete it and restart to make a new key; with a new key, every box or phone "
                "that checks this UI's key must be given the new one. CashPilotClub never replaces this file "
                "by itself.",
                exc.path,
                exc.detail,
            )
            return
        except IdentityKeyUnreadable as exc:
            _set_status(state="unreadable", port=self.port, path=str(exc.path), error=exc.detail)
            logger.error(
                "The fleet port stays closed: cannot read the identity key %s (%s). Fix the file's owner "
                "or permissions so CashPilotClub can read it, then restart. CashPilotClub never replaces this file "
                "by itself.",
                exc.path,
                exc.detail,
            )
            return
        except IdentityKeyExposed as exc:
            _set_status(state="loose_key", port=self.port, path=str(exc.path), error=exc.detail)
            logger.error(
                "The fleet port stays closed: other users can read the identity key %s (%s), and CashPilotClub "
                "cannot make it private. Run chmod 600 on it, or chown it to the user CashPilotClub runs as, "
                "then restart. CashPilotClub never replaces this file by itself.",
                exc.path,
                exc.detail,
            )
            return
        except _ListenerError as exc:
            _set_status(state="listener_failed", port=self.port, error=str(exc), endpoint_id=exc.eid)
            logger.error(
                "The fleet port %s:%s did not open: %s. The dashboard keeps working on its own port.",
                host,
                self.port,
                exc,
            )
            return
        except OSError as exc:
            _set_status(state="unwritable", port=self.port, path=str(folder), error=exc.strerror or str(exc))
            logger.error("The fleet port stays closed: could not write the fleet identity in %s: %s", folder, exc)
            return
        eid = identity.endpoint_id
        self.bound_port = socks[0].getsockname()[1]

        try:
            import uvicorn

            self.fleet_app = FleetApp(self.app)
            config = uvicorn.Config(
                self.fleet_app,
                lifespan="off",
                log_config=None,  # the dashboard's uvicorn configured logging; leave it be
                http=_quiet_http_protocol(),
                ssl_context_factory=lambda _config, _default: ctx,
                timeout_graceful_shutdown=GRACEFUL_TIMEOUT,
            )
            self.server = _make_server_class()(config)
            self.server.on_started = lambda: self._on_started(host, eid)
            self.task = asyncio.create_task(self._serve(socks, eid), name="fleet-port")
        except BaseException:
            # The sockets are bound and no serving task owns them yet: close
            # them here, or the port stays taken with nothing serving it.
            self.server = None
            _close_sockets(socks)
            raise
        loop = asyncio.get_running_loop()
        deadline = loop.time() + STARTUP_TIMEOUT
        while not (self.server.started or self.task.done()) and loop.time() < deadline:
            await asyncio.sleep(0.01)
        if not (self.server.started or self.task.done()):
            self.task.cancel()
            await asyncio.gather(self.task, return_exceptions=True)
            error = f"the fleet server did not start within {STARTUP_TIMEOUT:g} s"
            _set_status(state="listener_failed", port=self.bound_port, error=error, endpoint_id=eid)
            logger.error("The fleet port did not open: %s. The dashboard keeps working on its own port.", error)

    def _on_started(self, host: str, eid: str) -> None:
        _set_status(state="running", port=self.bound_port, endpoint_id=eid)
        logger.info(
            "Fleet port open: https://%s:%s (TLS 1.3). This UI's key (CASHPILOT_UI_KEY): %s",
            host,
            self.bound_port,
            eid,
        )

    def _owns_running_status(self) -> bool:
        return _status.get("state") == "running" and _status.get("port") == self.bound_port

    def _close_app(self) -> None:
        if self.fleet_app is not None:
            self.fleet_app.closed = True

    async def _drain_requests(self) -> None:
        """Wait for requests still in the app, cancel the ones that outlive the wait, then close every connection.

        Every way the server ends comes here. uvicorn's own shutdown cancels
        the requests left after its grace period without waiting for them, and
        a failed or cancelled main loop never reaches that shutdown at all.
        The app gate is closed first, so nothing new starts meanwhile, and the
        connections are only closed at the end, so a request that finishes in
        the wait still sends its answer.
        """
        try:
            state = getattr(self.server, "server_state", None)
            running = [task for task in list(getattr(state, "tasks", None) or []) if not task.done()]
            if not running:
                return
            _done, pending = await asyncio.wait(running, timeout=DRAIN_TIMEOUT)
            if pending:
                logger.warning(
                    "Cancelling %d fleet request(s) still running after the fleet port stopped.", len(pending)
                )
                for task in pending:
                    task.cancel()
                _done, still = await asyncio.wait(pending, timeout=CANCEL_TIMEOUT)
                if still:
                    logger.warning(
                        "%d fleet request(s) still running %g s after being cancelled; "
                        "the fleet port stops without them.",
                        len(still),
                        CANCEL_TIMEOUT,
                    )
        finally:
            self._close_connections()

    def _close_connections(self) -> None:
        """Close every transport the fleet server still has, the ones still in their TLS handshake included."""
        for server in getattr(self.server, "servers", None) or []:
            # A connection still in its handshake is in no list below: asyncio
            # 3.13+ closes it here. uvloop and 3.12 cannot, and the closed
            # FleetApp answers it 503 if it ever finishes the handshake.
            if hasattr(server, "close_clients"):
                server.close_clients()
        state = getattr(self.server, "server_state", None)
        for connection in list(getattr(state, "connections", None) or []):
            transport = getattr(connection, "transport", None)
            if transport is not None and not transport.is_closing():
                transport.close()

    async def _serve(self, socks: list[socket.socket], eid: str) -> None:
        """Run the fleet server. This task owns the status from "running" on."""
        try:
            await self.server.serve(sockets=socks)
        except (Exception, SystemExit) as exc:  # noqa: BLE001 - uvicorn exits the process on startup errors
            _set_status(state="listener_failed", port=self.port, error=str(exc) or type(exc).__name__, endpoint_id=eid)
            logger.error("The fleet port stopped: %s. The dashboard keeps working on its own port.", exc)
        finally:
            # First, before any socket is closed: from here on no request
            # reaches the app, whatever connection it comes on.
            self._close_app()
            # A clean return or a cancellation also ends the port: never leave
            # it advertised as running once nothing serves it.
            if self._owns_running_status():
                _set_status(
                    state="listener_failed",
                    port=self.bound_port,
                    error="the fleet server stopped; restart CashPilotClub to open it again",
                    endpoint_id=eid,
                )
                if self.stopping:
                    logger.info("The fleet port closed.")
                else:
                    logger.error("The fleet port stopped. The dashboard keeps working on its own port.")
            # No new connections.
            for server in getattr(self.server, "servers", None) or []:
                server.close()
            _close_sockets(socks)
            # uvicorn shuts its connections down only in its own shutdown,
            # which a failed or cancelled main loop never reaches. Do it the
            # way uvicorn does: an idle keep-alive connection closes now, and
            # one with a request in the app sends that answer, then closes.
            state = getattr(self.server, "server_state", None)
            for connection in list(getattr(state, "connections", None) or []):
                with contextlib.suppress(Exception):
                    connection.shutdown()
            # Then wait for the requests still in the app, on every way out:
            # otherwise stop() returns and the lifespan closes the database
            # under them. Its own task, shielded: when stop() runs out of time
            # and cancels this one, the drain still cancels what is left and
            # closes the connections, and stop() waits for it.
            self.drain = asyncio.ensure_future(self._drain_requests())
            await asyncio.shield(self.drain)

    async def stop(self) -> None:
        """Stop the fleet server, then wait for the drain of its requests still running.

        One stop runs at a time: every call waits for the same stop task, so
        a call made while another one waits cannot be cancelled by that
        other call's cancel of the server. Every wait is shielded: a caller
        that times out or is cancelled while waiting here cancels neither the
        stop, the server task nor the drain, and a later ``stop()`` waits
        again for a drain still running.
        """
        if self.server is None or self.task is None:
            return
        if self._stop_task is None or self._stop_task.done():
            self._stop_task = asyncio.ensure_future(self._stop())
        await asyncio.shield(self._stop_task)

    async def _stop(self) -> None:
        """The one stop: at most STOP_TIMEOUT + DRAIN_TIMEOUT + CANCEL_TIMEOUT in all."""
        loop = asyncio.get_running_loop()
        deadline = loop.time() + STOP_TIMEOUT + DRAIN_TIMEOUT + CANCEL_TIMEOUT
        if not self.task.done():
            self.stopping = True
            self._close_app()
            self.server.should_exit = True
            # asyncio.wait, not wait_for: a stop() after one that ran out of
            # its budget finds the serving task already cancelled, and
            # wait_for would raise its CancelledError to this caller.
            done, _pending = await asyncio.wait([self.task], timeout=STOP_TIMEOUT)
            if not done:
                self.task.cancel()
                # The serving task may take its time to end after the cancel;
                # stop() still keeps to its budget.
                await asyncio.wait([self.task], timeout=max(0.0, deadline - loop.time()))
        if self.drain is not None:
            # Bounded by DRAIN_TIMEOUT and CANCEL_TIMEOUT once it runs, and by
            # what is left of the budget if it started late.
            with contextlib.suppress(Exception):
                await asyncio.wait_for(asyncio.shield(self.drain), timeout=max(0.0, deadline - loop.time()))
        if not self.task.done() or (self.drain is not None and not self.drain.done()):
            logger.warning(
                "The fleet port did not finish stopping within %g s; the shutdown goes on without it.",
                STOP_TIMEOUT + DRAIN_TIMEOUT + CANCEL_TIMEOUT,
            )

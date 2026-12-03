"""The UI's fleet identity and TLS fleet port (docs/fleet-transport.md, step 2a)."""

from __future__ import annotations

import asyncio
import datetime as dt
import hashlib
import http.client
import json
import logging
import os
import ssl
import stat
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
import pytest_asyncio
from cryptography import x509
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

from app import fleet_tls

# ---------------------------------------------------------------------------
# Identity files
# ---------------------------------------------------------------------------


def test_identity_is_made_once_and_reloaded(tmp_path):
    first = fleet_tls.load_identity(tmp_path)
    second = fleet_tls.load_identity(tmp_path)
    assert first.endpoint_id == second.endpoint_id
    assert len(first.endpoint_id) == 64 and first.endpoint_id == first.endpoint_id.lower()
    int(first.endpoint_id, 16)
    key_file = tmp_path / ".identity_key"
    assert key_file.read_bytes().startswith(b"-----BEGIN PRIVATE KEY-----")
    assert stat.S_IMODE(key_file.stat().st_mode) == 0o600
    assert stat.S_IMODE((tmp_path / ".tls_key").stat().st_mode) == 0o600
    assert stat.S_IMODE((tmp_path / ".tls_chain.pem").stat().st_mode) == 0o644
    assert not list(tmp_path.glob("*.tmp")), "a temporary file was left behind"


def test_a_filesystem_without_hard_links_still_gets_a_key(tmp_path, monkeypatch):
    def no_links(*_args, **_kwargs):
        raise PermissionError(1, "Operation not permitted")

    monkeypatch.setattr(fleet_tls.os, "link", no_links)
    first = fleet_tls.load_identity(tmp_path)
    assert fleet_tls.load_identity(tmp_path).endpoint_id == first.endpoint_id
    assert not list(tmp_path.glob("*.tmp"))


def test_the_seed_is_the_rfc8032_seed(tmp_path):
    """The PKCS#8 file holds the 32-byte seed, so iroh can use the same file later."""
    ident = fleet_tls.load_identity(tmp_path)
    key = serialization.load_pem_private_key((tmp_path / ".identity_key").read_bytes(), None)
    seed = key.private_bytes(serialization.Encoding.Raw, serialization.PrivateFormat.Raw, serialization.NoEncryption())
    assert len(seed) == 32
    assert fleet_tls.endpoint_id(Ed25519PrivateKey.from_private_bytes(seed).public_key()) == ident.endpoint_id


@pytest.mark.parametrize(
    "content",
    [
        b"not a key at all\n",
        ec.generate_private_key(ec.SECP256R1()).private_bytes(
            serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
        ),
    ],
    ids=["garbage", "p256-not-ed25519"],
)
def test_a_broken_identity_key_is_refused_and_never_replaced(tmp_path, content):
    key_file = tmp_path / ".identity_key"
    key_file.write_bytes(content)
    with pytest.raises(fleet_tls.IdentityKeyError) as ei:
        fleet_tls.load_identity(tmp_path)
    assert ei.value.path == key_file
    assert key_file.read_bytes() == content
    assert not (tmp_path / ".tls_key").exists()


def test_a_missing_chain_remakes_the_leaf_and_its_key(tmp_path):
    fleet_tls.load_identity(tmp_path)
    old_key = (tmp_path / ".tls_key").read_bytes()
    (tmp_path / ".tls_chain.pem").unlink()
    fleet_tls.load_identity(tmp_path)
    assert (tmp_path / ".tls_chain.pem").exists()
    assert (tmp_path / ".tls_key").read_bytes() != old_key, "both files are made again together"


def test_a_matching_leaf_is_kept(tmp_path):
    fleet_tls.load_identity(tmp_path)
    before = (tmp_path / ".tls_chain.pem").read_bytes(), (tmp_path / ".tls_key").read_bytes()
    fleet_tls.load_identity(tmp_path)
    assert ((tmp_path / ".tls_chain.pem").read_bytes(), (tmp_path / ".tls_key").read_bytes()) == before


def test_a_new_identity_gets_a_new_leaf_signed_by_it(tmp_path):
    old = fleet_tls.load_identity(tmp_path)
    (tmp_path / ".identity_key").unlink()
    new = fleet_tls.load_identity(tmp_path)
    assert new.endpoint_id != old.endpoint_id
    leaf, ident = x509.load_pem_x509_certificates((tmp_path / ".tls_chain.pem").read_bytes())
    new.key.public_key().verify(leaf.signature, leaf.tbs_certificate_bytes)
    assert fleet_tls.endpoint_id(ident.public_key()) == new.endpoint_id


def test_a_leaf_key_stored_without_its_chain_remakes_both(tmp_path):
    fleet_tls.load_identity(tmp_path)
    old_chain = (tmp_path / ".tls_chain.pem").read_bytes()
    stray = ec.generate_private_key(ec.SECP256R1())
    (tmp_path / ".tls_key").write_bytes(
        stray.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
    )
    fleet_tls.load_identity(tmp_path)
    assert (tmp_path / ".tls_chain.pem").read_bytes() != old_chain
    key = serialization.load_pem_private_key((tmp_path / ".tls_key").read_bytes(), None)
    leaf = x509.load_pem_x509_certificates((tmp_path / ".tls_chain.pem").read_bytes())[0]
    assert leaf.public_key().public_numbers() == key.public_key().public_numbers()


# ---------------------------------------------------------------------------
# Certificate fields (sections 4.1 and 4.2)
# ---------------------------------------------------------------------------


def _chain(folder: Path) -> tuple[x509.Certificate, x509.Certificate]:
    leaf, ident = x509.load_pem_x509_certificates((folder / ".tls_chain.pem").read_bytes())
    return leaf, ident


def _sha1_spki_bits(cert: x509.Certificate) -> bytes:
    pub = cert.public_key()
    if isinstance(pub, Ed25519PublicKey):
        bits = pub.public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    else:
        bits = pub.public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
    return hashlib.sha1(bits).digest()  # noqa: S324 - RFC 5280 method 1 is SHA-1


def test_identity_certificate_fields(tmp_path):
    identity = fleet_tls.load_identity(tmp_path)
    eid = identity.endpoint_id
    _, cert = _chain(tmp_path)
    assert cert.version == x509.Version.v3
    raw = bytes.fromhex(eid)
    assert cert.serial_number == (int.from_bytes(raw[:16], "big") >> 1 or 1)
    cn = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, eid)])
    assert cert.subject == cn and cert.issuer == cn
    assert cert.not_valid_before_utc == dt.datetime(2026, 1, 1, tzinfo=dt.UTC)
    assert cert.not_valid_after_utc == dt.datetime(9999, 12, 31, 23, 59, 59, tzinfo=dt.UTC)
    assert isinstance(cert.public_key(), Ed25519PublicKey)
    assert cert.signature_algorithm_oid.dotted_string == "1.3.101.112"
    cert.public_key().verify(cert.signature, cert.tbs_certificate_bytes)
    bc = cert.extensions.get_extension_for_class(x509.BasicConstraints)
    assert bc.critical and bc.value.ca is True and bc.value.path_length == 0
    ku = cert.extensions.get_extension_for_class(x509.KeyUsage)
    assert ku.critical and ku.value.key_cert_sign
    assert not (ku.value.digital_signature or ku.value.crl_sign or ku.value.key_agreement)
    ski = cert.extensions.get_extension_for_class(x509.SubjectKeyIdentifier).value
    assert ski.digest == _sha1_spki_bits(cert)
    san = cert.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
    assert san.get_values_for_type(x509.UniformResourceIdentifier) == [f"cashpilot://{eid}"]


def test_the_identity_certificate_is_deterministic(tmp_path):
    identity = fleet_tls.load_identity(tmp_path)
    a = fleet_tls.build_identity_cert(identity.key).public_bytes(serialization.Encoding.DER)
    b = fleet_tls.build_identity_cert(identity.key).public_bytes(serialization.Encoding.DER)
    assert a == b


def test_leaf_certificate_fields(tmp_path):
    identity = fleet_tls.load_identity(tmp_path)
    eid = identity.endpoint_id
    leaf, ident = _chain(tmp_path)
    assert leaf.version == x509.Version.v3
    assert leaf.serial_number > 0
    cn = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, eid)])
    assert leaf.subject == cn and leaf.issuer == cn
    assert leaf.not_valid_before_utc == ident.not_valid_before_utc
    assert leaf.not_valid_after_utc == ident.not_valid_after_utc
    pub = leaf.public_key()
    assert isinstance(pub, ec.EllipticCurvePublicKey) and isinstance(pub.curve, ec.SECP256R1)
    # Signed by the identity key, with Ed25519.
    assert leaf.signature_algorithm_oid.dotted_string == "1.3.101.112"
    identity.key.public_key().verify(leaf.signature, leaf.tbs_certificate_bytes)
    bc = leaf.extensions.get_extension_for_class(x509.BasicConstraints)
    assert bc.critical and bc.value.ca is False
    ku = leaf.extensions.get_extension_for_class(x509.KeyUsage)
    assert ku.critical and ku.value.digital_signature and not ku.value.key_cert_sign
    eku = leaf.extensions.get_extension_for_class(x509.ExtendedKeyUsage).value
    assert list(eku) == [ExtendedKeyUsageOID.SERVER_AUTH, ExtendedKeyUsageOID.CLIENT_AUTH]
    aki = leaf.extensions.get_extension_for_class(x509.AuthorityKeyIdentifier).value
    assert aki.key_identifier == ident.extensions.get_extension_for_class(x509.SubjectKeyIdentifier).value.digest
    assert aki.authority_cert_issuer is None and aki.authority_cert_serial_number is None
    ski = leaf.extensions.get_extension_for_class(x509.SubjectKeyIdentifier).value
    assert ski.digest == _sha1_spki_bits(leaf)
    san = leaf.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
    assert san.get_values_for_type(x509.UniformResourceIdentifier) == [f"cashpilot://{eid}"]


# ---------------------------------------------------------------------------
# Endpoint ids and the pin check (sections 3.2 and 5.2)
# ---------------------------------------------------------------------------


def test_endpoint_id_parsing():
    good = "AB" * 32
    assert fleet_tls.parse_endpoint_id(f"  {good} ") == bytes.fromhex(good)
    for bad in ("a" * 63, "a" * 65, "g" * 64, "", fleet_tls.short_id("a" * 64)):
        with pytest.raises(ValueError, match="CASHPILOT_UI_KEY"):
            fleet_tls.parse_endpoint_id(bad)


def _ders(folder: Path) -> list[bytes]:
    return [c.public_bytes(serialization.Encoding.DER) for c in _chain(folder)]


def test_pin_check_accepts_the_real_chain(tmp_path):
    identity = fleet_tls.load_identity(tmp_path)
    assert fleet_tls.verify_pinned_chain(_ders(tmp_path), {bytes.fromhex(identity.endpoint_id)}) == identity.endpoint_id


def test_pin_check_refusals(tmp_path):
    a, b = tmp_path / "a", tmp_path / "b"
    a.mkdir()
    b.mkdir()
    ida = fleet_tls.load_identity(a)
    fleet_tls.load_identity(b)
    pin = {bytes.fromhex(ida.endpoint_id)}
    leaf_a, ident_a = _ders(a)
    leaf_b, ident_b = _ders(b)
    cases = {
        "unpinned identity": [leaf_b, ident_b],
        "leaf signed by another key": [leaf_b, ident_a],
        "one certificate": [leaf_a],
        "three certificates": [leaf_a, ident_a, ident_a],
    }
    # A leaf with an Ed25519 key, signed by the pinned identity.
    ed_leaf_key = Ed25519PrivateKey.generate()
    builder = (
        x509.CertificateBuilder()
        .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, ida.endpoint_id)]))
        .issuer_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, ida.endpoint_id)]))
        .public_key(ed_leaf_key.public_key())
        .serial_number(7)
        .not_valid_before(fleet_tls.NOT_BEFORE)
        .not_valid_after(fleet_tls.NOT_AFTER)
    )
    cases["ed25519 leaf"] = [builder.sign(ida.key, None).public_bytes(serialization.Encoding.DER), ident_a]
    # The pinned public key, but an identity certificate signed by someone else.
    forged = (
        x509.CertificateBuilder()
        .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, ida.endpoint_id)]))
        .issuer_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, ida.endpoint_id)]))
        .public_key(ida.key.public_key())
        .serial_number(9)
        .not_valid_before(fleet_tls.NOT_BEFORE)
        .not_valid_after(fleet_tls.NOT_AFTER)
        .sign(Ed25519PrivateKey.generate(), None)
    )
    cases["broken self-signature"] = [leaf_a, forged.public_bytes(serialization.Encoding.DER)]
    for name, chain in cases.items():
        with pytest.raises(fleet_tls.PinError):
            fleet_tls.verify_pinned_chain(chain, pin)
            pytest.fail(f"accepted: {name}")


# ---------------------------------------------------------------------------
# Settings
# ---------------------------------------------------------------------------


def test_fleet_port_setting(monkeypatch):
    monkeypatch.delenv("CASHPILOT_FLEET_PORT", raising=False)
    assert fleet_tls.configured_port() == 8443
    monkeypatch.setenv("CASHPILOT_FLEET_PORT", "9443")
    assert fleet_tls.configured_port() == 9443
    monkeypatch.setenv("CASHPILOT_FLEET_PORT", "off")
    assert fleet_tls.configured_port() is None
    for bad in ("nope", "0", "70000"):
        monkeypatch.setenv("CASHPILOT_FLEET_PORT", bad)
        with pytest.raises(ValueError, match="CASHPILOT_FLEET_PORT"):
            fleet_tls.configured_port()


def test_the_fleet_port_binds_where_the_dashboard_does(monkeypatch):
    monkeypatch.delenv("UVICORN_HOST", raising=False)
    image_cmd = ["uvicorn", "app.main:app", "--host", "0.0.0.0", "--port", "8080", "--no-access-log"]
    assert fleet_tls.dashboard_host(image_cmd) == "0.0.0.0"
    assert fleet_tls.dashboard_host(["uvicorn", "app.main:app", "--host=192.168.1.5"]) == "192.168.1.5"
    assert fleet_tls.dashboard_host(["uvicorn", "app.main:app"]) == "127.0.0.1"
    monkeypatch.setenv("UVICORN_HOST", "10.0.0.2")
    assert fleet_tls.dashboard_host(["uvicorn", "app.main:app"]) == "10.0.0.2"


def test_the_image_starts_the_dashboard_on_all_interfaces():
    """dashboard_host reads the CMD's --host; if the CMD changes, this must follow."""
    dockerfile = (Path(__file__).resolve().parents[1] / "Dockerfile").read_text()
    cmd = next(line for line in dockerfile.splitlines() if line.startswith("CMD "))
    assert fleet_tls.dashboard_host(json.loads(cmd[4:])) == "0.0.0.0"
    assert "EXPOSE 8080 8443" in dockerfile


# ---------------------------------------------------------------------------
# The listener over real TLS
# ---------------------------------------------------------------------------


def _client_ctx(max_version: ssl.TLSVersion | None = None) -> ssl.SSLContext:
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    if max_version is not None:
        ctx.maximum_version = max_version
    return ctx


def _request(port, method, path, body=None, *, ctx=None, pin=None, headers=None):
    """One HTTPS request in a thread. With ``pin``, nothing is sent before the chain passes."""
    conn = http.client.HTTPSConnection("127.0.0.1", port, context=ctx or fleet_tls.pinning_client_context(), timeout=10)
    try:
        conn.connect()
        if pin is not None:
            fleet_tls.verify_pinned_chain(conn.sock.get_unverified_chain(), {pin})
        data = json.dumps(body).encode() if body is not None else None
        hdrs = {"Content-Type": "application/json", **(headers or {})}
        conn.request(method, path, body=data, headers=hdrs)
        resp = conn.getresponse()
        payload = resp.read()
        info = {
            "version": conn.sock.version(),
            "has_ticket": conn.sock.session.has_ticket if conn.sock.session else False,
            "peer_certs": len(conn.sock.get_unverified_chain()),
        }
        return resp.status, {k.lower(): v for k, v in resp.getheaders()}, payload, info
    finally:
        conn.close()


@pytest_asyncio.fixture
async def listener(tmp_path):
    from app.main import app

    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    assert fl.server is not None and fl.server.started, fleet_tls.status()
    try:
        yield fl
    finally:
        await fl.stop()


@pytest.mark.asyncio
async def test_listener_reports_its_identity(listener, tmp_path):
    s = fleet_tls.status()
    assert s["state"] == "running"
    assert s["endpoint_id"] == fleet_tls.load_identity(tmp_path).endpoint_id
    assert s["short"] == s["endpoint_id"][:10]


@pytest.mark.asyncio
async def test_earnings_import_runs_the_real_handler_over_tls13(listener):
    with (
        patch("app.main._authenticate_worker_heartbeat", AsyncMock(return_value="ok")) as auth,
        patch("app.main.database.upsert_earnings_many", AsyncMock(return_value=0)),
    ):
        status, headers, body, info = await asyncio.to_thread(
            _request,
            listener.bound_port,
            "POST",
            "/api/workers/earnings-import",
            {"client_id": "box-1", "readings": []},
            headers={"Authorization": "Bearer box-own-key"},
        )
    assert status == 200, body
    assert json.loads(body) == {"status": "ok", "imported": 0, "skipped": [], "source": "box-1"}
    assert auth.await_count == 1 and auth.await_args.args[1] == "box-1"
    assert info["version"] == "TLSv1.3"
    assert info["peer_certs"] == 2, "the server sends [leaf, identity certificate]"
    # The app's own middleware ran, but HSTS is kept off this port.
    assert headers.get("x-content-type-options") == "nosniff"
    assert "strict-transport-security" not in headers


@pytest.mark.asyncio
async def test_heartbeat_gets_the_same_answer_as_on_the_dashboard_port(listener):
    """Same handler and same bearer check: with no fleet key configured both ports say 503."""
    from fastapi.testclient import TestClient

    from app.main import app

    body = {"name": "box", "client_id": "box-1"}
    with patch("app.main.FLEET_API_KEY", ""):
        status, _, payload, _ = await asyncio.to_thread(
            _request, listener.bound_port, "POST", "/api/workers/heartbeat", body
        )
        direct = TestClient(app).post("/api/workers/heartbeat", json=body)
    assert status == 503
    assert (status, json.loads(payload)) == (direct.status_code, direct.json())


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("method", "path"),
    [
        ("GET", "/"),
        ("GET", "/docs"),
        ("GET", "/openapi.json"),
        ("GET", "/api/health"),
        ("GET", "/static/css/style.css"),
        ("GET", "/api/workers/heartbeat"),
        ("POST", "/api/login"),
        ("POST", "/api/workers/heartbeat/"),
    ],
)
async def test_every_other_path_is_404(listener, method, path):
    status, _, body, _ = await asyncio.to_thread(
        _request, listener.bound_port, method, path, {} if method == "POST" else None
    )
    assert status == 404
    assert json.loads(body) == {"detail": "Not Found"}


@pytest.mark.asyncio
async def test_tls12_is_refused(listener):
    with pytest.raises(ssl.SSLError):
        await asyncio.to_thread(
            _request, listener.bound_port, "GET", "/", ctx=_client_ctx(max_version=ssl.TLSVersion.TLSv1_2)
        )


@pytest.mark.asyncio
async def test_no_session_ticket_is_issued(listener):
    _, _, _, info = await asyncio.to_thread(_request, listener.bound_port, "GET", "/", ctx=_client_ctx())
    assert info["version"] == "TLSv1.3"
    assert info["has_ticket"] is False


@pytest.mark.asyncio
async def test_no_client_certificate_is_requested(listener, tmp_path):
    """Step 2a: the server sends no CertificateRequest, so no box is asked for a certificate.

    A client with no certificate completes the handshake under CERT_OPTIONAL
    too, so that alone proves nothing: the context and the wire are checked.
    """
    assert fleet_tls.server_context(fleet_tls.load_identity(tmp_path)).verify_mode == ssl.CERT_NONE

    seen: list[object] = []
    ctx = _client_ctx()
    # CPython's handshake trace hook: every TLS message, the encrypted TLS 1.3
    # ones included. Only handshake messages the client read are kept.
    ctx._msg_callback = lambda _conn, direction, _v, content_type, msg_type, _data: (
        seen.append(msg_type) if direction == "read" and content_type == ssl._TLSContentType.HANDSHAKE else None
    )
    status, _, _, _ = await asyncio.to_thread(_request, listener.bound_port, "GET", "/", ctx=ctx)
    assert status == 404
    hs = ssl._TLSMessageType  # the names the trace hook reports
    # Positive control: the trace sees the encrypted part of the server's flight.
    assert hs.ENCRYPTED_EXTENSIONS in seen and hs.CERTIFICATE in seen and hs.FINISHED in seen, seen
    assert hs.CERTIFICATE_REQUEST not in seen


@pytest.mark.asyncio
async def test_a_pinning_client_accepts_the_real_ui_and_refuses_another(listener, tmp_path):
    real = bytes.fromhex(fleet_tls.status()["endpoint_id"])
    status, _, _, _ = await asyncio.to_thread(_request, listener.bound_port, "GET", "/", pin=real)
    assert status == 404  # the pin passed, the request went out

    other_dir = tmp_path / "other-ui"
    other_dir.mkdir()
    from app.main import app

    impostor = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=other_dir)
    await impostor.start()
    try:
        with pytest.raises(fleet_tls.PinError, match="not pinned"):
            await asyncio.to_thread(_request, impostor.bound_port, "GET", "/", pin=real)
    finally:
        await impostor.stop()


@pytest.mark.asyncio
async def test_the_chain_passes_openssl_strict_checks(listener, tmp_path):
    """Pinning through the trust store (section 5.2, Python): only the identity certificate as CA."""
    _, ident = _chain(tmp_path)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_REQUIRED
    ctx.verify_flags |= ssl.VERIFY_X509_STRICT
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_verify_locations(cadata=ident.public_bytes(serialization.Encoding.PEM).decode())
    status, _, _, _ = await asyncio.to_thread(_request, listener.bound_port, "GET", "/", ctx=ctx)
    assert status == 404

    other = tmp_path / "other"
    other.mkdir()
    fleet_tls.load_identity(other)
    wrong = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    wrong.check_hostname = False
    wrong.load_verify_locations(cadata=_chain(other)[1].public_bytes(serialization.Encoding.PEM).decode())
    with pytest.raises(ssl.SSLCertVerificationError):
        await asyncio.to_thread(_request, listener.bound_port, "GET", "/", ctx=wrong)


# ---------------------------------------------------------------------------
# Failures close the fleet port only
# ---------------------------------------------------------------------------


@pytest.mark.asyncio
async def test_a_broken_key_closes_the_fleet_port_and_says_why(tmp_path, caplog):
    (tmp_path / ".identity_key").write_bytes(b"garbage")
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()  # never raises
    assert fl.server is None
    s = fleet_tls.status()
    assert s["state"] == "broken_key" and s["path"] == str(tmp_path / ".identity_key")
    assert str(tmp_path / ".identity_key") in caplog.text and "delete it" in caplog.text
    # Step 2a pins nothing on the UI side, so nothing "pairs again": a box that checks the key needs the new one.
    assert "must be given the new one" in caplog.text and "pairs again" not in caplog.text
    assert (tmp_path / ".identity_key").read_bytes() == b"garbage"
    await fl.stop()


@pytest.mark.asyncio
async def test_an_unreadable_key_closes_the_fleet_port_and_names_the_file(tmp_path, caplog):
    """A key file this process cannot read is not a write problem, and it is never replaced."""
    fleet_tls.load_identity(tmp_path)
    key = tmp_path / ".identity_key"
    before = key.read_bytes()
    key.chmod(0)
    try:
        try:
            key.read_bytes()
        except PermissionError:
            pass
        else:
            pytest.skip("this user reads a mode 000 file (running as root)")
        fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path)
        await fl.start()  # never raises
        assert fl.server is None
        s = fleet_tls.status()
        assert s["state"] == "unreadable" and s["path"] == str(key), s
        assert f"cannot read the identity key {key}" in caplog.text
        assert "could not write" not in caplog.text
    finally:
        key.chmod(0o600)
    assert key.read_bytes() == before


def test_a_short_write_still_writes_the_whole_file(tmp_path, monkeypatch):
    """os.write may write fewer bytes than it was given; the key on disk must be whole."""
    real = os

    class ShortWritingOs:
        def __getattr__(self, name):
            return getattr(real, name)

        @staticmethod
        def write(fd, data):
            return real.write(fd, bytes(data[:7]))

    monkeypatch.setattr(fleet_tls, "os", ShortWritingOs())
    made = fleet_tls.load_or_create_identity(tmp_path)
    monkeypatch.undo()
    again = fleet_tls.load_or_create_identity(tmp_path)
    assert fleet_tls.endpoint_id(again.public_key()) == fleet_tls.endpoint_id(made.public_key())


@pytest.mark.asyncio
async def test_the_fleet_port_leaves_the_access_logger_alone(tmp_path):
    """The dashboard's access log keeps its handlers, and the fleet port writes none of its own."""
    from app.main import app

    access = logging.getLogger("uvicorn.access")
    saved = (list(access.handlers), access.propagate, access.level)
    records: list[logging.LogRecord] = []

    class Grab(logging.Handler):
        def emit(self, record):
            records.append(record)

    grab = Grab()
    access.addHandler(grab)
    access.propagate = True
    access.setLevel(logging.INFO)
    try:
        fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
        await fl.start()
        try:
            assert fl.server is not None and fl.server.started, fleet_tls.status()
            assert access.handlers == [*saved[0], grab]
            assert access.propagate is True
            status, _, _, _ = await asyncio.to_thread(_request, fl.bound_port, "GET", "/")
            assert status == 404
        finally:
            await fl.stop()
        assert not records, [r.getMessage() for r in records]
    finally:
        access.removeHandler(grab)
        access.propagate, access.level = saved[1], saved[2]


@pytest.mark.asyncio
async def test_a_busy_port_closes_the_fleet_port_only(listener, tmp_path):
    other = tmp_path / "second"
    other.mkdir()
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=listener.bound_port, folder=other)
    await fl.start()  # never raises
    s = fleet_tls.status()
    assert s["state"] == "listener_failed" and s["endpoint_id"]
    assert fl.server is None
    # The first listener still answers.
    status, _, _, _ = await asyncio.to_thread(_request, listener.bound_port, "GET", "/")
    assert status == 404


@pytest.mark.asyncio
async def test_off_opens_nothing(monkeypatch, tmp_path):
    monkeypatch.setenv("CASHPILOT_FLEET_PORT", "off")
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", folder=tmp_path)
    await fl.start()
    assert fleet_tls.status()["state"] == "off"
    assert not (tmp_path / ".identity_key").exists()


# ---------------------------------------------------------------------------
# The Fleet page
# ---------------------------------------------------------------------------

FLEET = Path(__file__).resolve().parents[1] / "app" / "templates" / "fleet.html"


def _render_identity_block(status: dict) -> str:
    from app import deps

    html = FLEET.read_text(encoding="utf-8")
    start = html.index("{% set fid = fleet_identity() %}")
    end = html.index("</code>", html.index('id="worker-env"', start)) + len("</code>")
    with patch.object(fleet_tls, "status", return_value=status):
        return deps.templates.env.from_string(html[start:end]).render(user={"r": "owner"})


def test_the_page_shows_the_key_and_adds_it_to_the_block():
    eid = "5a2fe1db0c" + "a" * 54
    text = _render_identity_block({"state": "running", "endpoint_id": eid, "short": eid[:10], "port": 8443})
    assert f">{eid[:10]}</code>" in text
    assert f'value="{eid}"' in text, "the full key is there to copy"
    lines = text.split('<code id="worker-env">', 1)[1].splitlines()
    keys = [line.split("=", 1)[0] for line in lines]
    # 2a adds, never removes: the http lines current workers and Desktop parse stay.
    assert keys == [
        "CASHPILOT_UI_URL",
        "CASHPILOT_UI_KEY",
        "CASHPILOT_UI_FLEET_URL",
        "CASHPILOT_API_KEY",
        "CASHPILOT_WORKER_NAME",
    ]
    assert f"CASHPILOT_UI_KEY={eid}" in text
    assert "8443" in text


def test_a_port_that_did_not_open_is_not_offered():
    eid = "5a2fe1db0c" + "a" * 54
    text = _render_identity_block(
        {"state": "listener_failed", "endpoint_id": eid, "short": eid[:10], "port": 8443, "error": "busy"}
    )
    assert "did not open: busy" in text
    assert "report over TLS" not in text
    lines = text.split('<code id="worker-env">', 1)[1].splitlines()
    assert [line.split("=", 1)[0] for line in lines] == [
        "CASHPILOT_UI_URL",
        "CASHPILOT_API_KEY",
        "CASHPILOT_WORKER_NAME",
    ]


def test_an_unreadable_key_is_named_on_the_page():
    text = _render_identity_block(
        {"state": "unreadable", "path": "/data/.identity_key", "error": "Permission denied", "short": None}
    )
    assert "cannot read its key file /data/.identity_key (Permission denied)" in text
    assert "could not write" not in text


def test_a_broken_key_shows_why_and_keeps_the_old_block():
    text = _render_identity_block({"state": "broken_key", "path": "/data/.identity_key", "short": None, "port": 8443})
    assert "/data/.identity_key" in text and "fleet-port-problem" in text
    assert "CASHPILOT_UI_KEY" not in text
    lines = text.split('<code id="worker-env">', 1)[1].splitlines()
    assert [line.split("=", 1)[0] for line in lines] == [
        "CASHPILOT_UI_URL",
        "CASHPILOT_API_KEY",
        "CASHPILOT_WORKER_NAME",
    ]


def test_the_copied_block_carries_the_fleet_lines_after_the_http_url():
    html = FLEET.read_text(encoding="utf-8")
    assert "CASHPILOT_UI_KEY=${_uiKey}\\nCASHPILOT_UI_FLEET_URL=${_fleetUrl}\\n" in html
    assert "`CASHPILOT_UI_URL=${uiUrl}\\n${fleetLines}CASHPILOT_API_KEY=${_apiKey}" in html

"""The UI's fleet identity and TLS fleet port (docs/fleet-transport.md, step 2a)."""

from __future__ import annotations

import asyncio
import contextlib
import contextvars
import datetime as dt
import errno
import hashlib
import http.client
import json
import logging
import os
import re
import selectors
import socket
import ssl
import stat
import subprocess
import sys
import threading
import time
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


def test_the_last_host_flag_wins_as_in_uvicorn(monkeypatch):
    monkeypatch.setenv("UVICORN_HOST", "10.0.0.2")
    twice = ["uvicorn", "app.main:app", "--host", "0.0.0.0", "--host=127.0.0.1"]
    assert fleet_tls.dashboard_host(twice) == "127.0.0.1"
    reversed_forms = ["uvicorn", "app.main:app", "--host=127.0.0.1", "--host", "192.168.1.5"]
    assert fleet_tls.dashboard_host(reversed_forms) == "192.168.1.5"


def test_the_dashboard_host_is_read_as_uvicorn_reads_it(monkeypatch):
    """Only an argument uvicorn takes as --host counts, never the value of another option."""
    monkeypatch.delenv("UVICORN_HOST", raising=False)
    # uvicorn takes "--host=0.0.0.0" as the --app-dir value and binds loopback.
    app_dir = ["uvicorn", "app.main:app", "--host", "127.0.0.1", "--app-dir", "--host=0.0.0.0"]
    assert fleet_tls.dashboard_host(app_dir) == "127.0.0.1"
    # A --host left without its value is not a host; the one before it stands.
    assert fleet_tls.dashboard_host(["uvicorn", "app.main:app", "--host", "0.0.0.0", "--host"]) == "0.0.0.0"
    assert fleet_tls.dashboard_host(["uvicorn", "app.main:app", "--host"]) == "127.0.0.1"
    # The image's own form: python -m uvicorn, so argv[0] is uvicorn's __main__.py.
    module_form = ["/usr/local/lib/python3.12/site-packages/uvicorn/__main__.py", "app.main:app", "--host", "0.0.0.0"]
    assert fleet_tls.dashboard_host(module_form) == "0.0.0.0"
    monkeypatch.setenv("UVICORN_HOST", "10.0.0.2")
    assert fleet_tls.dashboard_host(["uvicorn", "app.main:app", "--host"]) == "10.0.0.2"
    assert fleet_tls.dashboard_host(["uvicorn", "app.main:app", "--app-dir", "--host=0.0.0.0"]) == "10.0.0.2"


def test_the_image_starts_the_dashboard_on_all_interfaces():
    """dashboard_host reads the CMD's --host; if the CMD changes, this must follow."""
    dockerfile = (Path(__file__).resolve().parents[1] / "Dockerfile").read_text()
    cmd = json.loads(next(line for line in dockerfile.splitlines() if line.startswith("CMD "))[4:])
    assert cmd[:3] == ["python", "-m", "uvicorn"], cmd
    # Under python -m, sys.argv is uvicorn's __main__.py followed by the arguments.
    assert fleet_tls.dashboard_host(["uvicorn/__main__.py", *cmd[3:]]) == "0.0.0.0"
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


#: SSLSocket.get_unverified_chain() is Python 3.13+, and pyproject allows 3.12:
#: the tests that read the peer chain skip there, the other wire tests still run.
HAS_CHAIN = hasattr(ssl.SSLSocket, "get_unverified_chain")
needs_chain = pytest.mark.skipif(not HAS_CHAIN, reason="SSLSocket.get_unverified_chain needs Python 3.13+")


def _request(port, method, path, body=None, *, ctx=None, pin=None, headers=None):
    """One HTTPS request in a thread. With ``pin``, nothing is sent before the chain passes."""
    conn = http.client.HTTPSConnection("127.0.0.1", port, context=ctx or fleet_tls.pinning_client_context(), timeout=10)
    try:
        conn.connect()
        if pin is not None:
            if not HAS_CHAIN:
                pytest.skip("SSLSocket.get_unverified_chain needs Python 3.13+")
            fleet_tls.verify_pinned_chain(conn.sock.get_unverified_chain(), {pin})
        data = json.dumps(body).encode() if body is not None else None
        hdrs = {"Content-Type": "application/json", **(headers or {})}
        conn.request(method, path, body=data, headers=hdrs)
        resp = conn.getresponse()
        payload = resp.read()
        info = {
            "version": conn.sock.version(),
            "has_ticket": conn.sock.session.has_ticket if conn.sock.session else False,
            "peer_certs": len(conn.sock.get_unverified_chain()) if HAS_CHAIN else None,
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
    if HAS_CHAIN:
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
        ("GET", "/api/openapi.json"),
        ("GET", "/api/docs"),
        ("GET", "/api/health"),
        ("GET", "/static/css/style.css"),
        ("GET", "/api/workers/heartbeat"),
        ("POST", "/api/login"),
        ("POST", "/api/workers/heartbeat/"),
        # uvicorn percent-decodes ``path``: these aliases decode to a fleet
        # route, and only the literal request target may reach the app.
        ("POST", "/api/workers/%68eartbeat"),
        ("POST", "/api%2Fworkers/heartbeat"),
        ("POST", "/api/workers/earnings%2Dimport"),
        ("POST", "//api/workers/heartbeat"),
        ("POST", "/api/workers//heartbeat"),
        ("OPTIONS", "/api/workers/heartbeat"),
        ("PUT", "/api/workers/earnings-import"),
    ],
)
async def test_every_other_path_is_404(listener, method, path):
    status, _, body, _ = await asyncio.to_thread(
        _request, listener.bound_port, method, path, {} if method == "POST" else None
    )
    assert status == 404
    assert json.loads(body) == {"detail": "Not Found"}


@pytest.mark.asyncio
async def test_head_on_a_fleet_route_is_404(listener):
    status, _, _, _ = await asyncio.to_thread(_request, listener.bound_port, "HEAD", "/api/workers/heartbeat")
    assert status == 404


@pytest.mark.asyncio
async def test_a_query_string_does_not_change_the_route(listener):
    """raw_path is the path without the query, so the literal route still reaches the handler."""
    with patch("app.main.FLEET_API_KEY", ""):
        status, _, _, _ = await asyncio.to_thread(
            _request, listener.bound_port, "POST", "/api/workers/heartbeat?x=1", {"name": "b", "client_id": "b"}
        )
    assert status == 503  # the real handler's answer with no fleet key configured, not the 404


def _asgi_call(scope):
    """Run FleetApp on one scope; return what reached the app and what was sent."""
    reached: list[dict] = []
    sent: list[dict] = []

    async def inner(scope, receive, send):
        reached.append(scope)

    async def receive():
        return {"type": "http.request", "body": b""}

    async def send(message):
        sent.append(message)

    asyncio.run(fleet_tls.FleetApp(inner)(scope, receive, send))
    return reached, sent


def _http_scope(method, path, raw_path):
    return {"type": "http", "method": method, "path": path, "raw_path": raw_path, "headers": []}


def test_fleet_app_forwards_only_the_literal_route():
    reached, _ = _asgi_call(_http_scope("POST", "/api/workers/heartbeat", b"/api/workers/heartbeat"))
    assert len(reached) == 1
    for raw in (b"/api/workers/%68eartbeat", b"/api%2fworkers/heartbeat", b"/api/workers/heartbeat%00"):
        reached, sent = _asgi_call(_http_scope("POST", "/api/workers/heartbeat", raw))
        assert not reached, raw
        assert sent[0]["status"] == 404
    # A server that sends no raw_path gets no route either.
    reached, sent = _asgi_call({"type": "http", "method": "POST", "path": "/api/workers/heartbeat", "headers": []})
    assert not reached and sent[0]["status"] == 404


def test_fleet_app_closes_a_websocket_before_accepting_it():
    """A websocket on a fleet route never reaches the app: closed before accept (uvicorn sends 403)."""
    scope = {
        "type": "websocket",
        "path": "/api/workers/heartbeat",
        "raw_path": b"/api/workers/heartbeat",
        "headers": [],
    }
    reached, sent = _asgi_call(scope)
    assert not reached
    assert [m["type"] for m in sent] == ["websocket.close"]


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


@needs_chain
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
    # Desktop does not check the key: the note must not say that it protects it.
    note = text.split('id="fleet-port-note">', 1)[1].split("</p>", 1)[0]
    assert "once you paired it below" in note and "Desktop does not check this key yet" in note
    assert "so no other machine can pose" not in note


def test_the_page_shows_every_link_state_and_pairs_the_id_it_shows():
    root = Path(__file__).resolve().parent.parent
    run = subprocess.run(
        ["node", "scripts/fleet_link_check.mjs"], cwd=root, capture_output=True, text=True, check=False
    )
    assert run.returncode == 0, run.stdout + run.stderr


def test_a_port_that_did_not_open_is_not_offered():
    eid = "5a2fe1db0c" + "a" * 54
    text = _render_identity_block(
        {"state": "listener_failed", "endpoint_id": eid, "short": eid[:10], "port": 8443, "error": "busy"}
    )
    assert "The fleet port 8443 is closed: busy." in text
    assert "report over TLS" not in text
    lines = text.split('<code id="worker-env">', 1)[1].splitlines()
    assert [line.split("=", 1)[0] for line in lines] == [
        "CASHPILOT_UI_URL",
        "CASHPILOT_API_KEY",
        "CASHPILOT_WORKER_NAME",
    ]


#: A Korean particle written after the port number: with no number it stands alone.
_DETACHED_KO_PARTICLE = re.compile(r"\s(?:이\(가\)|은\(는\)|을\(를\))")
#: Japanese and Chinese put no space between words: one is left where the port was.
_CJK_GAP = re.compile(r"[぀-ヿ一-鿿]\s+[぀-ヿ一-鿿]")


@pytest.mark.parametrize("locale", sorted(f.stem for f in (FLEET.parents[1] / "i18n").glob("*.json")))
def test_a_closed_port_with_no_number_still_reads_well(locale):
    """An invalid CASHPILOT_FLEET_PORT leaves no port number to show.

    The page passes an empty ``{port}`` and folds the double space it leaves.
    A sentence built around the number then kept a detached particle
    (Korean ``포트 이(가)``) or a space where none belongs (``フリートポート は``).
    """
    from app import i18n

    def render() -> str:
        i18n.use(locale)
        return _render_identity_block(
            {"state": "listener_failed", "endpoint_id": None, "short": None, "port": None, "error": "bad value"}
        )

    text = contextvars.copy_context().run(render)
    message = text.split('id="fleet-port-problem">', 1)[1].split("</p>", 1)[0]
    assert "bad value" in message and "{port}" not in message, message
    assert "  " not in message, message
    assert not _DETACHED_KO_PARTICLE.search(message), message
    assert not _CJK_GAP.search(message), message


def test_the_closed_port_check_finds_a_detached_particle_and_a_cjk_gap():
    """The two checks above, shown to fire on the messages they were written for."""
    assert _DETACHED_KO_PARTICLE.search("플릿 포트 이(가) 닫혀 있습니다: bad value.")
    assert _CJK_GAP.search("フリートポート は閉じています: bad value")
    assert _CJK_GAP.search("机群端口 已关闭：bad value")
    assert not _DETACHED_KO_PARTICLE.search("플릿 포트 닫힘: bad value.")
    assert not _CJK_GAP.search("フリートポートは閉じています: bad value")


def test_a_port_that_stopped_after_it_opened_is_not_said_to_have_never_opened():
    """listener_failed also covers a fleet server that ran and then stopped."""
    eid = "5a2fe1db0c" + "a" * 54
    error = "the fleet server stopped; restart CashPilotClub to open it again"
    text = _render_identity_block(
        {"state": "listener_failed", "endpoint_id": eid, "short": eid[:10], "port": 8443, "error": error}
    )
    assert f"The fleet port 8443 is closed: {error}." in text
    assert "did not open" not in text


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


# ---------------------------------------------------------------------------
# The fleet port never takes the dashboard's own port
# ---------------------------------------------------------------------------


def test_dashboard_port_is_read_like_the_dashboard_host(monkeypatch):
    monkeypatch.delenv("UVICORN_PORT", raising=False)
    dockerfile = (Path(__file__).resolve().parents[1] / "Dockerfile").read_text()
    cmd = json.loads(next(line for line in dockerfile.splitlines() if line.startswith("CMD "))[4:])
    assert cmd[:3] == ["python", "-m", "uvicorn"], cmd
    # Under python -m, sys.argv is uvicorn's __main__.py followed by the arguments.
    assert fleet_tls.dashboard_port(["uvicorn/__main__.py", *cmd[3:]]) == 8080
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--port=9000"]) == 9000
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--port", "1", "--port", "2"]) == 2
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app"]) == 8000
    # A socket or descriptor still gives the port: uvicorn may bind TCP anyway.
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--uds", "/tmp/s"]) == 8000
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--uds", "/tmp/s", "--port", "9000"]) == 9000
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--fd", "3"]) == 8000
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--port", "abc"]) is None


def test_the_dashboard_port_is_read_as_uvicorn_reads_it(monkeypatch):
    """Only an argument uvicorn takes as --port counts, never the value of another option."""
    monkeypatch.delenv("UVICORN_PORT", raising=False)
    # uvicorn takes "--port=8443" as the --app-dir value and listens on 8080.
    app_dir = ["uvicorn", "app.main:app", "--port", "8080", "--app-dir", "--port=8443"]
    assert fleet_tls.dashboard_port(app_dir) == 8080
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--port", "8080", "--port"]) == 8080
    monkeypatch.setenv("UVICORN_PORT", "8123")
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app"]) == 8123
    assert fleet_tls.dashboard_port(["uvicorn", "app.main:app", "--port", "8080"]) == 8080


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@pytest.mark.asyncio
async def test_the_dashboard_port_is_refused_as_the_fleet_port(tmp_path, monkeypatch):
    port = _free_port()
    monkeypatch.setattr(fleet_tls.sys, "argv", ["uvicorn", "app.main:app", "--host", "127.0.0.1", "--port", str(port)])
    monkeypatch.setenv("CASHPILOT_FLEET_PORT", str(port))
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", folder=tmp_path)
    await fl.start()
    s = fleet_tls.status()
    assert s["state"] == "listener_failed", s
    assert f"CASHPILOT_FLEET_PORT is {port}, the dashboard's own port ({port})" in s["error"]
    assert fl.server is None
    with socket.socket() as probe:  # nothing holds the port
        probe.bind(("127.0.0.1", port))


@pytest.mark.asyncio
async def test_the_dashboard_port_is_refused_even_with_a_uds_in_the_environment(tmp_path, monkeypatch):
    """uvicorn loads UVICORN_UDS from an --env-file after its own parse and still binds the TCP --port."""
    port = _free_port()
    monkeypatch.setenv("UVICORN_UDS", str(tmp_path / "dash.sock"))
    monkeypatch.setattr(fleet_tls.sys, "argv", ["uvicorn", "app.main:app", "--host", "127.0.0.1", "--port", str(port)])
    monkeypatch.setenv("CASHPILOT_FLEET_PORT", str(port))
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", folder=tmp_path)
    await fl.start()
    try:
        s = fleet_tls.status()
        assert s["state"] == "listener_failed", s
        assert f"CASHPILOT_FLEET_PORT is {port}, the dashboard's own port ({port})" in s["error"]
        assert fl.server is None
    finally:
        await fl.stop()


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX process handling")
def test_a_real_dashboard_still_serves_when_the_fleet_port_names_its_port(tmp_path):
    """The real app under real uvicorn: the fleet port refuses, the dashboard binds and answers."""
    port = _free_port()
    data = tmp_path / "data"
    data.mkdir()
    env = {**os.environ, "CASHPILOT_DATA_DIR": str(data), "CASHPILOT_FLEET_PORT": str(port)}
    env.pop("UVICORN_PORT", None)
    root = Path(__file__).resolve().parents[1]
    cmd = [sys.executable, "-m", "uvicorn", "app.main:app", "--host", "127.0.0.1", "--port", str(port)]
    proc = subprocess.Popen(cmd, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        answer = None
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline and proc.poll() is None:
            try:
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                conn.request("GET", "/api/health")
                answer = conn.getresponse().status
                conn.close()
                break
            except OSError:
                time.sleep(0.2)
        assert proc.poll() is None, "the dashboard exited:\n" + (proc.communicate(timeout=10)[0] or "")
        assert answer in (200, 503), answer  # plain HTTP from the dashboard's own health route
    finally:
        proc.terminate()
        try:
            out = proc.communicate(timeout=20)[0]
        except subprocess.TimeoutExpired:
            proc.kill()
            out = proc.communicate()[0]
    assert "the dashboard's own port" in out, out[-3000:]
    assert "address already in use" not in out.lower(), out[-3000:]


# ---------------------------------------------------------------------------
# Two starts on one data folder
# ---------------------------------------------------------------------------


def _run_competitor(folder: Path, results: dict) -> threading.Thread:
    """Another start on the same folder, in a thread with its own lock file descriptor."""

    def go():
        try:
            identity, ctx, socks = fleet_tls._prepare(folder, "127.0.0.1", 0)
            fleet_tls._close_sockets(socks)
            results["competitor"] = identity.endpoint_id
        except Exception as exc:  # noqa: BLE001 - reported by the test
            results["competitor"] = exc

    t = threading.Thread(target=go)
    t.start()
    t.join(timeout=0.5)  # under the lock it waits here; without it, it finishes
    return t


def _pair_matches(folder: Path, eid: str) -> bool:
    key = serialization.load_pem_private_key((folder / ".identity_key").read_bytes(), None)
    return fleet_tls.endpoint_id(key.public_key()) == eid and fleet_tls._leaf_matches(
        key, folder / ".tls_key", folder / ".tls_chain.pem"
    )


def test_two_starts_without_hard_links_publish_one_identity(tmp_path, monkeypatch):
    """The no-link fallback creates the key in place: another start right then must get the same identity."""

    def no_links(*_a, **_k):
        raise PermissionError(1, "Operation not permitted")

    real_open = os.open
    results: dict = {}
    threads: list[threading.Thread] = []

    def open_with_a_competitor(path, flags, *args, **kwargs):
        if not threads and str(path).endswith(".identity_key") and flags & os.O_EXCL:
            threads.append(_run_competitor(tmp_path, results))  # the first start, as it publishes
        return real_open(path, flags, *args, **kwargs)

    monkeypatch.setattr(fleet_tls.os, "link", no_links)
    monkeypatch.setattr(fleet_tls.os, "open", open_with_a_competitor)
    first = fleet_tls._prepare(tmp_path, "127.0.0.1", 0)
    fleet_tls._close_sockets(first[2])
    threads[0].join(timeout=10)
    assert results["competitor"] == first[0].endpoint_id, "the second start replaced the first one's identity"
    assert _pair_matches(tmp_path, first[0].endpoint_id)


def test_two_starts_never_mix_their_leaves(tmp_path, monkeypatch):
    """A leaf made again by two starts at once: the key and the chain on disk stay one pair."""
    fleet_tls.load_or_create_identity(tmp_path)
    real_replace = os.replace
    results: dict = {}
    threads: list[threading.Thread] = []
    calls: list[str] = []

    def replace_with_a_competitor(src, dst):
        calls.append(str(dst))
        if str(dst).endswith(".tls_chain.pem") and not threads:  # after the key, before the chain
            threads.append(_run_competitor(tmp_path, results))
        real_replace(src, dst)

    monkeypatch.setattr(fleet_tls.os, "replace", replace_with_a_competitor)
    first = fleet_tls._prepare(tmp_path, "127.0.0.1", 0)
    fleet_tls._close_sockets(first[2])
    threads[0].join(timeout=10)
    assert not isinstance(results["competitor"], Exception), results["competitor"]
    assert _pair_matches(tmp_path, first[0].endpoint_id), "the key and chain on disk are from two starts"


def test_the_no_link_fallback_never_replaces_a_key(tmp_path, monkeypatch):
    fleet_tls.load_identity(tmp_path)
    key = tmp_path / ".identity_key"
    before = key.read_bytes()

    def no_links(*_a, **_k):
        raise PermissionError(1, "Operation not permitted")

    monkeypatch.setattr(fleet_tls.os, "link", no_links)
    with fleet_tls._folder_lock(tmp_path) as lock_error:
        assert lock_error is None
        assert fleet_tls._write_new(key, b"other", 0o600, replace=False) is False
    # Without the lock the fallback refuses rather than check-then-rename.
    with pytest.raises(PermissionError):
        fleet_tls._write_new(key, b"other", 0o600, replace=False, locked=False)
    assert key.read_bytes() == before
    assert not list(tmp_path.glob("*.tmp"))


def test_the_no_link_fallback_never_replaces_a_key_published_meanwhile(tmp_path, monkeypatch):
    """Links fail with EPERM, and another start publishes its key just before this one's lands.

    The other start is one that runs without the lock and links its key in. The
    key on disk must stay the other start's, and this start must load and use it.
    """
    other = Ed25519PrivateKey.generate()
    other_pem = other.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    )
    key = tmp_path / ".identity_key"
    real_open, real_rename = os.open, os.rename

    def publish_other():
        if not key.exists():
            fd = real_open(key, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            os.write(fd, other_pem)
            os.close(fd)

    def no_links(*_a, **_k):
        raise PermissionError(1, "Operation not permitted")

    def rename(src, dst):  # a check-then-rename fallback: between the check and the rename
        if Path(dst) == key:
            publish_other()
        return real_rename(src, dst)

    def open_(path, flags, *args, **kwargs):  # an exclusive create: just before it
        if Path(path) == key and flags & os.O_EXCL:
            publish_other()
        return real_open(path, flags, *args, **kwargs)

    monkeypatch.setattr(fleet_tls.os, "link", no_links)
    monkeypatch.setattr(fleet_tls.os, "rename", rename)
    monkeypatch.setattr(fleet_tls.os, "open", open_)
    with fleet_tls._folder_lock(tmp_path) as lock_error:
        assert lock_error is None
        got = fleet_tls.load_or_create_identity(tmp_path)
    monkeypatch.undo()
    assert key.read_bytes() == other_pem, "the key another start published was replaced"
    assert fleet_tls.endpoint_id(got.public_key()) == fleet_tls.endpoint_id(other.public_key())
    assert not list(tmp_path.glob("*.tmp"))


def test_a_failed_in_place_write_leaves_no_partial_key(tmp_path, monkeypatch):
    """No hard links, and the disk fills while the key is written in place.

    The partial file must go again: left behind, it would not parse, and every
    later start would close the fleet port as a broken key.
    """
    key = tmp_path / ".identity_key"
    real_open, real_write = os.open, os.write
    in_place: set[int] = set()
    wrote: list[int] = []

    def no_links(*_a, **_k):
        raise PermissionError(1, "Operation not permitted")

    def open_(path, flags, *args, **kwargs):
        fd = real_open(path, flags, *args, **kwargs)
        if Path(path) == key and flags & os.O_EXCL:
            in_place.add(fd)
        return fd

    def write(fd, data):
        if fd not in in_place:
            return real_write(fd, data)
        if not wrote:  # some bytes land, then the disk is full
            wrote.append(real_write(fd, bytes(data[:7])))
            return wrote[0]
        raise OSError(errno.ENOSPC, "No space left on device")

    monkeypatch.setattr(fleet_tls.os, "link", no_links)
    monkeypatch.setattr(fleet_tls.os, "open", open_)
    monkeypatch.setattr(fleet_tls.os, "write", write)
    with pytest.raises(OSError) as exc_info:
        fleet_tls.load_identity(tmp_path)
    monkeypatch.undo()
    assert exc_info.value.errno == errno.ENOSPC
    assert wrote == [7], "the in-place write never started"
    assert not key.exists(), "a partial key was left behind"
    assert not list(tmp_path.glob("*.tmp"))
    # The next start makes a whole key, and keeps it.
    made = fleet_tls.load_identity(tmp_path)
    assert fleet_tls.load_identity(tmp_path).endpoint_id == made.endpoint_id


_LOCK_HOLDER = r"""
import fcntl, os, sys
fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT, 0o600)
fcntl.flock(fd, fcntl.LOCK_EX)
print("held", flush=True)
sys.stdin.read()  # hold the lock until the test closes stdin or kills this process
"""


def _read_line_within(stream, timeout: float) -> str | None:
    """One line from a child's pipe, or None when none comes within ``timeout`` seconds.

    A selector, not select.select(), which refuses file descriptors of 1024 and
    up (FD_SETSIZE), and a long run with a raised ``ulimit -n`` gets there.
    """
    with selectors.DefaultSelector() as sel:
        sel.register(stream, selectors.EVENT_READ)
        ready = sel.select(timeout)
    return stream.readline().strip() if ready else None


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX pipes and rlimits")
def test_the_timed_line_read_works_on_a_file_descriptor_past_1024():
    import fcntl
    import resource

    high = 1100
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    if hard != resource.RLIM_INFINITY and hard <= high:
        pytest.skip(f"the hard open-file limit {hard} is too low for fd {high}")
    # Room above 1100 too, in case something already holds 1100 itself.
    room = high + 64 if hard == resource.RLIM_INFINITY else min(high + 64, hard)
    resource.setrlimit(resource.RLIMIT_NOFILE, (max(soft, room), hard))
    r, w = os.pipe()
    try:
        # The lowest free descriptor from 1100 up; dup2 would close whatever holds 1100.
        fd = fcntl.fcntl(r, fcntl.F_DUPFD, high)
        assert fd >= 1024, fd
        with open(fd, encoding="utf-8") as stream:
            assert _read_line_within(stream, 0.1) is None
            os.write(w, b"held\n")
            assert _read_line_within(stream, 5) == "held"
    finally:
        os.close(r)
        os.close(w)
        resource.setrlimit(resource.RLIMIT_NOFILE, (soft, hard))


@pytest.mark.skipif(sys.platform == "win32", reason="flock is POSIX")
@pytest.mark.asyncio
async def test_a_lock_another_process_holds_closes_the_port_in_bounded_time(tmp_path, monkeypatch, caplog):
    """A stuck holder must not keep the setup thread waiting forever, nor be taken as "no lock"."""
    lock = tmp_path / ".fleet_tls.lock"
    holder = subprocess.Popen(
        [sys.executable, "-c", _LOCK_HOLDER, str(lock)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    )
    try:
        assert _read_line_within(holder.stdout, 10) == "held", "the lock holder never said it holds the lock"
        monkeypatch.setattr(fleet_tls, "LOCK_TIMEOUT", 0.3, raising=False)
        monkeypatch.setattr(fleet_tls, "SETUP_TIMEOUT", 3.0)
        fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path)
        started = time.monotonic()
        await fl.start()  # never raises
        elapsed = time.monotonic() - started
        s = fleet_tls.status()
        assert s["state"] == "listener_failed", s
        # The setup thread itself ended with the lock error, well before SETUP_TIMEOUT.
        assert f"another process has held its lock file {lock}" in s["error"], s
        assert "Stop any other CashPilotClub that uses this data folder, then restart CashPilotClub" in s["error"]
        assert elapsed < 2.0, elapsed
        assert fl.server is None
        # Not the "lock file unusable" path, which would still read or link a key.
        assert not (tmp_path / ".identity_key").exists()
        assert "only read or linked" not in caplog.text
        text = _render_identity_block(s)
        assert f"is closed: another process has held its lock file {lock}" in text
    finally:
        holder.kill()
        holder.wait()


def test_the_fleet_lock_is_never_taken_after_its_deadline(tmp_path, monkeypatch):
    """With a fake clock: the holder lets go just after LOCK_TIMEOUT, so the wait must end busy.

    A retry that tries flock before it looks at the clock, or a sleep longer
    than the time left, would take the lock late.
    """
    clock = [0.0]
    tries: list[float] = []
    sleeps: list[float] = []

    def flock(_fd, _op):
        tries.append(clock[0])
        if clock[0] < 1.05:  # the other process lets go at 1.05 s
            raise BlockingIOError(errno.EWOULDBLOCK, "held")

    def sleep(seconds):
        sleeps.append(seconds)
        clock[0] += seconds

    monkeypatch.setattr(fleet_tls, "LOCK_TIMEOUT", 1.0)
    monkeypatch.setattr(fleet_tls, "LOCK_POLL", 0.4)
    monkeypatch.setattr(fleet_tls, "fcntl", type("F", (), {"LOCK_EX": 2, "LOCK_NB": 4, "flock": staticmethod(flock)}))
    monkeypatch.setattr(fleet_tls, "time", type("T", (), {"monotonic": lambda: clock[0], "sleep": sleep}))
    with pytest.raises(fleet_tls.FolderLockBusy), fleet_tls._folder_lock(tmp_path):
        pytest.fail("the lock was taken after its deadline")
    assert all(t < 1.0 for t in tries), tries
    assert sum(sleeps) <= 1.0 + 1e-9, sleeps


def test_the_lock_file_is_private(tmp_path):
    fleet_tls.load_identity(tmp_path)
    assert stat.S_IMODE((tmp_path / ".fleet_tls.lock").stat().st_mode) == 0o600


def test_without_the_lock_files_are_only_read_or_linked(tmp_path, monkeypatch):
    """A lock that cannot be taken (read-only /data): existing files load, nothing is replaced."""
    made = fleet_tls.load_identity(tmp_path)

    def no_lock(*_a, **_k):
        raise OSError(errno.ENOLCK, "No locks available")

    monkeypatch.setattr(fleet_tls.fcntl, "flock", no_lock)
    assert fleet_tls.load_identity(tmp_path).endpoint_id == made.endpoint_id
    # A leaf that must be made again needs the lock.
    (tmp_path / ".tls_chain.pem").unlink()
    with pytest.raises(OSError, match=r"\.fleet_tls\.lock") as raised:
        fleet_tls.load_identity(tmp_path)
    # The message says what to do, not only what is missing.
    lock = tmp_path / ".fleet_tls.lock"
    assert raised.value.strerror.endswith(f"Fix the owner of {lock} or delete it, then restart CashPilotClub"), (
        raised.value
    )
    assert not (tmp_path / ".tls_chain.pem").exists()
    # A new identity is still published by hard link, which never replaces one.
    fresh = tmp_path / "fresh"
    fresh.mkdir()
    with pytest.raises(OSError):  # its leaf then needs the lock
        fleet_tls.load_identity(fresh)
    assert (fresh / ".identity_key").exists()
    # ...and not at all where only the check-then-rename fallback would work.
    monkeypatch.setattr(fleet_tls.os, "link", lambda *_a, **_k: (_ for _ in ()).throw(PermissionError(1, "no links")))
    bare = tmp_path / "bare"
    bare.mkdir()
    with pytest.raises(PermissionError):
        fleet_tls.load_identity(bare)
    assert not (bare / ".identity_key").exists()


_RACE_CHILD = r"""
import os, random, sys, time
sys.path.insert(0, sys.argv[3])
from app import fleet_tls
folder, me = sys.argv[1], sys.argv[2]
real_rename, real_replace = os.rename, os.replace
def slow_rename(a, b):
    time.sleep(random.uniform(0, 0.03)); real_rename(a, b)
def slow_replace(a, b):
    time.sleep(random.uniform(0, 0.03)); real_replace(a, b)
def no_link(*a, **k):
    raise PermissionError(1, "no links")
os.rename, os.replace, os.link = slow_rename, slow_replace, no_link
open(os.path.join(folder, "ready-" + me), "w").close()
while not os.path.exists(os.path.join(folder, "go")):
    time.sleep(0.001)
try:
    identity, ctx, socks = fleet_tls._prepare(fleet_tls.Path(folder), "127.0.0.1", 0)
    for sock in socks:
        sock.close()
    print("OK", identity.endpoint_id)
except Exception as exc:
    print("ERR", type(exc).__name__, exc)
"""


@pytest.mark.skipif(sys.platform == "win32", reason="flock is POSIX")
def test_many_processes_starting_at_once_end_with_one_identity_and_one_pair(tmp_path):
    """Real processes, real flock: every round ends with one identity, a matching pair, and no error."""
    root = str(Path(__file__).resolve().parents[1])
    script = tmp_path / "child.py"
    script.write_text(_RACE_CHILD)
    for round_no in range(10):
        folder = tmp_path / f"round-{round_no}"
        folder.mkdir()
        procs: list[subprocess.Popen] = []
        try:
            for i in range(5):
                procs.append(
                    subprocess.Popen(
                        [sys.executable, str(script), str(folder), str(i), root],
                        stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT,
                        text=True,
                    )
                )
            deadline = time.monotonic() + 60
            while len(list(folder.glob("ready-*"))) < len(procs) and time.monotonic() < deadline:
                time.sleep(0.01)
            (folder / "go").touch()
            outs = [p.communicate(timeout=60)[0].strip() for p in procs]
        finally:
            # A child that hangs or a failed start must not outlive the test.
            for p in procs:
                if p.poll() is None:
                    p.kill()
                p.communicate()
        assert all(o.startswith("OK ") for o in outs), outs
        ids = {o.split()[1] for o in outs}
        assert len(ids) == 1, f"round {round_no}: {len(ids)} identities were handed out"
        assert _pair_matches(folder, ids.pop()), f"round {round_no}: the key and chain do not match"


# ---------------------------------------------------------------------------
# Directory fsync
# ---------------------------------------------------------------------------


def _dir_fsync_raising(err: int):
    real = os.fsync

    def fsync(fd):
        if stat.S_ISDIR(os.fstat(fd).st_mode):
            raise OSError(err, os.strerror(err))
        return real(fd)

    return fsync


@pytest.mark.asyncio
async def test_a_directory_fsync_io_error_is_the_unwritable_state(tmp_path, monkeypatch):
    monkeypatch.setattr(fleet_tls.os, "fsync", _dir_fsync_raising(errno.EIO))
    with pytest.raises(OSError) as ei:
        fleet_tls.load_identity(tmp_path)
    assert ei.value.errno == errno.EIO
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path / "other")
    (tmp_path / "other").mkdir()
    await fl.start()
    s = fleet_tls.status()
    assert s["state"] == "unwritable" and s["path"] == str(tmp_path / "other"), s
    assert fl.server is None


@pytest.mark.parametrize("err", [errno.EINVAL, errno.ENOTSUP, errno.EOPNOTSUPP])
def test_a_directory_fsync_the_filesystem_does_not_support_is_ignored(tmp_path, monkeypatch, err):
    monkeypatch.setattr(fleet_tls.os, "fsync", _dir_fsync_raising(err))
    made = fleet_tls.load_identity(tmp_path)
    monkeypatch.undo()
    assert fleet_tls.load_identity(tmp_path).endpoint_id == made.endpoint_id


# ---------------------------------------------------------------------------
# The serving task owns the status
# ---------------------------------------------------------------------------


def _assert_not_offered():
    s = fleet_tls.status()
    assert s["state"] == "listener_failed", s
    text = _render_identity_block(s)
    assert 'id="fleet-port-note"' not in text
    lines = text.split('<code id="worker-env">', 1)[1].splitlines()
    assert [line.split("=", 1)[0] for line in lines] == [
        "CASHPILOT_UI_URL",
        "CASHPILOT_API_KEY",
        "CASHPILOT_WORKER_NAME",
    ]


@pytest.mark.asyncio
async def test_a_server_that_returns_after_opening_is_not_offered(tmp_path):
    from app.main import app

    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    assert fleet_tls.status()["state"] == "running"
    fl.server.should_exit = True  # uvicorn returns cleanly, without stop()
    await asyncio.wait_for(fl.task, 10)
    _assert_not_offered()
    assert "stopped" in fleet_tls.status()["error"]
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", fl.bound_port))  # the listener is closed
    await fl.stop()


@pytest.mark.asyncio
async def test_a_server_that_fails_right_after_opening_is_not_offered(tmp_path, monkeypatch):
    """started, then an error before the startup poll looks: the failure must stand."""
    import uvicorn

    from app.main import app

    async def boom(self):
        raise RuntimeError("main loop died")

    monkeypatch.setattr(uvicorn.Server, "main_loop", boom)
    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    await asyncio.wait_for(asyncio.gather(fl.task, return_exceptions=True), 10)
    _assert_not_offered()
    assert "main loop died" in fleet_tls.status()["error"]
    await fl.stop()


@pytest.mark.asyncio
async def test_a_failed_serve_loop_closes_open_keep_alive_connections(tmp_path, monkeypatch):
    """A box's keep-alive connection must not reach the app once the page says the port is closed."""
    import uvicorn

    calls: list[str] = []

    async def app(scope, receive, send):
        calls.append(scope["path"])
        await send({"type": "http.response.start", "status": 200, "headers": [(b"content-length", b"2")]})
        await send({"type": "http.response.body", "body": b"ok"})

    gate = asyncio.Event()

    async def main_loop(self):
        await gate.wait()
        raise RuntimeError("main loop died")

    monkeypatch.setattr(uvicorn.Server, "main_loop", main_loop)
    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    assert fleet_tls.status()["state"] == "running"
    conn = http.client.HTTPSConnection(
        "127.0.0.1", fl.bound_port, context=fleet_tls.pinning_client_context(), timeout=5
    )

    def post():
        conn.request("POST", "/api/workers/heartbeat", body=b"{}", headers={"Content-Type": "application/json"})
        resp = conn.getresponse()
        return resp.status, resp.read(), conn.sock is not None

    try:
        assert await asyncio.to_thread(post) == (200, b"ok", True), "the first connection must stay open"
        gate.set()
        await asyncio.wait_for(asyncio.gather(fl.task, return_exceptions=True), 10)
        _assert_not_offered()
        with pytest.raises((http.client.HTTPException, OSError)):
            await asyncio.to_thread(post)
        assert calls == ["/api/workers/heartbeat"], "a request on the old connection reached the app"
    finally:
        conn.close()
        await fl.stop()


async def _request_in_flight_when_the_loop_fails(
    tmp_path, monkeypatch, release_after: float | None
) -> tuple[list[str], object]:
    """Fail the fleet server's loop while one request is still in the app, and stop() right away.

    Returns what the app recorded by the time stop() returned ("done" when it
    was waited for, "cancelled" when it was cancelled), and what the client
    got: the body, or the error it raised.
    """
    import uvicorn

    seen: list[str] = []
    entered = asyncio.Event()
    release = asyncio.Event()

    async def app(scope, receive, send):
        entered.set()
        try:
            await release.wait()
        except asyncio.CancelledError:
            seen.append("cancelled")
            raise
        seen.append("done")
        await send({"type": "http.response.start", "status": 200, "headers": [(b"content-length", b"2")]})
        await send({"type": "http.response.body", "body": b"ok"})

    gate = asyncio.Event()

    async def main_loop(self):
        await gate.wait()
        raise RuntimeError("main loop died")

    monkeypatch.setattr(uvicorn.Server, "main_loop", main_loop)
    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    conn = http.client.HTTPSConnection(
        "127.0.0.1", fl.bound_port, context=fleet_tls.pinning_client_context(), timeout=5
    )

    def post():
        conn.request("POST", "/api/workers/heartbeat", body=b"{}", headers={"Content-Type": "application/json"})
        return conn.getresponse().read()

    client = asyncio.ensure_future(asyncio.to_thread(post))
    try:
        await asyncio.wait_for(entered.wait(), 5)
        if release_after is not None:
            asyncio.get_running_loop().call_later(release_after, release.set)
        gate.set()
        await asyncio.wait_for(fl.stop(), 10)
        seen_at_stop = list(seen)
        await asyncio.wait_for(asyncio.gather(fl.task, return_exceptions=True), 1)
        (answer,) = await asyncio.wait_for(asyncio.gather(client, return_exceptions=True), 10)
        return seen_at_stop, answer
    finally:
        release.set()
        conn.close()
        await asyncio.gather(client, return_exceptions=True)
        await fl.stop()


@pytest.mark.asyncio
async def test_a_failed_serve_loop_waits_for_a_request_still_in_the_app(tmp_path, monkeypatch):
    """An earnings import still writing when the loop fails finishes before stop() returns.

    And its answer reaches the box: the connections close only after the drain.
    """
    seen, answer = await _request_in_flight_when_the_loop_fails(tmp_path, monkeypatch, release_after=0.3)
    assert seen == ["done"], "stop() returned while a fleet request was still in the app"
    assert answer == b"ok", f"the request finished in the drain but its answer was lost: {answer!r}"


@pytest.mark.asyncio
async def test_a_failed_serve_loop_cancels_a_request_that_outlives_the_drain(tmp_path, monkeypatch):
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 0.2)
    seen, _answer = await _request_in_flight_when_the_loop_fails(tmp_path, monkeypatch, release_after=None)
    assert seen == ["cancelled"], "stop() returned while a fleet request was still in the app"


async def _start_with_a_request_in_the_app(tmp_path, monkeypatch, app):
    """A fleet listener whose main loop fails when the returned gate is set, with one request inside ``app``."""
    import uvicorn

    gate = asyncio.Event()

    async def main_loop(self):
        await gate.wait()
        raise RuntimeError("main loop died")

    monkeypatch.setattr(uvicorn.Server, "main_loop", main_loop)
    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    conn = http.client.HTTPSConnection(
        "127.0.0.1", fl.bound_port, context=fleet_tls.pinning_client_context(), timeout=5
    )

    def post():
        conn.request("POST", "/api/workers/heartbeat", body=b"{}", headers={"Content-Type": "application/json"})
        return conn.getresponse().read()

    client = asyncio.ensure_future(asyncio.to_thread(post))
    return fl, gate, conn, client


@pytest.mark.asyncio
async def test_a_request_slow_to_clean_up_after_its_cancel_is_named_in_a_warning(tmp_path, monkeypatch, caplog):
    """The wait after the cancel is bounded too, and stop() says it left a request still running."""
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 0.2)
    monkeypatch.setattr(fleet_tls, "CANCEL_TIMEOUT", 0.2)
    entered = asyncio.Event()
    cleanup = asyncio.Event()
    seen: list[str] = []

    async def app(scope, receive, send):
        entered.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            seen.append("cancelled")
            await cleanup.wait()  # a rollback that takes longer than the grace
            seen.append("cleaned up")
            raise

    fl, gate, conn, client = await _start_with_a_request_in_the_app(tmp_path, monkeypatch, app)
    try:
        await asyncio.wait_for(entered.wait(), 5)
        caplog.set_level(logging.WARNING, logger=fleet_tls.logger.name)
        gate.set()
        await asyncio.wait_for(fl.stop(), 5)
        assert seen == ["cancelled"]
        assert "1 fleet request(s) still running 0.2 s after being cancelled" in caplog.text, caplog.text
        await asyncio.wait_for(asyncio.gather(fl.task, return_exceptions=True), 1)
    finally:
        cleanup.set()
        conn.close()
        await asyncio.gather(client, return_exceptions=True)
        await fl.stop()


@pytest.mark.asyncio
async def test_stop_running_out_of_time_still_lets_the_drain_cancel_the_request(tmp_path, monkeypatch):
    """The loop fails while stop() waits; stop()'s own timeout comes in the middle of the drain."""
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 0.6)
    monkeypatch.setattr(fleet_tls, "STOP_TIMEOUT", 0.3)
    entered = asyncio.Event()
    seen: list[str] = []

    async def app(scope, receive, send):
        entered.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            seen.append("cancelled")
            raise

    fl, gate, conn, client = await _start_with_a_request_in_the_app(tmp_path, monkeypatch, app)
    try:
        await asyncio.wait_for(entered.wait(), 5)
        asyncio.get_running_loop().call_later(0.1, gate.set)  # fails while stop() waits
        await asyncio.wait_for(fl.stop(), 5)
        assert seen == ["cancelled"], "stop() returned while a fleet request was still in the app"
        # STOP_TIMEOUT ran out mid-drain, so stop() cancelled the serve task
        # rather than waiting for it to end on its own.
        assert fl.task.cancelled(), "stop() did not run out of time; STOP_TIMEOUT was not used"
    finally:
        conn.close()
        await asyncio.gather(client, return_exceptions=True)
        await fl.stop()


@pytest.mark.asyncio
async def test_a_caller_that_gives_up_on_stop_leaves_the_drain_running(tmp_path, monkeypatch):
    """A stop() cut short by its caller must not cancel the drain, and a second stop() waits for it."""
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 1.0)
    monkeypatch.setattr(fleet_tls, "STOP_TIMEOUT", 0.3)
    entered = asyncio.Event()
    seen: list[str] = []

    async def app(scope, receive, send):
        entered.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            seen.append("cancelled")
            raise

    fl, gate, conn, client = await _start_with_a_request_in_the_app(tmp_path, monkeypatch, app)
    try:
        await asyncio.wait_for(entered.wait(), 5)
        asyncio.get_running_loop().call_later(0.1, gate.set)  # fails while stop() waits
        # The caller gives up after STOP_TIMEOUT, while the drain still waits for the request.
        with pytest.raises(TimeoutError):
            await asyncio.wait_for(fl.stop(), 0.5)
        assert fl.task.done()
        assert seen == [], "the drain ended before the caller gave up; the test proves nothing"
        assert fl.drain is not None and not fl.drain.done(), "the caller's timeout cancelled the drain"
        await asyncio.wait_for(fl.stop(), 5)
        assert seen == ["cancelled"], "the second stop() returned while a fleet request was still in the app"
        assert fl.drain.done() and not fl.drain.cancelled()
    finally:
        conn.close()
        await asyncio.gather(client, return_exceptions=True)
        await fl.stop()


def _slow_to_clean_up(seen: list[str], entered: asyncio.Event, cleanup: float):
    """An app whose request runs until it is cancelled, then takes ``cleanup`` seconds to end (a rollback)."""

    async def app(scope, receive, send):
        entered.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            seen.append("cancelled")
            await asyncio.sleep(cleanup)
            seen.append("cleaned up")
            raise

    return app


async def _post_in_background(port: int):
    conn = http.client.HTTPSConnection("127.0.0.1", port, context=fleet_tls.pinning_client_context(), timeout=10)

    def post():
        conn.request("POST", "/api/workers/heartbeat", body=b"{}", headers={"Content-Type": "application/json"})
        return conn.getresponse().read()

    return conn, asyncio.ensure_future(asyncio.to_thread(post))


@pytest.mark.asyncio
async def test_stop_waits_for_a_request_uvicorn_cancelled_at_its_graceful_timeout(tmp_path):
    """uvicorn cancels what outlives its grace period and does not wait for it.

    stop() must still wait, or the lifespan closes the database under a
    request that is still rolling back.
    """
    entered = asyncio.Event()
    seen: list[str] = []
    fl = fleet_tls.FleetListener(_slow_to_clean_up(seen, entered, 0.3), host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    fl.server.config.timeout_graceful_shutdown = 0.2
    conn, client = await _post_in_background(fl.bound_port)
    try:
        await asyncio.wait_for(entered.wait(), 5)
        await asyncio.wait_for(fl.stop(), 10)
        assert seen == ["cancelled", "cleaned up"], "stop() returned while a fleet request was still in the app"
        assert not fl.task.cancelled(), "stop() ran out of time; uvicorn's own timeout was not the one tested"
    finally:
        conn.close()
        await asyncio.gather(client, return_exceptions=True)
        await fl.stop()


@pytest.mark.asyncio
async def test_stop_running_out_of_time_on_a_plain_stop_still_drains(tmp_path, monkeypatch):
    """stop() cancels the server before uvicorn's grace period ends: the drain still cancels and waits."""
    monkeypatch.setattr(fleet_tls, "STOP_TIMEOUT", 0.3)
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 0.2)
    entered = asyncio.Event()
    seen: list[str] = []
    fl = fleet_tls.FleetListener(_slow_to_clean_up(seen, entered, 0.3), host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    assert fl.server.config.timeout_graceful_shutdown > 1, "uvicorn's own timeout would end it first"
    conn, client = await _post_in_background(fl.bound_port)
    try:
        await asyncio.wait_for(entered.wait(), 5)
        await asyncio.wait_for(fl.stop(), 10)
        assert seen == ["cancelled", "cleaned up"], "stop() returned while a fleet request was still in the app"
        assert fl.task.cancelled(), "stop() did not run out of time; STOP_TIMEOUT was not used"
    finally:
        conn.close()
        await asyncio.gather(client, return_exceptions=True)
        await fl.stop()


@pytest.mark.asyncio
async def test_uvicorns_own_grace_period_ends_before_stop_gives_up(tmp_path):
    """On a plain stop uvicorn's own path cancels the leftovers and returns.

    At 5 s it equalled STOP_TIMEOUT, so stop() always cancelled the server
    first and uvicorn's own path never ran.
    """
    fl = fleet_tls.FleetListener(_slow_to_clean_up([], asyncio.Event(), 0), host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    try:
        grace = fl.server.config.timeout_graceful_shutdown
        assert grace == fleet_tls.GRACEFUL_TIMEOUT
        assert 1 <= grace < fleet_tls.STOP_TIMEOUT, f"uvicorn's grace {grace} s is not below STOP_TIMEOUT"
    finally:
        await fl.stop()


def test_a_full_stop_fits_well_inside_dockers_stop_grace():
    """stop() takes at most STOP_TIMEOUT + DRAIN_TIMEOUT + CANCEL_TIMEOUT.

    Docker kills the container 10 s after it asks it to stop (the compose files
    set no stop_grace_period), and the lifespan still closes the scheduler and
    the database after stop(). At 17 s the kill came first.
    """
    total = fleet_tls.STOP_TIMEOUT + fleet_tls.DRAIN_TIMEOUT + fleet_tls.CANCEL_TIMEOUT
    assert total <= 8, f"stop() can take {total} s"


class _StubbornServer:
    """Stands in for uvicorn's server: it never ends on should_exit, only on a cancel."""

    should_exit = False


def _stubborn_listener(release: asyncio.Event, after_cancel: float) -> fleet_tls.FleetListener:
    """A listener whose serving task takes ``after_cancel`` seconds to end once cancelled.

    It then starts a drain that runs until ``release``, the way ``_serve``
    starts its drain on the way out.
    """
    fl = fleet_tls.FleetListener(None)
    fl.server = _StubbornServer()

    async def serve() -> None:
        try:
            await release.wait()
        except asyncio.CancelledError:
            with contextlib.suppress(TimeoutError):
                await asyncio.wait_for(release.wait(), after_cancel)
            fl.drain = asyncio.ensure_future(release.wait())
            await asyncio.shield(fl.drain)
            raise

    fl.task = asyncio.ensure_future(serve())
    return fl


class _VirtualClockSelector(selectors.DefaultSelector):
    """A selector for a loop whose clock moves only when the loop would sleep.

    With nothing ready, a wait of ``timeout`` seconds returns at once and moves
    ``now`` on by that much, so timers fire in order and the time measured is
    exactly what the code under test waited for, however slow the machine.
    """

    def __init__(self) -> None:
        super().__init__()
        self.now = 0.0

    def select(self, timeout: float | None = None):
        ready = super().select(0)
        if not ready:
            assert timeout is not None, "the loop would wait forever"
            self.now += timeout
        return ready


def _virtual_clock_loop() -> tuple[asyncio.AbstractEventLoop, _VirtualClockSelector]:
    selector = _VirtualClockSelector()
    loop = asyncio.SelectorEventLoop(selector)
    loop.time = lambda: selector.now  # type: ignore[method-assign]
    return loop, selector


@pytest.mark.parametrize(
    "after_cancel",
    [
        pytest.param(30, id="serving-task-outlives-the-budget"),
        pytest.param(0.1, id="drain-starts-late"),
    ],
)
def test_a_full_stop_keeps_to_its_budget_when_the_server_ignores_the_cancel(monkeypatch, after_cancel):
    """On a controlled clock: stop() returns at STOP + DRAIN + CANCEL, not later.

    A serving task that delays its cancellation, or a drain that starts late,
    used to hold stop() past that bound, and with it the lifespan past
    Docker's stop grace. Every wait in stop() shares one deadline, so a wait
    that took a fresh budget would show here as a longer stop.
    """
    monkeypatch.setattr(fleet_tls, "STOP_TIMEOUT", 0.2)
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 0.1)
    monkeypatch.setattr(fleet_tls, "CANCEL_TIMEOUT", 0.1)
    budget = 0.4

    async def body() -> float:
        release = asyncio.Event()
        fl = _stubborn_listener(release, after_cancel)
        loop = asyncio.get_running_loop()
        try:
            started = loop.time()
            await asyncio.wait_for(fl.stop(), 10)
            took = loop.time() - started
            assert fl.task.cancelling() or fl.task.done(), "stop() never cancelled the serving task"
            assert not (fl.task.done() and (fl.drain is None or fl.drain.done())), (
                "the stand-in ended; nothing measured"
            )
            return took
        finally:
            release.set()
            await asyncio.gather(fl.task, *([fl.drain] if fl.drain else []), return_exceptions=True)

    loop, _selector = _virtual_clock_loop()
    try:
        took = loop.run_until_complete(body())
    finally:
        loop.close()
    assert took == pytest.approx(budget, abs=1e-6), f"stop() took {took:.3f} s on the clock; its budget is {budget} s"


def test_the_virtual_clock_measures_the_waits_it_skips():
    """The clock above: two waits in a row add up, and none of them takes real time."""

    async def body() -> float:
        loop = asyncio.get_running_loop()
        started = loop.time()
        await asyncio.sleep(0.25)
        never = asyncio.ensure_future(asyncio.Event().wait())
        await asyncio.wait([never], timeout=0.5)
        took = loop.time() - started
        never.cancel()
        await asyncio.gather(never, return_exceptions=True)
        return took

    loop, _selector = _virtual_clock_loop()
    real = time.monotonic()
    try:
        took = loop.run_until_complete(body())
    finally:
        loop.close()
    assert took == pytest.approx(0.75, abs=1e-6), took
    assert time.monotonic() - real < 0.5


@pytest.mark.asyncio
async def test_overlapping_stops_all_wait_for_the_one_stop(monkeypatch):
    """A retry made while the first stop() waits used to raise CancelledError.

    The first call cancelled the serving task while the retry was awaiting
    that task, with the drain and its request still running. Every call now waits
    for the same stop, and returns once the drain is done.
    """
    monkeypatch.setattr(fleet_tls, "STOP_TIMEOUT", 0.2)
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 1.0)
    monkeypatch.setattr(fleet_tls, "CANCEL_TIMEOUT", 1.0)
    release = asyncio.Event()
    fl = fleet_tls.FleetListener(None)
    fl.server = _StubbornServer()

    async def serve() -> None:
        # The main loop already failed: _serve's finally waits for its drain,
        # which waits for a request until ``release``.
        fl.drain = asyncio.ensure_future(release.wait())
        await asyncio.shield(fl.drain)

    fl.task = asyncio.ensure_future(serve())
    drained_when: list[bool] = []

    async def stop() -> None:
        await fl.stop()
        drained_when.append(fl.drain is not None and fl.drain.done())

    loop = asyncio.get_running_loop()
    try:
        first = asyncio.ensure_future(stop())
        await asyncio.sleep(0.1)
        retry = asyncio.ensure_future(stop())
        loop.call_later(0.5, release.set)
        results = await asyncio.wait_for(asyncio.gather(first, retry, return_exceptions=True), 10)
        assert fl.task.cancelled(), "the first stop() never cancelled the serving task; nothing overlapped"
        assert results == [None, None], f"an overlapping stop() failed: {results!r}"
        assert drained_when == [True, True], "a stop() returned before the drain ended"
        await asyncio.wait_for(fl.stop(), 1)
    finally:
        release.set()
        await asyncio.gather(fl.task, *([fl.drain] if fl.drain else []), return_exceptions=True)


@pytest.mark.asyncio
async def test_a_stop_after_one_that_ran_out_of_its_budget_waits_for_the_drain(monkeypatch):
    """A later stop() used to raise CancelledError to a caller nobody cancelled.

    The first stop() cancelled the serving task and ran out of its budget
    while the task still waited for its drain. The second stop() awaited that
    task, which then ended cancelled, and the cancel reached the caller.
    """
    monkeypatch.setattr(fleet_tls, "STOP_TIMEOUT", 0.2)
    monkeypatch.setattr(fleet_tls, "DRAIN_TIMEOUT", 0.1)
    monkeypatch.setattr(fleet_tls, "CANCEL_TIMEOUT", 0.1)
    release = asyncio.Event()
    fl = _stubborn_listener(release, 0.1)
    loop = asyncio.get_running_loop()
    drained_when: list[bool] = []

    async def stop() -> None:
        await fl.stop()
        drained_when.append(fl.drain is not None and fl.drain.done())

    try:
        await asyncio.wait_for(fl.stop(), 10)
        assert fl.task.cancelling() and not fl.task.done(), "the first stop() did not cancel the serving task"
        assert fl.drain is not None and not fl.drain.done(), "the first stop() kept to its budget; nothing measured"
        loop.call_later(0.05, release.set)
        results = await asyncio.wait_for(asyncio.gather(stop(), return_exceptions=True), 10)
        assert results == [None], f"the second stop() failed: {results!r}"
        assert drained_when == [True], "the second stop() returned before the drain ended"
    finally:
        release.set()
        await asyncio.gather(fl.task, *([fl.drain] if fl.drain else []), return_exceptions=True)


#: How a client sees a connection the server closed: EOF (recv() returns b""),
#: a reset, or a TLS stream cut without close_notify. A timeout is none of these.
_CLOSED_BY_THE_SERVER = (
    ConnectionResetError,
    ConnectionAbortedError,
    BrokenPipeError,
    ssl.SSLEOFError,
    ssl.SSLZeroReturnError,
)


def _loop_factories() -> list:
    """Every event loop the fleet server may run on: asyncio, and uvloop, which uvicorn picks when installed."""
    factories = [pytest.param(asyncio.new_event_loop, id="asyncio")]
    try:
        import uvloop
    except ImportError:
        factories.append(pytest.param(None, id="uvloop", marks=pytest.mark.skip(reason="uvloop is not installed")))
    else:
        factories.append(pytest.param(uvloop.new_event_loop, id="uvloop"))
    return factories


@pytest.mark.parametrize("loop_factory", _loop_factories())
def test_a_failed_serve_loop_closes_connections_still_in_their_handshake(tmp_path, monkeypatch, loop_factory):
    """A connection accepted before the failure, whose ClientHello comes after it, must not reach the app.

    It runs on each loop on its own, because only asyncio 3.13+ has
    close_clients(): on uvloop and on 3.12 the handshake can still finish, and
    the closed FleetApp must then answer 503 instead of calling the app.
    """
    with asyncio.Runner(loop_factory=loop_factory) as runner:
        runner.run(_handshake_after_failure(tmp_path, monkeypatch))


async def _handshake_after_failure(tmp_path, monkeypatch):
    import uvicorn

    calls: list[str] = []

    async def app(scope, receive, send):
        calls.append(scope["path"])
        await send({"type": "http.response.start", "status": 200, "headers": [(b"content-length", b"2")]})
        await send({"type": "http.response.body", "body": b"ok"})

    gate = asyncio.Event()

    async def main_loop(self):
        await gate.wait()
        raise RuntimeError("main loop died")

    monkeypatch.setattr(uvicorn.Server, "main_loop", main_loop)
    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    assert fleet_tls.status()["state"] == "running"
    closes_clients = all(hasattr(server, "close_clients") for server in fl.server.servers)
    # Both loops build the connection's protocol when they accept it, before
    # the TLS handshake: that is the moment to wait for.
    protocol = fl.server.config.http_protocol_class
    accepted = asyncio.Event()
    build = protocol.__init__

    def init(self, *args, **kwargs):
        build(self, *args, **kwargs)
        accepted.set()

    monkeypatch.setattr(protocol, "__init__", init)
    raw = socket.create_connection(("127.0.0.1", fl.bound_port), timeout=5)  # no ClientHello yet
    try:
        await asyncio.wait_for(accepted.wait(), 5)
        gate.set()
        await asyncio.wait_for(asyncio.gather(fl.task, return_exceptions=True), 10)
        _assert_not_offered()

        def handshake_then_post():
            with fleet_tls.pinning_client_context().wrap_socket(raw, server_hostname="127.0.0.1") as tls:
                tls.sendall(
                    b"POST /api/workers/heartbeat HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n"
                    b"Content-Length: 2\r\n\r\n{}"
                )
                answer = b""
                with contextlib.suppress(*_CLOSED_BY_THE_SERVER):
                    while chunk := tls.recv(1024):
                        answer += chunk
                return answer

        # A timeout is not "closed": it fails the test.
        try:
            answer = await asyncio.to_thread(handshake_then_post)
        except _CLOSED_BY_THE_SERVER:
            answer = b""
        assert calls == [], "a connection accepted before the failure reached the app"
        if closes_clients:
            assert answer == b"", answer  # close_clients() closed it during its handshake
        else:
            # The handshake finished; the closed fleet app answered and closed the connection.
            assert answer.startswith(b"HTTP/1.1 503"), answer
            assert b"connection: close" in answer.lower(), answer
    finally:
        raw.close()
        await fl.stop()


@pytest.mark.asyncio
async def test_a_server_that_cannot_be_built_closes_its_socket(tmp_path, monkeypatch):
    """The socket is bound before the uvicorn server exists: a failure there must not keep the port."""
    import uvicorn

    real_create_server = socket.create_server
    made: list[socket.socket] = []

    def create_server(*args, **kwargs):
        sock = real_create_server(*args, **kwargs)
        made.append(sock)
        return sock

    def broken_config(*_args, **_kwargs):
        raise RuntimeError("bad config")

    monkeypatch.setattr(fleet_tls.socket, "create_server", create_server)
    monkeypatch.setattr(uvicorn, "Config", broken_config)
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path)
    try:
        await fl.start()  # never raises
        s = fleet_tls.status()
        assert s["state"] == "listener_failed" and "bad config" in s["error"], s
        assert fl.server is None
        assert len(made) == 1 and made[0].fileno() == -1, "the bound socket was left open"
    finally:
        for sock in made:
            sock.close()


@pytest.mark.asyncio
async def test_a_server_that_never_starts_is_cancelled_and_failed(tmp_path, monkeypatch):
    import uvicorn

    from app.main import app

    async def hang(self, sockets=None):
        await asyncio.Event().wait()

    monkeypatch.setattr(uvicorn.Server, "startup", hang)
    monkeypatch.setattr(fleet_tls, "STARTUP_TIMEOUT", 0.3, raising=False)
    fleet_tls._set_status(state="not_started")
    fl = fleet_tls.FleetListener(app, host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    s = fleet_tls.status()
    assert s["state"] == "listener_failed" and "did not start" in s["error"], s
    assert fl.task.done(), "the serving task was left running"
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", fl.bound_port))
    await fl.stop()


@pytest.mark.asyncio
async def test_a_slow_setup_does_not_hold_up_the_dashboard(tmp_path, monkeypatch):
    """Key files and the bind run in a thread, and the lifespan stops waiting after SETUP_TIMEOUT."""
    real_load = fleet_tls.load_or_create_identity
    real_create_server = socket.create_server
    made: list[socket.socket] = []

    def slow_load(*args, **kwargs):
        time.sleep(1.0)  # a slow disk or a lock held by another start
        return real_load(*args, **kwargs)

    def create_server(*args, **kwargs):
        sock = real_create_server(*args, **kwargs)
        made.append(sock)
        return sock

    monkeypatch.setattr(fleet_tls, "load_or_create_identity", slow_load)
    monkeypatch.setattr(fleet_tls.socket, "create_server", create_server)
    monkeypatch.setattr(fleet_tls, "SETUP_TIMEOUT", 0.2)
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path)
    ticks = 0

    async def ticker():
        nonlocal ticks
        while True:
            ticks += 1
            await asyncio.sleep(0.01)

    tick = asyncio.create_task(ticker())
    started = time.monotonic()
    await fl.start()
    elapsed = time.monotonic() - started
    tick.cancel()
    s = fleet_tls.status()
    assert s["state"] == "listener_failed" and "not ready within" in s["error"], s
    assert elapsed < 0.9, elapsed
    assert ticks >= 5, "the event loop was blocked during setup"
    assert fl.server is None
    await asyncio.sleep(1.5)  # the late setup finishes in its thread
    assert len(made) == 1 and made[0].fileno() == -1, "the late setup kept its socket open"


def _has_ipv6_loopback() -> bool:
    if not socket.has_ipv6:
        return False
    try:
        with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as probe:
            probe.bind(("::1", 0))
    except OSError:
        return False
    return True


#: A name that resolves to both loopbacks, the way ``localhost`` does on most machines.
DUAL_NAME = "dual-stack.invalid"


def _resolve_dual_name(monkeypatch) -> list[str]:
    real = socket.getaddrinfo
    asked: list[str] = []

    def getaddrinfo(host, port, *args, **kwargs):
        asked.append(host)
        if host == DUAL_NAME:
            flags = socket.AI_PASSIVE
            return real("127.0.0.1", port, socket.AF_INET, socket.SOCK_STREAM, 0, flags) + real(
                "::1", port, socket.AF_INET6, socket.SOCK_STREAM, 0, flags
            )
        return real(host, port, *args, **kwargs)

    monkeypatch.setattr(fleet_tls.socket, "getaddrinfo", getaddrinfo)
    return asked


def _tls_version(host: str, port: int) -> str | None:
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    with socket.create_connection((host, port), timeout=5) as raw, ctx.wrap_socket(raw) as tls:
        return tls.version()


@pytest.mark.skipif(not _has_ipv6_loopback(), reason="needs an IPv6 loopback")
def test_a_host_name_binds_every_address_it_resolves_to(tmp_path, monkeypatch):
    """uvicorn binds the dashboard on every address of a name; the fleet port bound only IPv4."""
    _resolve_dual_name(monkeypatch)
    _identity, _ctx, socks = fleet_tls._prepare(tmp_path, DUAL_NAME, 0)
    try:
        assert sorted(sock.family for sock in socks) == sorted([socket.AF_INET, socket.AF_INET6]), socks
        ports = {sock.getsockname()[1] for sock in socks}
        assert len(ports) == 1, f"one port on every address, got {ports}"
        (port,) = ports
        for host in ("127.0.0.1", "::1"):
            with socket.create_connection((host, port), timeout=5):
                pass
    finally:
        fleet_tls._close_sockets(socks)


@pytest.mark.parametrize(
    ("host", "family"),
    [
        pytest.param("127.0.0.1", socket.AF_INET, id="ipv4"),
        pytest.param("0.0.0.0", socket.AF_INET, id="ipv4-any"),
        pytest.param("::1", socket.AF_INET6, id="ipv6"),
    ],
)
def test_an_ip_host_binds_that_one_address(tmp_path, monkeypatch, host, family):
    if family == socket.AF_INET6 and not _has_ipv6_loopback():
        pytest.skip("needs an IPv6 loopback")
    asked = _resolve_dual_name(monkeypatch)
    _identity, _ctx, socks = fleet_tls._prepare(tmp_path, host, 0)
    try:
        assert [sock.family for sock in socks] == [family]
        assert socks[0].getsockname()[0] == host
        assert host not in asked, "an IP address is bound as it is, never looked up"
    finally:
        fleet_tls._close_sockets(socks)


@pytest.mark.skipif(not _has_ipv6_loopback(), reason="needs an IPv6 loopback")
@pytest.mark.asyncio
async def test_the_fleet_port_answers_on_both_addresses_of_a_host_name(tmp_path, monkeypatch):
    from app.main import app

    _resolve_dual_name(monkeypatch)
    fl = fleet_tls.FleetListener(app, host=DUAL_NAME, port=0, folder=tmp_path)
    await fl.start()
    try:
        assert fl.server is not None and fl.server.started, fleet_tls.status()
        for host in ("127.0.0.1", "::1"):
            assert await asyncio.to_thread(_tls_version, host, fl.bound_port) == "TLSv1.3", host
    finally:
        await fl.stop()
    for family, host in ((socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::1")):
        with socket.socket(family, socket.SOCK_STREAM) as probe:
            probe.bind((host, fl.bound_port))  # stop() let go of every address


def test_a_stuck_setup_does_not_hold_the_loop_close(tmp_path, monkeypatch):
    """The setup runs on its own daemon thread, not in the loop's default executor.

    The loop waits for its default executor when it closes, up to 300 s, so a
    setup stuck in an fsync held the process exit after the lifespan had
    already given up on it.
    """
    stuck = threading.Event()
    entered = threading.Event()
    real_load = fleet_tls.load_or_create_identity

    def stuck_load(*args, **kwargs):
        entered.set()
        stuck.wait(30)
        return real_load(*args, **kwargs)

    monkeypatch.setattr(fleet_tls, "load_or_create_identity", stuck_load)
    monkeypatch.setattr(fleet_tls, "SETUP_TIMEOUT", 0.2)
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path)
    loop = asyncio.new_event_loop()
    try:
        loop.run_until_complete(fl.start())
        assert entered.is_set(), "the setup never ran"
        s = fleet_tls.status()
        assert s["state"] == "listener_failed" and "not ready within" in s["error"], s
        # What asyncio.run and uvicorn do on the way out.
        loop.run_until_complete(asyncio.wait_for(loop.shutdown_default_executor(), 2))
        setup = [t for t in threading.enumerate() if t.name == "fleet-port-setup"]
        assert setup and all(t.daemon for t in setup), "the setup thread would hold the process exit"
    finally:
        stuck.set()
        loop.close()


# ---------------------------------------------------------------------------
# Key files others can read
# ---------------------------------------------------------------------------


def test_a_loose_identity_key_of_this_user_is_made_private(tmp_path, caplog):
    made = fleet_tls.load_identity(tmp_path)
    key = tmp_path / ".identity_key"
    key.chmod(0o644)
    with caplog.at_level(logging.WARNING, logger="app.fleet_tls"):
        again = fleet_tls.load_identity(tmp_path)
    assert again.endpoint_id == made.endpoint_id
    assert stat.S_IMODE(key.stat().st_mode) == 0o600
    assert "readable by other users" in caplog.text


@pytest.mark.asyncio
async def test_a_loose_identity_key_of_another_user_closes_the_port_and_is_kept(tmp_path, monkeypatch, caplog):
    """Simulated with a different effective uid, so it runs without root too."""
    fleet_tls.load_identity(tmp_path)
    key = tmp_path / ".identity_key"
    key.chmod(0o640)
    before = key.read_bytes()
    other = os.geteuid() + 1
    monkeypatch.setattr(fleet_tls.os, "geteuid", lambda: other)
    with pytest.raises(fleet_tls.IdentityKeyExposed):
        fleet_tls.load_identity(tmp_path)
    fl = fleet_tls.FleetListener(object(), host="127.0.0.1", port=0, folder=tmp_path)
    await fl.start()
    s = fleet_tls.status()
    assert s["state"] == "loose_key" and s["path"] == str(key), s
    assert "mode 640" in s["error"]
    assert "chmod 600" in caplog.text and "chown" in caplog.text
    assert fl.server is None
    assert key.read_bytes() == before and stat.S_IMODE(key.stat().st_mode) == 0o640
    text = _render_identity_block(s)
    assert f"other users can read its key file {key}" in text and "chmod 600" in text


def test_a_loose_leaf_key_of_this_user_is_made_private_and_kept(tmp_path):
    fleet_tls.load_identity(tmp_path)
    leaf = tmp_path / ".tls_key"
    before = leaf.read_bytes()
    leaf.chmod(0o644)
    fleet_tls.load_identity(tmp_path)
    assert leaf.read_bytes() == before
    assert stat.S_IMODE(leaf.stat().st_mode) == 0o600


def test_a_loose_leaf_key_that_cannot_be_fixed_is_made_again(tmp_path, monkeypatch):
    fleet_tls.load_identity(tmp_path)
    leaf = tmp_path / ".tls_key"
    before = leaf.read_bytes()
    leaf.chmod(0o644)
    other = os.geteuid() + 1
    monkeypatch.setattr(fleet_tls.os, "geteuid", lambda: other)
    made = fleet_tls.load_identity(tmp_path)  # the identity key is 0600, so only the leaf is affected
    assert leaf.read_bytes() != before
    assert stat.S_IMODE(leaf.stat().st_mode) == 0o600
    assert _pair_matches(tmp_path, made.endpoint_id)


# ---------------------------------------------------------------------------
# A reused chain passes the pin checks
# ---------------------------------------------------------------------------


def test_a_chain_with_a_damaged_identity_signature_is_made_again(tmp_path):
    identity = fleet_tls.load_identity(tmp_path)
    leaf, ident = _chain(tmp_path)
    der = bytearray(ident.public_bytes(serialization.Encoding.DER))
    der[-1] ^= 0x01  # the last byte of the self-signature
    damaged = x509.load_der_x509_certificate(bytes(der))
    chain_file = tmp_path / ".tls_chain.pem"
    chain_file.write_bytes(
        leaf.public_bytes(serialization.Encoding.PEM) + damaged.public_bytes(serialization.Encoding.PEM)
    )
    with pytest.raises(fleet_tls.PinError, match="self-signature"):
        fleet_tls.verify_pinned_chain(_ders(tmp_path), {bytes.fromhex(identity.endpoint_id)})
    fleet_tls.load_identity(tmp_path)
    assert fleet_tls.verify_pinned_chain(_ders(tmp_path), {bytes.fromhex(identity.endpoint_id)}) == identity.endpoint_id

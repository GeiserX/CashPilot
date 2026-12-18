"""The edges between the UI, its workers and the host (fix lane "worker").

Each test here pins one hole that an audit found open: an address that reaches
the UI's own loopback, an https worker the UI could not reach, a heartbeat
reply that could rekey a worker, a deploy that could bind the compose folder,
and the shared fleet key reading the owner's dashboard.
"""

from __future__ import annotations

import asyncio
import datetime
import functools
import json
import os
import socket
import ssl
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import AsyncMock, MagicMock, patch

import httpx
import pytest
from fastapi import HTTPException

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

# ---------------------------------------------------------------------------
# The worker-URL guard: unspecified addresses reach the UI's own loopback
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "url",
    [
        "http://0.0.0.0:8080",
        "http://[::]:8080",
        "http://[::ffff:0.0.0.0]:8080",
        "http://0.1.2.3:8080",
    ],
)
def test_unspecified_worker_address_is_refused(url):
    from app.worker_proxy import _validate_worker_url

    with pytest.raises(HTTPException) as exc:
        _validate_worker_url(url)
    assert exc.value.status_code == 400


def test_hostname_resolving_to_unspecified_is_refused():
    """``http://0:8080`` is not an IP literal; it resolves to 0.0.0.0."""
    from app.worker_proxy import _validate_worker_url

    with (
        patch("app.worker_proxy.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("0.0.0.0", 8080))]),
        pytest.raises(HTTPException) as exc,
    ):
        _validate_worker_url("http://0:8080")
    assert exc.value.status_code == 400


def test_lan_worker_still_accepted():
    from app.worker_proxy import _validate_worker_url

    assert _validate_worker_url("http://192.168.1.50:8081") == ("http://192.168.1.50:8081", None)


# ---------------------------------------------------------------------------
# A name that does not resolve gets no request (GHSA-99pg-2293-j8qq)
# ---------------------------------------------------------------------------
#
# The validator used to hand back an unresolvable name unpinned, and httpx then
# resolved it again: a name that failed the check (EAI_AGAIN) could answer
# loopback or metadata for the request itself.

_AGAIN = socket.gaierror(socket.EAI_AGAIN, "temporary failure in name resolution")


def test_unresolvable_worker_name_is_refused_in_permissive_mode():
    from app.worker_proxy import _validate_worker_url

    with (
        patch("app.worker_proxy.socket.getaddrinfo", side_effect=_AGAIN),
        pytest.raises(HTTPException) as exc,
    ):
        _validate_worker_url("http://flip.lan:8081")
    assert exc.value.status_code == 503


def test_strict_allowlisted_name_still_needs_to_resolve():
    """The allowlist waives the CIDR check, not the resolution."""
    import app.worker_proxy as wp

    with (
        patch.object(wp, "_WORKER_URL_POLICY", "strict"),
        patch.object(wp, "_WORKER_ALLOWED_SUFFIXES", ["ts.net"]),
        patch("app.worker_proxy.socket.getaddrinfo", side_effect=_AGAIN),
        pytest.raises(HTTPException) as exc,
    ):
        wp._validate_worker_url("http://box.mango.ts.net:8081")
    assert exc.value.status_code == 503


def test_failed_lookup_sends_nothing_even_if_the_next_lookup_answers_loopback():
    """End to end through the proxy: the first lookup fails, any later one would
    answer 127.0.0.1. No request may leave."""
    import app.main as main

    worker = {"id": 9, "status": "online", "url": "http://flip.lan:8081", "client_id": ""}
    answers = iter([_AGAIN])

    def lookup(*args, **kwargs):
        nxt = next(answers, None)
        if nxt is not None:
            raise nxt
        return [(2, 1, 6, "", ("127.0.0.1", 8081))]

    sent = []
    transport = httpx.MockTransport(lambda req: sent.append(req) or httpx.Response(200, json={"ok": True}))
    with (
        patch("app.worker_proxy.socket.getaddrinfo", side_effect=lookup),
        patch.object(main.database, "get_worker", AsyncMock(return_value=worker)),
        patch.object(main.database, "get_worker_key_state", AsyncMock(return_value=(None, False))),
        patch.object(main.httpx, "AsyncClient", functools.partial(httpx.AsyncClient, transport=transport)),
        pytest.raises(HTTPException) as exc,
    ):
        asyncio.run(main._proxy_to_worker(9, "GET", "/api/containers"))
    assert exc.value.status_code == 503
    assert sent == []


# ---------------------------------------------------------------------------
# An https worker named by hostname: pinned IP, TLS checks the name
# ---------------------------------------------------------------------------

_NAME = "worker.cashpilot.test"


def _issue(tmp_path, san: str):
    """A throwaway CA and a server certificate for ``san``. Returns (ca_pem, cert, key)."""
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.x509.oid import NameOID

    now = datetime.datetime.now(datetime.UTC)
    ca_key = ec.generate_private_key(ec.SECP256R1())
    ca_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "cashpilot test CA")])
    ca = (
        x509.CertificateBuilder()
        .subject_name(ca_name)
        .issuer_name(ca_name)
        .public_key(ca_key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(minutes=5))
        .not_valid_after(now + datetime.timedelta(hours=1))
        .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
        .add_extension(
            x509.KeyUsage(
                digital_signature=True,
                content_commitment=False,
                key_encipherment=False,
                data_encipherment=False,
                key_agreement=False,
                key_cert_sign=True,
                crl_sign=True,
                encipher_only=False,
                decipher_only=False,
            ),
            critical=True,
        )
        .add_extension(x509.SubjectKeyIdentifier.from_public_key(ca_key.public_key()), critical=False)
        .sign(ca_key, hashes.SHA256())
    )
    key = ec.generate_private_key(ec.SECP256R1())
    cert = (
        x509.CertificateBuilder()
        .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, san)]))
        .issuer_name(ca_name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(minutes=5))
        .not_valid_after(now + datetime.timedelta(hours=1))
        .add_extension(x509.SubjectAlternativeName([x509.DNSName(san)]), critical=False)
        .add_extension(x509.ExtendedKeyUsage([x509.oid.ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
        .add_extension(
            x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()),
            critical=False,
        )
        .sign(ca_key, hashes.SHA256())
    )
    ca_pem = tmp_path / "ca.pem"
    ca_pem.write_bytes(ca.public_bytes(serialization.Encoding.PEM))
    cert_pem = tmp_path / "cert.pem"
    cert_pem.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
    key_pem = tmp_path / "key.pem"
    key_pem.write_bytes(
        key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
    )
    return ca_pem, cert_pem, key_pem


class _TLSWorker:
    """A real TLS listener on 127.0.0.1 that records the SNI and Host it saw."""

    def __init__(self, cert, key):
        seen: dict[str, str | None] = {}
        self.seen = seen

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802 - http.server API
                seen["host"] = self.headers.get("Host")
                body = json.dumps({"ok": True}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.load_cert_chain(cert, key)

        def sni(_sock, name, _ctx):
            seen["sni"] = name

        ctx.sni_callback = sni
        self.httpd = HTTPServer(("127.0.0.1", 0), Handler)
        self.httpd.socket = ctx.wrap_socket(self.httpd.socket, server_side=True)
        self.port = self.httpd.server_address[1]
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.httpd.shutdown()
        self.httpd.server_close()


def _call_https_worker(ca_pem, port):
    import app.main as main

    worker = {"id": 7, "status": "online", "url": f"https://{_NAME}:{port}", "client_id": ""}
    trusting_client = functools.partial(httpx.AsyncClient, verify=ssl.create_default_context(cafile=str(ca_pem)))
    with (
        # The name passed validation and resolved to this IP; the call must go
        # to the IP. 127.0.0.1 stands in for a LAN address here: the real guard
        # refuses loopback, which is what makes this a test of the pinning only.
        patch.object(main, "_validate_worker_url", return_value=(worker["url"], "127.0.0.1")),
        patch.object(main.database, "get_worker", AsyncMock(return_value=worker)),
        patch.object(main.database, "get_worker_key_state", AsyncMock(return_value=(None, False))),
        patch.object(main.httpx, "AsyncClient", trusting_client),
    ):
        return asyncio.run(main._proxy_to_worker(7, "GET", "/api/health"))


def test_https_worker_by_hostname_is_reached_and_verified(tmp_path):
    ca_pem, cert, key = _issue(tmp_path, _NAME)
    with _TLSWorker(cert, key) as srv:
        assert _call_https_worker(ca_pem, srv.port) == {"ok": True}
    assert srv.seen["sni"] == _NAME
    assert srv.seen["host"] == f"{_NAME}:{srv.port}"


def test_https_worker_with_a_certificate_for_another_name_is_refused(tmp_path):
    """The positive control: verification is on and checks the worker's name."""
    ca_pem, cert, key = _issue(tmp_path, "someone-else.cashpilot.test")
    with _TLSWorker(cert, key) as srv, pytest.raises(HTTPException) as exc:
        _call_https_worker(ca_pem, srv.port)
    assert exc.value.status_code == 503


# ---------------------------------------------------------------------------
# A heartbeat reply may hand a key only to a worker still on the shared key
# ---------------------------------------------------------------------------


def _beat(worker_api, reply):
    request = httpx.Request("POST", "http://ui.lan:8080/api/workers/heartbeat")
    client = MagicMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)
    client.post = AsyncMock(return_value=httpx.Response(200, request=request, json=reply))
    with (
        patch.object(worker_api, "UI_URL", "http://ui.lan:8080"),
        patch("app.worker_api.orchestrator.get_status", return_value=[]),
        patch("app.worker_api.orchestrator.docker_available", return_value=False),
        patch.object(worker_api, "_detect_egress_ip", AsyncMock(return_value=None)),
        patch("app.worker_api.httpx.AsyncClient", return_value=client),
    ):
        asyncio.run(worker_api._send_heartbeat())


def test_enrolled_worker_ignores_a_new_key_in_a_heartbeat_reply(tmp_path):
    from app import worker_api

    with (
        patch.object(worker_api, "_WORKER_KEY_FILE", tmp_path / ".worker_key"),
        patch.object(worker_api, "_worker_key", "own-key"),
    ):
        _beat(worker_api, {"status": "ok", "worker_key": "attacker-key"})
        assert worker_api._worker_key == "own-key"
    assert not (tmp_path / ".worker_key").exists()


def test_worker_on_the_shared_key_still_enrolls(tmp_path):
    from app import worker_api

    with (
        patch.object(worker_api, "_WORKER_KEY_FILE", tmp_path / ".worker_key"),
        patch.object(worker_api, "_worker_key", None),
    ):
        _beat(worker_api, {"status": "ok", "worker_key": "issued-key"})
        assert worker_api._worker_key == "issued-key"
    assert (tmp_path / ".worker_key").read_text() == "issued-key"


# ---------------------------------------------------------------------------
# A deploy may never bind the compose folder
# ---------------------------------------------------------------------------


@pytest.mark.parametrize(
    "source",
    [
        "/volume1/docker/cashpilot",
        "/volume1/docker/cashpilot/evil",
        "/volume1/docker/./cashpilot",
        # A folder above the compose folder reaches the compose file and its .env too.
        "/volume1/docker",
        "/volume1/docker/",
    ],
)
def test_deploy_cannot_bind_the_compose_folder(monkeypatch, source):
    """On a NAS path no blocked root covers, the proxy roots used to let it through."""
    from app import orchestrator, worker_api

    monkeypatch.setenv("CASHPILOT_COMPOSE_DIR", "/volume1/docker/cashpilot")
    # The proxy roots alone would let every one of these through.
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/volume1/docker")
    monkeypatch.setattr(orchestrator, "proxied", lambda: True)
    spec = worker_api.DeploySpec(image="alpine:3.20", volumes={source: {"bind": "/x", "mode": "rw"}})
    with pytest.raises(HTTPException) as exc:
        worker_api._validate_deploy_spec(spec, "custom")
    assert exc.value.status_code == 403
    assert "compose folder" in exc.value.detail


@pytest.mark.parametrize("compose_dir", ["/volume1/docker/cashpilot/", "/volume1/docker/./cashpilot"])
def test_compose_folder_written_untidily_still_closes_what_is_under_it(monkeypatch, compose_dir):
    """A trailing slash or a dot in the setting must not open the folders under it."""
    from app import orchestrator, worker_api

    monkeypatch.setenv("CASHPILOT_COMPOSE_DIR", compose_dir)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/volume1/docker")
    monkeypatch.setattr(orchestrator, "proxied", lambda: True)
    spec = worker_api.DeploySpec(
        image="alpine:3.20", volumes={"/volume1/docker/cashpilot/evil": {"bind": "/x", "mode": "rw"}}
    )
    with pytest.raises(HTTPException) as exc:
        worker_api._validate_deploy_spec(spec, "custom")
    assert exc.value.status_code == 403


@pytest.mark.parametrize(
    "source",
    ["//volume1/docker/cashpilot", "///volume1/docker/cashpilot/.env", "//volume1/docker", "/Volume1/Docker/CashPilot"],
)
def test_no_spelling_of_the_compose_folder_gets_past_a_direct_socket_worker(monkeypatch, source):
    """normpath keeps "//", so "//volume1/docker/cashpilot" once missed "/volume1/docker/cashpilot"."""
    from app import orchestrator, worker_api

    monkeypatch.setenv("CASHPILOT_COMPOSE_DIR", "/volume1/docker/cashpilot")
    monkeypatch.setattr(orchestrator, "proxied", lambda: False)
    spec = worker_api.DeploySpec(image="alpine:3.20", volumes={source: {"bind": "/x", "mode": "rw"}})
    with pytest.raises(HTTPException) as exc:
        worker_api._validate_deploy_spec(spec, "custom")
    assert exc.value.status_code == 403
    assert "compose folder" in exc.value.detail


def test_deploy_may_bind_a_sibling_of_the_compose_folder(monkeypatch):
    """Only the folder itself is closed: a name that merely starts the same is not under it."""
    from app import orchestrator, worker_api

    monkeypatch.setenv("CASHPILOT_COMPOSE_DIR", "/volume1/docker/cashpilot")
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/volume1/docker/cashpilot-data")
    monkeypatch.setattr(orchestrator, "proxied", lambda: True)
    spec = worker_api.DeploySpec(
        image="alpine:3.20", volumes={"/volume1/docker/cashpilot-data": {"bind": "/x", "mode": "rw"}}
    )
    worker_api._validate_deploy_spec(spec, "custom")


# ---------------------------------------------------------------------------
# The shared fleet key enrolls workers; it reads nothing on the dashboard
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("guard", ["_require_auth_api", "_require_reader", "_require_writer", "_require_owner"])
def test_fleet_key_is_refused_by_every_dashboard_guard(guard):
    from app import auth, deps

    with (
        patch.object(auth, "get_current_user", return_value={"uid": 0, "u": "fleet", "r": "fleet"}),
        pytest.raises(HTTPException) as exc,
    ):
        getattr(deps, guard)(MagicMock())
    assert exc.value.status_code == 403


def test_fleet_key_reads_no_earnings_over_http(monkeypatch):
    """End to end: a bare Bearer of the shared key gets 403 on a dashboard read."""
    from contextlib import asynccontextmanager

    from fastapi.testclient import TestClient

    from app import fleet_key
    from app.main import app as ui_app

    @asynccontextmanager
    async def _noop(_a):
        yield

    monkeypatch.setattr(fleet_key, "resolve_fleet_key", lambda: "shared-fleet-key")
    ui_app.router.lifespan_context = _noop
    client = TestClient(ui_app, raise_server_exceptions=False)
    for path in ("/api/earnings", "/api/workers", "/api/earnings/payouts"):
        resp = client.get(path, headers={"Authorization": "Bearer shared-fleet-key"})
        assert resp.status_code == 403, (path, resp.status_code)


# ---------------------------------------------------------------------------
# What the images ship: pinned bases, code the app cannot rewrite, private files
# ---------------------------------------------------------------------------

_ROOT = __import__("pathlib").Path(__file__).resolve().parent.parent


@pytest.mark.parametrize("name", ["Dockerfile", "Dockerfile.worker"])
def test_app_code_and_catalog_are_not_owned_by_the_app_user(name):
    """The process runs as cashpilot; owning /app/app and /app/services let it rewrite them."""
    import re

    text = (_ROOT / name).read_text(encoding="utf-8")
    owned = re.findall(r"^COPY --chown=\S+ (?:app/|services/)\S*", text, re.M)
    assert not owned, f"{name} gives the app user its own code: {owned}"


@pytest.mark.parametrize("name", ["Dockerfile", "Dockerfile.worker"])
def test_every_base_image_is_pinned_by_digest(name):
    import re

    text = (_ROOT / name).read_text(encoding="utf-8")
    stages = re.findall(r"^FROM (\S+)", text, re.M)
    assert len(stages) == 3
    assert all("@sha256:" in ref for ref in stages), stages
    # uv comes from a FROM stage Dependabot reads, never a bare image in COPY --from.
    assert not re.search(r"^COPY --from=\S*[:/]", text, re.M)


def test_the_update_helper_is_pinned_by_digest():
    from app import orchestrator

    assert "@sha256:" in orchestrator.UPDATER_IMAGE


def test_entrypoint_sets_a_private_umask_before_any_exec():
    text = (_ROOT / "entrypoint.sh").read_text(encoding="utf-8")
    assert "umask 077" in text
    assert text.index("umask 077") < text.index("exec ")
    assert 'fix_data_dir "$1"' not in text or "0700" in text
    assert "os.fchmod(root_fd, chmod_root)" in text
    assert (
        "fix_data_dir() {" in text and "0700" in text[text.index("fix_data_dir() {") : text.index("fix_fleet_dir() {")]
    )


def _restore_block() -> str:
    """The entrypoint's descriptor-relative ownership repair helper."""
    text = (_ROOT / "entrypoint.sh").read_text(encoding="utf-8")
    start = text.index("_run_fd_repair() {")
    end = text.index("PYEOF\n}") + len("PYEOF\n}")
    return text[start:end]


def test_entrypoint_gives_restored_files_back_before_dropping_root():
    """Home Assistant restores an add-on's /data as root and never chowns it: the
    entrypoint hands root-owned folders and files back via a descriptor-relative
    walker before su-exec."""
    text = (_ROOT / "entrypoint.sh").read_text(encoding="utf-8")
    block = _restore_block()
    assert "O_NOFOLLOW" in block
    assert "st.st_dev != root_dev" in block
    assert "st.st_nlink == 1" in block
    assert "os.fchown(" in block
    assert "chown -R" not in block
    assert text.index("fix_data_dir /data") < text.index("exec su-exec")


def _run_restore(tmp_path, data, mountinfo=""):
    """Run the real descriptor-relative repair helper on a stand-in /data,
    owned by the test's user in place of root, with fchown recorded; returns
    what was handed back, relative to data."""
    import os
    import subprocess
    import sys

    record = tmp_path / "chowned"
    record.write_text("")
    info = tmp_path / "mountinfo"
    info.write_text(mountinfo)
    py_wrapper = tmp_path / "py_wrap.sh"
    py_wrapper.write_text(
        f"""#!/bin/sh
exec "{sys.executable}" -c '
import os, sys
record = "{record}"
def rec_chown(fd, uid, gid):
    st = os.fstat(fd)
    with open(record, "a") as fh:
        fh.write(f"{{st.st_ino}}\\n")
os.fchown = rec_chown
os.fchmod = lambda fd, mode: None
args = [a for a in sys.argv[1:] if a != "-I"]
assert args[0] == "-"
sys.argv = args
code = sys.stdin.read()
exec(compile(code, "<entrypoint>", "exec"), {{"__name__": "__main__"}})
' "$@"
"""
    )
    py_wrapper.chmod(0o755)
    script = _restore_block() + f'\n_run_fd_repair "{data}" 1 0700\n'
    subprocess.run(
        ["sh", "-eu", "-c", script],
        env={
            "PATH": "/usr/bin:/bin",
            "CP_PYTHON_BIN": str(py_wrapper),
            "CP_MOUNTINFO_PATH": str(info),
            "CP_REPAIR_FROM_UID": str(os.getuid()),
        },
        check=True,
    )
    chowned_inos = {int(line) for line in record.read_text().splitlines() if line.strip()}
    matched: set[str] = set()
    if os.lstat(data).st_ino in chowned_inos:
        matched.add(".")
    for root, dirs, files in os.walk(data, followlinks=False):
        for name in (*dirs, *files):
            full = os.path.join(root, name)
            if os.lstat(full).st_ino in chowned_inos:
                matched.add(os.path.relpath(full, data))
    return matched


def test_the_restore_line_skips_links(tmp_path):
    """Folders and single-link files are handed back; a symlink or a hard link to
    a file elsewhere is not."""
    import os

    data = tmp_path / "data"
    (data / "sub").mkdir(parents=True)
    (data / "cashpilot.db").write_text("db")
    (data / "sub" / ".fernet_key").write_text("k")
    outside = tmp_path / "outside"
    outside.write_text("not the app's")
    (data / "symlink").symlink_to(outside)
    os.link(outside, data / "hardlink")
    owned = _run_restore(tmp_path, data)
    assert owned == {".", "sub", "cashpilot.db", os.path.join("sub", ".fernet_key")}


def test_the_restore_line_skips_what_is_mounted_under_data(tmp_path):
    """A host file or folder bound in under /data is not the app's: neither the
    mount point nor anything below it is re-owned, whatever its device. The
    mount points come from mountinfo, each with its octal escapes decoded on its own."""
    data = tmp_path / "data"
    (data / "exports" / "deep").mkdir(parents=True)
    (data / "exports" / "deep" / "host.txt").write_text("h")
    (data / "with space").mkdir()
    (data / "new\nline" / "a").mkdir(parents=True)
    (data / "tls.key").write_text("host key")
    (data / "tls.key.bak").write_text("the app's")
    (data / "cashpilot.db").write_text("db")
    rows = [
        f"1 0 0:1 / {data} rw - ext4 /dev/sda1 rw",
        f"2 1 0:1 /srv/shared {data}/exports rw - ext4 /dev/sda1 rw",
        f"3 1 0:2 /srv/key {data}/tls.key rw - ext4 /dev/sdb1 rw",
        f"4 1 0:1 /srv/x {data}/with\\040space rw - ext4 /dev/sda1 rw",
        # A newline stays escaped in mountinfo, so it cannot split the list.
        f"5 1 0:1 /srv/y {data}/new\\012line rw - ext4 /dev/sda1 rw",
    ]
    owned = _run_restore(tmp_path, data, "\n".join(rows) + "\n")
    assert owned == {".", "cashpilot.db", "tls.key.bak"}, owned
    assert not any(p.startswith("exports") for p in owned)

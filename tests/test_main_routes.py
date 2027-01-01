"""Tests for main.py FastAPI routes using TestClient.

Covers auth routes, page routes, API endpoints for services, earnings,
config, users, fleet workers, and compose export.
"""

import asyncio
import json
import os
import shutil
import socket
import subprocess
from contextlib import asynccontextmanager
from html.parser import HTMLParser
from pathlib import Path
from unittest.mock import ANY, AsyncMock, MagicMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import httpx
import pytest
from fastapi import Request
from fastapi.testclient import TestClient

from app.main import app
from tests.i18n_source import NODE_T


# Replace the real lifespan with a no-op for tests
@asynccontextmanager
async def _noop_lifespan(a):
    yield


app.router.lifespan_context = _noop_lifespan


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _set_session_cookie(response, token, request):  # noqa: ARG001 - matches the patched call
    assert isinstance(request, Request)
    return response


def _owner_user():
    return {"uid": 1, "u": "admin", "r": "owner"}


def _writer_user():
    return {"uid": 2, "u": "writer", "r": "writer"}


def _viewer_user():
    return {"uid": 3, "u": "viewer", "r": "viewer"}


def _auth_owner():
    return patch("app.main.auth.get_current_user", return_value=_owner_user())


def _auth_writer():
    return patch("app.main.auth.get_current_user", return_value=_writer_user())


def _auth_viewer():
    return patch("app.main.auth.get_current_user", return_value=_viewer_user())


def _no_auth():
    return patch("app.main.auth.get_current_user", return_value=None)


@pytest.fixture
def client():
    """TestClient with no-op lifespan to avoid scheduler/DB issues."""
    with TestClient(app, raise_server_exceptions=False) as c:
        yield c


# ---------------------------------------------------------------------------
# Utility functions
# ---------------------------------------------------------------------------


class TestSafeJson:
    def test_valid_json(self):
        from app.main import _safe_json

        assert _safe_json('{"a": 1}') == {"a": 1}

    def test_invalid_json_fallback(self):
        from app.main import _safe_json

        assert _safe_json("not json") == []

    def test_invalid_json_custom_fallback(self):
        from app.main import _safe_json

        assert _safe_json("bad", {}) == {}

    def test_none_input(self):
        from app.main import _safe_json

        assert _safe_json(None) == []


class TestResolveWorkerId:
    def test_explicit_worker_id(self):
        from app.main import _resolve_worker_id

        result = asyncio.run(_resolve_worker_id(42))
        assert result == 42

    def test_auto_resolve_single_worker(self):
        from app.main import _resolve_worker_id

        with patch(
            "app.main.database.list_workers",
            new_callable=AsyncMock,
            return_value=[{"id": 7, "status": "online", "url": "http://192.168.1.7:8081"}],
        ):
            result = asyncio.run(_resolve_worker_id(None))
            assert result == 7

    def test_no_workers_raises_503(self):
        from app.main import _resolve_worker_id

        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
            pytest.raises(Exception, match="No workers online"),
        ):
            asyncio.run(_resolve_worker_id(None))

    def test_multiple_workers_raises_400(self):
        from app.main import _resolve_worker_id

        workers = [
            {"id": 1, "status": "online", "url": "http://192.168.1.1:8081"},
            {"id": 2, "status": "online", "url": "http://192.168.1.2:8081"},
        ]
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            pytest.raises(Exception, match="worker_id is required"),
        ):
            asyncio.run(_resolve_worker_id(None))

    def test_a_desktop_that_takes_commands_is_never_picked_by_default(self):
        """It is a deploy target by its id; a deploy that names no worker still goes to the Docker worker."""
        from app.main import _resolve_worker_id

        workers = [
            {"id": 1, "status": "online", "url": "http://192.168.1.1:8081"},
            {
                "id": 2,
                "status": "online",
                "url": "http://192.168.1.2:8086",
                "system_info": json.dumps({"device_type": "desktop"}),
            },
        ]
        with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers):
            assert asyncio.run(_resolve_worker_id(None)) == 1


class TestGetAllWorkerContainers:
    def test_docker_containers(self):
        from app.main import _get_all_worker_containers

        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "honeygain", "name": "hg", "status": "running"}]),
                "apps": "[]",
            }
        ]
        with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers):
            result = asyncio.run(_get_all_worker_containers())
        assert len(result) == 1
        assert result[0]["slug"] == "honeygain"
        assert result[0]["deployed_by"] == "w1"

    def test_android_apps(self):
        from app.main import _get_all_worker_containers

        workers = [
            {
                "id": 2,
                "name": "phone",
                "status": "online",
                "system_info": json.dumps({"device_type": "android"}),
                "containers": "[]",
                "apps": json.dumps([{"slug": "earnapp", "running": True}]),
            }
        ]
        with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers):
            result = asyncio.run(_get_all_worker_containers())
        assert len(result) == 1
        assert result[0]["slug"] == "earnapp"
        assert result[0]["_is_android"] is True

    @pytest.mark.parametrize(
        ("system_info", "url", "can_command", "report_only"),
        [
            # A joined Desktop never sends docker_available: its command URL decides.
            ({"device_type": "desktop"}, "http://192.168.1.30:8086", True, False),
            ({"device_type": "desktop"}, "", False, True),
            # Docker workers keep what they had: Docker access decides, URL or not.
            ({"docker_available": True}, "", True, False),
            ({"docker_available": False}, "http://192.168.1.1:8081", False, False),
        ],
    )
    def test_which_copies_take_commands(self, system_info, url, can_command, report_only):
        from app.main import _get_all_worker_containers

        workers = [
            {
                "id": 3,
                "name": "box",
                "status": "online",
                "url": url,
                "system_info": json.dumps(system_info),
                "containers": json.dumps([{"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running"}]),
                "apps": "[]",
            }
        ]
        with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers):
            [copy] = asyncio.run(_get_all_worker_containers())
        assert copy["_can_command"] is can_command
        assert copy["_desktop_report_only"] is report_only

    def test_the_report_only_tag_gives_every_reason_a_desktop_sends_no_url(self):
        """The switch, the Windows Firewall rule and a private or Tailscale address all decide it."""
        node = shutil.which("node")
        if node is None:
            pytest.skip("node is not installed")
        fleet = Path(__file__).resolve().parents[1] / "app/templates/fleet.html"
        script = r"""
const source = require('node:fs').readFileSync(process.argv[1], 'utf8');
function extract(name) {
    const start = source.indexOf('  function ' + name + '(');
    const end = source.indexOf('\n  }\n', start);
    if (start < 0 || end < 0) throw new Error('Cannot find Fleet function ' + name);
    return source.slice(start, end + 4);
}
const rows = {querySelectorAll: () => []};
const renderWorkers = new Function('document', 'CP', 'brk', '_isOwner', '_isolation',
    ['countWorkerNames', 'esc', 'renderMiners', 'renderWorkers'].map(extract).join('\n') + '\nreturn renderWorkers;'
)({getElementById: () => rows}, {fmtTimestamp: () => ({title: '', text: ''})}, String, false, {});
renderWorkers([{id: 1, name: 'Desk', status: 'offline', system_info: {device_type: 'desktop'}}]);
process.stdout.write(rows.innerHTML);
"""
        rendered = subprocess.run(
            [node, *NODE_T, "-e", script, str(fleet)], capture_output=True, text=True, check=True, timeout=30
        )

        titles = []

        class FlagParser(HTMLParser):
            def handle_starttag(self, tag, attrs):
                if tag == "span" and "flag" in (dict(attrs).get("class") or "").split():
                    titles.append(next((value for name, value in attrs if name == "title"), ""))

        FlagParser().feed(rendered.stdout)
        [title] = titles
        for reason in (
            '"can start and stop services on this computer"',
            "Windows Firewall",
            "private network or Tailscale address",
        ):
            assert reason in title, title

    def test_offline_workers_skipped(self):
        """CashPilot-1xg: this fed a worker with NO containers.

        Removing the `status != "online"` skip therefore still produced [] and
        the test passed — it asserted nothing about the skip it is named for.
        The offline worker now HAS a container, so deleting the skip leaks it
        into the result and the test fails.
        """
        from app.main import _get_all_worker_containers

        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "offline",
                "system_info": '{"docker_available": true}',
                "containers": '[{"slug": "honeygain", "status": "running"}]',
                "apps": "[]",
            }
        ]
        with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers):
            result = asyncio.run(_get_all_worker_containers())
        assert result == [], "an offline worker's containers leaked into the live view"

    def test_online_workers_are_included(self):
        """The control: without it the test above passes if NOTHING is returned."""
        from app.main import _get_all_worker_containers

        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": '{"docker_available": true}',
                "containers": '[{"slug": "honeygain", "status": "running"}]',
                "apps": "[]",
            }
        ]
        with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers):
            result = asyncio.run(_get_all_worker_containers())
        assert [c["slug"] for c in result] == ["honeygain"]

    def test_a_container_with_no_status_reads_as_unknown(self):
        """CashPilot-1xg, second half: no test supplied a container without a status.

        `c.get("status", "unknown")` is the rule that stops an unreadable
        container from rendering as running, and nothing exercised the default.
        """
        from app.main import _get_all_worker_containers

        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": '{"docker_available": true}',
                "containers": '[{"slug": "honeygain"}]',
                "apps": "[]",
            }
        ]
        with patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers):
            result = asyncio.run(_get_all_worker_containers())
        assert result[0]["status"] == "unknown", "a container with no status must not read as running"


# ---------------------------------------------------------------------------
# Auth routes
# ---------------------------------------------------------------------------


class TestLoginRoute:
    def test_login_page_redirects_to_onboarding_if_no_users(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.get("/login", follow_redirects=False)
            assert resp.status_code == 303
            assert "/onboarding" in resp.headers["location"]

    def test_login_page_redirects_to_home_if_logged_in(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
        ):
            resp = client.get("/login", follow_redirects=False)
            assert resp.status_code == 303
            assert resp.headers["location"] == "/"

    def test_login_page_renders(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
        ):
            resp = client.get("/login")
            assert resp.status_code == 200
            assert "autofocus" in resp.text.split('id="username"', 1)[1].split(">", 1)[0]
            assert "autofocus" not in resp.text.split('id="password"', 1)[1].split(">", 1)[0]

    def test_login_success(self, client):
        user = {"id": 1, "username": "admin", "password": "hashed", "role": "owner"}
        with (
            patch("app.main.database.get_user_by_username", new_callable=AsyncMock, return_value=user),
            patch("app.main.auth.verify_password", return_value=True),
            patch("app.main.auth.create_session_token", return_value="tok"),
            patch("app.main.auth.set_session_cookie", side_effect=_set_session_cookie) as mock_cookie,
        ):
            resp = client.post("/login", data={"username": "admin", "password": "pass"}, follow_redirects=False)
            assert resp.status_code == 303
            mock_cookie.assert_called_once()

    def test_login_bad_password(self, client):
        user = {"id": 1, "username": "admin", "password": "hashed", "role": "owner"}
        with (
            patch("app.main.database.get_user_by_username", new_callable=AsyncMock, return_value=user),
            patch("app.main.auth.verify_password", return_value=False),
        ):
            resp = client.post("/login", data={"username": "admin", "password": "wrong"})
            assert resp.status_code == 401

    def test_failed_login_keeps_only_the_escaped_username(self, client):
        secret = "-".join(("never", "echo", "this"))
        with patch("app.main.database.get_user_by_username", new_callable=AsyncMock, return_value=None):
            resp = client.post("/login", data={"username": 'walker"&', "password": secret})
        assert resp.status_code == 401
        username = resp.text.split('id="username"', 1)[1].split(">", 1)[0]
        assert 'value="walker&#34;&amp;"' in username
        assert "autofocus" not in username
        assert "autofocus" in resp.text.split('id="password"', 1)[1].split(">", 1)[0]
        assert secret not in resp.text

    def test_login_unknown_user(self, client):
        with patch("app.main.database.get_user_by_username", new_callable=AsyncMock, return_value=None):
            resp = client.post("/login", data={"username": "nope", "password": "x"})
            assert resp.status_code == 401


class TestRegisterRoute:
    @pytest.fixture(autouse=True)
    def _armed_setup_token(self):
        """First-run setup fails closed without a token, so arm one (issue #721)."""
        from app import setup_token

        setup_token.set_active("the-token")
        yield

    def test_register_page_first_user(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.get("/register")
            assert resp.status_code == 200

    def test_register_page_non_owner_redirects(self, client):
        with (
            _auth_viewer(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
        ):
            resp = client.get("/register", follow_redirects=False)
            assert resp.status_code == 303

    def test_register_first_user_success(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.get_user_by_username", new_callable=AsyncMock, return_value=None),
            patch("app.main.auth.hash_password", return_value="hashed"),
            patch("app.main.database.create_first_owner", new_callable=AsyncMock, return_value=1),
            patch("app.main.database.delete_config_keys", new_callable=AsyncMock),
            patch("app.main.auth.create_session_token", return_value="tok"),
            patch("app.main.auth.set_session_cookie", side_effect=_set_session_cookie) as mock_cookie,
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "admin",
                    "password": "password123",
                    "password_confirm": "password123",
                    "setup_token": "the-token",
                },
                follow_redirects=False,
            )
            assert resp.status_code == 303
            mock_cookie.assert_called_once()

    def test_register_first_user_requires_setup_token(self, client):
        # When a first-run setup token is active, registering without it is refused
        # (the proxy-independent gate against a public visitor seizing the owner).
        from app import setup_token

        setup_token.set_active("the-token")
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "admin",
                    "password": "password123",
                    "password_confirm": "password123",
                },
                follow_redirects=False,
            )
            assert resp.status_code == 403

    def test_register_first_user_with_setup_token_clears_it(self, client):
        from app import setup_token

        setup_token.set_active("the-token")
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.get_user_by_username", new_callable=AsyncMock, return_value=None),
            patch("app.main.auth.hash_password", return_value="hashed"),
            patch("app.main.database.create_first_owner", new_callable=AsyncMock, return_value=1),
            patch("app.main.database.delete_config_keys", new_callable=AsyncMock) as del_keys,
            patch("app.main.auth.create_session_token", return_value="tok"),
            patch("app.main.auth.set_session_cookie", side_effect=_set_session_cookie) as mock_cookie,
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "admin",
                    "password": "password123",
                    "password_confirm": "password123",
                    "setup_token": "the-token",
                },
                follow_redirects=False,
            )
            assert resp.status_code == 303
            mock_cookie.assert_called_once()
            del_keys.assert_awaited_once_with(["_setup_token"])
            assert setup_token.active() is None

    def test_register_password_mismatch(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "admin",
                    "password": "password123",
                    "password_confirm": "different",
                    "setup_token": "the-token",
                },
            )
            assert resp.status_code == 400

    def test_register_password_too_short(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "admin",
                    "password": "short",
                    "password_confirm": "short",
                    "setup_token": "the-token",
                },
            )
            assert resp.status_code == 400

    def test_register_bad_username(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "a",
                    "password": "password123",
                    "password_confirm": "password123",
                    "setup_token": "the-token",
                },
            )
            assert resp.status_code == 400

    def test_register_duplicate_username(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
            patch("app.main.database.get_user_by_username", new_callable=AsyncMock, return_value={"id": 1}),
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "admin",
                    "password": "password123",
                    "password_confirm": "password123",
                    "setup_token": "the-token",
                },
            )
            assert resp.status_code == 400

    def test_register_non_first_user_non_owner_forbidden(self, client):
        with (
            _auth_viewer(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
        ):
            resp = client.post(
                "/register",
                data={
                    "username": "new",
                    "password": "password123",
                    "password_confirm": "password123",
                },
            )
            assert resp.status_code == 403


class TestLogout:
    def test_logout_redirects(self, client):
        with patch("app.main.auth.clear_session_cookie", side_effect=lambda r, *_: r):
            resp = client.post("/logout", follow_redirects=False)
            assert resp.status_code == 303


# ---------------------------------------------------------------------------
# Page routes
# ---------------------------------------------------------------------------


class TestPageRoutes:
    def test_dashboard_not_logged_in_no_users(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.get("/", follow_redirects=False)
            assert resp.status_code == 303
            assert "/onboarding" in resp.headers["location"]

    def test_dashboard_not_logged_in_has_users(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
        ):
            resp = client.get("/", follow_redirects=False)
            assert resp.status_code == 303
            assert "/login" in resp.headers["location"]

    def test_dashboard_logged_in(self, client):
        with _auth_owner():
            resp = client.get("/")
            assert resp.status_code == 200

    def test_setup_page(self, client):
        with _auth_owner():
            resp = client.get("/setup")
            assert resp.status_code == 200

    def test_setup_page_no_auth(self, client):
        with _no_auth():
            resp = client.get("/setup", follow_redirects=False)
            assert resp.status_code == 303

    def test_catalog_page(self, client):
        with _auth_owner():
            resp = client.get("/catalog")
            assert resp.status_code == 200

    def test_catalog_no_auth(self, client):
        with _no_auth():
            resp = client.get("/catalog", follow_redirects=False)
            assert resp.status_code == 303

    def test_settings_page_owner(self, client):
        with _auth_owner():
            resp = client.get("/settings")
            assert resp.status_code == 200

    def test_settings_page_non_owner(self, client):
        with _auth_viewer():
            resp = client.get("/settings")
            assert resp.status_code == 403

    def test_settings_no_auth(self, client):
        with _no_auth():
            resp = client.get("/settings", follow_redirects=False)
            assert resp.status_code == 303

    def test_fleet_page(self, client):
        with _auth_owner():
            resp = client.get("/fleet")
            assert resp.status_code == 200

    def test_fleet_add_a_box_names_desktop(self, client):
        """Add a box tells a Desktop user which screen takes the block.

        The two names are CashPilot Desktop's own screen labels
        (frontend/src/render/mode.ts): rename them there, rename them here.
        """
        with _auth_owner():
            resp = client.get("/fleet")
        assert resp.status_code == 200
        assert 'href="https://cashpilot.club/download/"' in resp.text
        assert "GeiserX/CashPilot-Desktop" not in resp.text
        assert "<strong>Join my CashPilot Club</strong>" in resp.text
        assert "Desktop 1.7.0" in resp.text
        assert "“Join my CashPilot”" in resp.text
        assert "<strong>Paste from Add a box</strong>" in resp.text

    def test_fleet_page_shows_the_ui_fleet_key(self, client):
        """The whole page renders with the key, in Add a box and in the copy script."""
        eid = "93ee8aeabc" + "b" * 54
        status = {"state": "running", "endpoint_id": eid, "short": eid[:10], "port": 8443}
        with _auth_owner(), patch("app.fleet_tls.status", return_value=status):
            resp = client.get("/fleet")
        assert resp.status_code == 200
        assert f"CASHPILOT_UI_KEY={eid}" in resp.text
        assert f'const _uiKey = "{eid}";' in resp.text
        assert "const _fleetOpen = true;" in resp.text
        assert "CASHPILOT_UI_FLEET_URL=" in resp.text
        assert 'id="fleet-port-note"' in resp.text

    def test_fleet_page_says_why_the_fleet_port_is_closed(self, client):
        status = {"state": "broken_key", "path": "/data/.identity_key", "short": None, "port": 8443}
        with _auth_owner(), patch("app.fleet_tls.status", return_value=status):
            resp = client.get("/fleet")
        assert resp.status_code == 200
        assert "<code>/data/.identity_key</code> is not a valid key" in resp.text
        assert "CASHPILOT_UI_KEY=" not in resp.text.split("<script")[0]
        assert 'const _uiKey = "";' in resp.text

    def test_fleet_page_does_not_offer_a_fleet_port_that_failed_to_open(self, client):
        """listener_failed: the key may show, but no TLS note and no fleet lines anywhere."""
        eid = "77aa11bbcc" + "d" * 54
        status = {
            "state": "listener_failed",
            "endpoint_id": eid,
            "short": eid[:10],
            "port": 8443,
            "error": "[Errno 98] Address already in use",
        }
        with _auth_owner(), patch("app.fleet_tls.status", return_value=status):
            resp = client.get("/fleet")
        assert resp.status_code == 200
        page = resp.text
        assert "The fleet port 8443 is closed: [Errno 98] Address already in use." in page
        assert "report over TLS" not in page
        assert 'id="fleet-port-note"' not in page
        block = page.split('<code id="worker-env">', 1)[1].split("</code>", 1)[0]
        assert "CASHPILOT_UI_KEY" not in block and "CASHPILOT_UI_FLEET_URL" not in block
        assert 'id="env-fleet-url"' not in page
        # The copy script builds the same block: it must leave the fleet lines out too.
        assert "const _fleetOpen = false;" in page
        assert "const fleetLines = _fleetOpen && _uiKey ?" in page

    def test_fleet_page_names_an_invalid_fleet_port_setting_cleanly(self, client):
        """An invalid CASHPILOT_FLEET_PORT has no port number: no double space where it would go."""
        status = {
            "state": "listener_failed",
            "port": None,
            "error": "CASHPILOT_FLEET_PORT must be a port number or off, not 'abc'",
        }
        with _auth_owner(), patch("app.fleet_tls.status", return_value=status):
            resp = client.get("/fleet")
        assert resp.status_code == 200
        note = resp.text.split('id="fleet-port-problem">', 1)[1].split("</p>", 1)[0]
        assert "  " not in note
        assert "The fleet port is closed: CASHPILOT_FLEET_PORT must be a port number or off" in note

    @pytest.mark.parametrize(
        ("state", "fleet_lines"),
        [("running", True), ("listener_failed", False)],
    )
    def test_the_copy_button_builds_the_block_the_page_shows(self, client, state, fleet_lines):
        """Run the rendered page's real copyWorkerEnv in node, open and closed fleet port."""
        node = shutil.which("node")
        if node is None:
            pytest.skip("node is not installed")
        eid = "4c1d" + "e" * 60
        status = {"state": state, "endpoint_id": eid, "short": eid[:10], "port": 9443, "error": "busy"}
        with _auth_owner(), patch("app.fleet_tls.status", return_value=status):
            page = client.get("/fleet").text
        start = page.index("  const _uiKey = ")
        consts = page[start : page.index("\n", page.index("  const _fleetUrl = ", start))]
        fn_start = page.index("  window.copyWorkerEnv = async function()")
        fn = page[fn_start : page.index("\n  };\n", fn_start) + 5]
        script = (
            "const window = {location: {hostname: 'ui.lan'}};\n"
            "const _loopback = false;\n" + consts + "\nlet _apiKey = '', _apiKeyNote = '', copied = null;\n"
            "async function fetchApiKey() { _apiKey = 'k-123'; }\n"
            "const document = {getElementById: () => ({textContent: 'http://ui.lan:8080'})};\n"
            "const navigator = {clipboard: {writeText: async (text) => { copied = text; }}};\n"
            "const CP = {toast() {}};\n"
            "const t = (k) => k;\n"
            "function showWorkerEnvFallback() {}\n"
            + fn
            + "\nwindow.copyWorkerEnv().then(() => process.stdout.write(JSON.stringify(copied)));\n"
        )
        out = subprocess.run([node, "-e", script], capture_output=True, text=True, check=True, timeout=30)
        copied = json.loads(out.stdout).split("\n")
        expected = ["CASHPILOT_UI_URL=http://ui.lan:8080"]
        if fleet_lines:
            expected += [f"CASHPILOT_UI_KEY={eid}", "CASHPILOT_UI_FLEET_URL=https://ui.lan:9443"]
        expected += ["CASHPILOT_API_KEY=k-123", "CASHPILOT_WORKER_NAME=server-name"]
        assert copied == expected
        # The block shown on the page carries the same keys in the same order.
        block = page.split('<code id="worker-env">', 1)[1].split("</code>", 1)[0]
        assert [line.split("=", 1)[0] for line in block.splitlines()] == [line.split("=", 1)[0] for line in copied]

    def test_fleet_no_auth(self, client):
        with _no_auth():
            resp = client.get("/fleet", follow_redirects=False)
            assert resp.status_code == 303

    def test_onboarding_page_no_users(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
        ):
            resp = client.get("/onboarding")
            assert resp.status_code == 200

    def test_onboarding_redirects_when_users_exist(self, client):
        with (
            _no_auth(),
            patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
        ):
            resp = client.get("/onboarding", follow_redirects=False)
            assert resp.status_code == 303
            assert "/login" in resp.headers["location"]


# ---------------------------------------------------------------------------
# API: Services
# ---------------------------------------------------------------------------


class TestApiServices:
    def test_api_mode(self, client):
        with _auth_owner():
            resp = client.get("/api/mode")
            assert resp.status_code == 200
            data = resp.json()
            assert data["mode"] == "ui"
            assert data["docker"] is False

    def test_api_mode_no_auth(self, client):
        with _no_auth():
            resp = client.get("/api/mode")
            assert resp.status_code == 401

    def test_api_list_services(self, client):
        with (
            _auth_owner(),
            patch("app.main.catalog.get_services", return_value=[{"slug": "hg", "name": "Honeygain"}]),
        ):
            resp = client.get("/api/services")
            assert resp.status_code == 200
            assert len(resp.json()) == 1

    def test_api_get_service(self, client):
        svc = {"slug": "hg", "name": "Honeygain", "docker": {"image": "test"}}
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", return_value=svc),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
        ):
            resp = client.get("/api/services/hg")
            assert resp.status_code == 200
            assert resp.json()["slug"] == "hg"

    def test_api_get_service_has_collector_flag(self, client):
        # honeygain has a collector; a service without one reports False.
        hg = {"slug": "honeygain", "name": "Honeygain", "docker": {"image": "test"}}
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", return_value=hg),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
        ):
            assert client.get("/api/services/honeygain").json()["has_collector"] is True
        nocol = {"slug": "nodle", "name": "Nodle", "docker": {"image": "test"}}
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", return_value=nocol),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
        ):
            assert client.get("/api/services/nodle").json()["has_collector"] is False

    def test_api_get_service_not_found(self, client):
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", return_value=None),
        ):
            resp = client.get("/api/services/nope")
            assert resp.status_code == 404

    def test_api_status(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
        ):
            resp = client.get("/api/status")
            assert resp.status_code == 200
            assert resp.json() == []

    def test_api_services_available(self, client):
        svcs = [{"slug": "hg", "name": "HG", "status": "active", "docker": {"image": "test"}}]
        with (
            _auth_owner(),
            patch("app.main.catalog.get_services", return_value=svcs),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
        ):
            resp = client.get("/api/services/available")
            assert resp.status_code == 200
            data = resp.json()
            assert len(data) == 1
            assert data[0]["deployed"] is False

    def test_api_services_available_carries_the_route_box(self, client):
        """The setup wizard's Route box needs what the detail page's gets: why not, and where it is routed."""
        svcs = [
            {"slug": "hg", "name": "HG", "status": "active", "docker": {"image": "test"}},
            {"slug": "st", "name": "ST", "status": "active", "docker": {"image": "x", "ports": ["28967:28967"]}},
        ]
        records = [
            {"slug": "hg", "worker_id": 4, "spec": {"route": {"proxy_id": 3}}},
            {"slug": "hg", "worker_id": 5, "spec": {}},
            {"slug": "hg", "worker_id": 6, "spec": None},
        ]
        with (
            _auth_owner(),
            patch("app.main.catalog.get_services", return_value=svcs),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=records),
            patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=[]),
        ):
            data = {s["slug"]: s for s in client.get("/api/services/available").json()}
        assert data["hg"]["route_refusal"] is None and data["hg"]["routes"] == {"4": 3}
        assert "published port" in data["st"]["route_refusal"] and data["st"]["routes"] == {}

    def test_api_services_available_skips_broken(self, client):
        svcs = [
            {"slug": "hg", "name": "HG", "status": "active", "docker": {"image": "test"}},
            {"slug": "dead", "name": "Dead", "status": "broken", "docker": {"image": "x"}},
        ]
        with (
            _auth_owner(),
            patch("app.main.catalog.get_services", return_value=svcs),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
        ):
            resp = client.get("/api/services/available")
            assert len(resp.json()) == 1

    def test_api_services_deployed(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
        ):
            resp = client.get("/api/services/deployed")
            assert resp.status_code == 200
            assert resp.json() == []

    def test_api_services_deployed_with_external(self, client):
        deps = [{"slug": "grass", "status": "external"}]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deps),
            patch("app.main.catalog.get_service", return_value={"name": "Grass", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            assert resp.status_code == 200
            data = resp.json()
            assert len(data) == 1
            assert data[0]["container_status"] == "external"

    def test_deployed_collector_needs_setup_when_creds_missing(self, client):
        # Repocket deployed + earning, but its collector email/password are unset
        # → needs_setup True, disconnected False.
        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "repocket", "name": "rp", "status": "running"}]),
                "apps": "[]",
            }
        ]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.catalog.get_service", return_value={"name": "Repocket", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            assert resp.status_code == 200
            row = next(r for r in resp.json() if r["slug"] == "repocket")
            assert row["collector_needs_setup"] is True
            assert row["collector_disconnected"] is False

    def test_deployed_collector_not_needs_setup_when_creds_present(self, client):
        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "repocket", "name": "rp", "status": "running"}]),
                "apps": "[]",
            }
        ]
        cfg = {"repocket_email": "me@example.com", "repocket_password": "secret"}
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value=cfg),
            patch("app.main.catalog.get_service", return_value={"name": "Repocket", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            row = next(r for r in resp.json() if r["slug"] == "repocket")
            assert row["collector_needs_setup"] is False

    def test_deployed_row_flags_unstable_on_repeated_crashes(self, client):
        """A service with >=3 crashes in the health window is flagged unstable so the
        dashboard can surface a crash-looping earner at a glance."""
        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "repocket", "name": "rp", "status": "running"}]),
                "apps": "[]",
            }
        ]
        scores = [{"slug": "repocket", "score": 30, "uptime_pct": 40, "restarts": 5, "crashes": 4}]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=scores),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.catalog.get_service", return_value={"name": "Repocket", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            assert resp.status_code == 200
            row = next(r for r in resp.json() if r["slug"] == "repocket")
            assert row["unstable"] is True
            assert row["crashes_7d"] == 4

    def test_deployed_row_not_unstable_below_threshold(self, client):
        """Fewer than 3 crashes is not flagged unstable (crashes_7d is still surfaced)."""
        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "repocket", "name": "rp", "status": "running"}]),
                "apps": "[]",
            }
        ]
        scores = [{"slug": "repocket", "score": 85, "uptime_pct": 98, "restarts": 1, "crashes": 2}]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=scores),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.catalog.get_service", return_value={"name": "Repocket", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            row = next(r for r in resp.json() if r["slug"] == "repocket")
            assert row["unstable"] is False
            assert row["crashes_7d"] == 2

    def test_deployed_disconnected_takes_precedence_over_needs_setup(self, client):
        # When the collector has actually errored, show the error state, not "needs setup".
        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "repocket", "name": "rp", "status": "running"}]),
                "apps": "[]",
            }
        ]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main._collector_alerts", [{"platform": "repocket", "error": "auth failed"}]),
            patch("app.main.catalog.get_service", return_value={"name": "Repocket", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            row = next(r for r in resp.json() if r["slug"] == "repocket")
            assert row["collector_disconnected"] is True
            assert row["collector_needs_setup"] is False

    def test_a_notice_is_shown_as_itself_not_as_a_failed_read(self, client):
        # A notice rides on a reading that succeeded (an unlinked device, an
        # unreachable node); "can't read balance" would be false.
        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "earnapp", "name": "ea", "status": "running"}]),
                "apps": "[]",
            }
        ]
        notice = "A deployed device is not on your EarnApp account and earns for nobody."
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main._collector_alerts", [{"kind": "notice", "platform": "earnapp", "error": notice}]),
            patch("app.main.catalog.get_service", return_value={"name": "EarnApp", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            row = next(r for r in resp.json() if r["slug"] == "earnapp")
            assert row["collector_disconnected"] is False
            assert row["collector_notice"] == notice

    @pytest.mark.parametrize(
        ("kind", "expected"),
        [
            # A payout question exists because the balance was read and fell.
            ("payout", False),
            # A flatline exists because the balance was read and did not move.
            ("flatline", False),
            # The one kind that does mean the read failed.
            ("collector", True),
        ],
    )
    def test_only_a_collector_alert_reads_as_cant_read_balance(self, client, kind, expected):
        workers = [
            {
                "id": 1,
                "name": "w1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True}),
                "containers": json.dumps([{"slug": "traffmonetizer", "name": "tm", "status": "running"}]),
                "apps": "[]",
            }
        ]
        alert = {"kind": kind, "platform": "traffmonetizer", "error": "Balance dropped: did you get paid?"}
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main._collector_alerts", [alert]),
            patch("app.main.catalog.get_service", return_value={"name": "Traffmonetizer", "category": "bandwidth"}),
        ):
            resp = client.get("/api/services/deployed")
            row = next(r for r in resp.json() if r["slug"] == "traffmonetizer")
            assert row["collector_disconnected"] is expected

    def test_collector_needs_setup_helper(self):
        # Service with no collector → never needs setup.
        from app.main import _collector_needs_setup

        assert _collector_needs_setup("not-a-service", {}) is False
        # Optional-only collector (storj: ?api_url) → not "needs setup" when blank.
        assert _collector_needs_setup("storj", {}) is False
        # Required creds absent → needs setup; present → not.
        assert _collector_needs_setup("honeygain", {}) is True
        assert _collector_needs_setup("honeygain", {"honeygain_email": "a", "honeygain_password": "b"}) is False
        # Discontinued service → never needs setup.
        assert _collector_needs_setup("repocket", {}) is False


# ---------------------------------------------------------------------------
# API: Earnings
# ---------------------------------------------------------------------------


class TestApiEarnings:
    def test_api_earnings(self, client):
        with (
            _auth_owner(),
            patch(
                "app.main.database.get_earnings_summary",
                new_callable=AsyncMock,
                return_value=[{"platform": "hg", "balance": 5.0, "currency": "USD"}],
            ),
        ):
            resp = client.get("/api/earnings")
            assert resp.status_code == 200
            assert len(resp.json()) == 1

    def test_api_earnings_summary(self, client):
        summary = {"total": 10.0, "today": 1.0, "month": 5.0, "today_change": 0.5}
        with (
            _auth_owner(),
            patch("app.main.database.get_earnings_dashboard_summary", new_callable=AsyncMock, return_value=summary),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
        ):
            resp = client.get("/api/earnings/summary")
            assert resp.status_code == 200
            data = resp.json()
            assert "total" in data
            assert "active_services" in data

    def test_api_earnings_daily(self, client):
        with (
            _auth_owner(),
            patch(
                "app.main.database.get_daily_earnings",
                new_callable=AsyncMock,
                return_value=[{"date": "2026-01-01", "amount": 1.0}],
            ),
        ):
            resp = client.get("/api/earnings/daily?days=7")
            assert resp.status_code == 200

    def test_api_earnings_daily_invalid_days(self, client):
        with _auth_owner():
            resp = client.get("/api/earnings/daily?days=0")
            assert resp.status_code == 400

    def test_api_earnings_breakdown(self, client):
        rows = [{"platform": "hg", "balance": 5.0, "prev_balance": 4.0, "currency": "USD", "date": "2026-01-01"}]
        svc = {"name": "Honeygain", "cashout": {"min_amount": 20, "method": "paypal"}}
        with (
            _auth_owner(),
            patch("app.main.database.get_earnings_per_service", new_callable=AsyncMock, return_value=rows),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.catalog.get_service", return_value=svc),
        ):
            resp = client.get("/api/earnings/breakdown")
            assert resp.status_code == 200
            data = resp.json()
            assert len(data) == 1
            assert data[0]["delta"] == 1.0

    def test_api_earnings_history(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_earnings_history", new_callable=AsyncMock, return_value=[]),
        ):
            resp = client.get("/api/earnings/history?period=week")
            assert resp.status_code == 200

    def test_api_earnings_history_invalid_period(self, client):
        with _auth_owner():
            resp = client.get("/api/earnings/history?period=invalid")
            assert resp.status_code == 400

    def test_api_health_scores(self, client):
        scores = [{"slug": "hg", "score": 95, "uptime_pct": 99, "restarts": 0}]
        svc = {"name": "Honeygain"}
        with (
            _auth_owner(),
            patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=scores),
            patch("app.main.catalog.get_service", return_value=svc),
        ):
            resp = client.get("/api/health/scores?days=7")
            assert resp.status_code == 200

    def test_api_health_scores_invalid_days(self, client):
        with _auth_owner():
            resp = client.get("/api/health/scores?days=0")
            assert resp.status_code == 400

    def test_api_collect_trigger(self, client):
        with _auth_writer():
            resp = client.post("/api/collect")
            assert resp.status_code == 200
            assert resp.json()["status"] == "collection_started"

    def test_api_collector_alerts(self, client):
        with _auth_owner():
            resp = client.get("/api/collector-alerts")
            assert resp.status_code == 200

    def test_api_exchange_rates(self, client):
        rates = {"fiat": {"USD": 1.0}, "crypto_usd": {}, "last_updated": None}
        with (
            _auth_owner(),
            patch("app.main.exchange_rates.get_all", return_value=rates),
        ):
            resp = client.get("/api/exchange-rates")
            assert resp.status_code == 200
            assert "fiat" in resp.json()


# ---------------------------------------------------------------------------
# API: Compose
# ---------------------------------------------------------------------------


class TestApiCompose:
    def test_api_compose_single(self, client):
        svc = {"slug": "hg", "name": "Honeygain", "docker": {"image": "test"}}
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", return_value=svc),
            patch(
                "app.main.compose_generator.generate_compose_single", return_value="services:\n  hg:\n    image: test"
            ),
        ):
            resp = client.get("/api/compose/hg")
            assert resp.status_code == 200
            assert "services" in resp.text

    def test_api_compose_single_not_found(self, client):
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", return_value=None),
        ):
            resp = client.get("/api/compose/nope")
            assert resp.status_code == 404

    def test_api_compose_multi(self, client):
        with (
            _auth_owner(),
            patch("app.main.compose_generator.generate_compose_multi", return_value="services:\n  multi: {}"),
        ):
            resp = client.post("/api/compose", json={"slugs": ["a", "b"]})
            assert resp.status_code == 200

    def test_api_compose_all(self, client):
        with (
            _auth_owner(),
            patch("app.main.compose_generator.generate_compose_all", return_value="services:\n  all: {}"),
        ):
            resp = client.get("/api/compose")
            assert resp.status_code == 200


# ---------------------------------------------------------------------------
# API: Config
# ---------------------------------------------------------------------------


class TestApiConfig:
    def test_api_get_config(self, client):
        masked = {"honeygain_email": "a@b.com", "_secrets": {"honeygain_password": True}}
        with (
            _auth_owner(),
            patch("app.main.database.get_config_masked", new_callable=AsyncMock, return_value=masked),
        ):
            resp = client.get("/api/config")
            assert resp.status_code == 200
            assert resp.json() == masked

    def test_api_get_config_masks_secrets(self, client):
        """Secret keys must be absent at top level and only present (as bool) in _secrets."""
        masked = {
            "honeygain_email": "a@b.com",
            "_secrets": {"honeygain_password": True, "grass_access_token": False},
        }
        with (
            _auth_owner(),
            patch("app.main.database.get_config_masked", new_callable=AsyncMock, return_value=masked),
        ):
            resp = client.get("/api/config")
            assert resp.status_code == 200
            data = resp.json()
            # Non-secret value present at top level
            assert data["honeygain_email"] == "a@b.com"
            # Secret values absent from top level
            assert "honeygain_password" not in data
            assert "grass_access_token" not in data
            # Presence reported as bool under _secrets
            assert data["_secrets"]["honeygain_password"] is True
            assert data["_secrets"]["grass_access_token"] is False

    def test_a_rent_is_stored_with_its_currency_and_the_tariff_is_untouched(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.set_config_bulk", new_callable=AsyncMock) as mock_set,
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={"power_currency": "EUR"}),
            patch("app.main.catalog.get_service", return_value=None),
        ):
            resp = client.post("/api/config", json={"data": {"worker_c1_rent": "7", "worker_c1_rent_currency": "gbp"}})
        assert resp.status_code == 200
        written = mock_set.call_args.args[0]
        assert written["worker_c1_rent"] == "7"
        assert written["worker_c1_rent_currency"] == "GBP"
        assert "power_currency" not in written

    def test_clearing_a_rent_clears_its_currency(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.set_config_bulk", new_callable=AsyncMock) as mock_set,
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.catalog.get_service", return_value=None),
        ):
            resp = client.post("/api/config", json={"data": {"worker_c1_rent": ""}})
        assert resp.status_code == 200
        assert mock_set.call_args.args[0]["worker_c1_rent_currency"] == ""

    @pytest.mark.parametrize("code", ["euro", "E1R", "€"])
    def test_a_rent_currency_that_is_not_a_code_is_refused(self, client, code):
        with (
            _auth_owner(),
            patch("app.main.database.set_config_bulk", new_callable=AsyncMock) as mock_set,
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        ):
            resp = client.post("/api/config", json={"data": {"worker_c1_rent": "7", "worker_c1_rent_currency": code}})
        assert resp.status_code == 400
        mock_set.assert_not_called()

    @pytest.mark.parametrize("price_key", ["power_price_per_kwh", "electricity_price_per_kwh"])
    def test_clearing_a_tariff_saved_by_another_tab_returns_cleared(self, client, price_key):
        data = {"power_currency": "GBP", "power_price_per_kwh": "", "electricity_price_per_kwh": ""}
        with (
            _auth_owner(),
            patch("app.main.database.set_config_bulk", new_callable=AsyncMock) as save,
            patch(
                "app.main.database.set_tariff_config", new_callable=AsyncMock, return_value={"status": "cleared"}
            ) as clear,
            patch("app.main.database.get_config", new_callable=AsyncMock, side_effect=[{price_key: "0.25"}, data]),
        ):
            resp = client.post("/api/config", json={"data": data})
        assert resp.status_code == 200
        assert resp.json() == {"status": "cleared"}
        clear.assert_awaited_once_with(data, None)
        save.assert_not_called()

    @pytest.mark.parametrize(
        ("canonical", "legacy", "saved_currency", "seen_price", "seen_currency", "expected_status"),
        [
            ("", "", "", "", "", "saved"),
            ("0.25", "", "EUR", "", "", "conflict"),
            ("0.25", "", "GBP", "", "GBP", "conflict"),
            ("", "0.25", "GBP", "", "GBP", "conflict"),
            ("0.25", "", "USD", "0.25", "GBP", "conflict"),
            ("", "0.25", "GBP", "0.25", "GBP", "cleared"),
            ("0.25", "0.50", "GBP", "0.25", "GBP", "cleared"),
        ],
    )
    @pytest.mark.asyncio
    async def test_a_clear_compares_the_tariff_the_tab_saw(
        self, tmp_path, monkeypatch, canonical, legacy, saved_currency, seen_price, seen_currency, expected_status
    ):
        from app import database

        monkeypatch.setattr(database, "DB_DIR", tmp_path)
        monkeypatch.setattr(database, "DB_PATH", tmp_path / "config.db")
        settings = {
            "power_price_per_kwh": canonical,
            "electricity_price_per_kwh": legacy,
            "power_currency": saved_currency,
        }
        try:
            await database.init_db()
            await database.set_config_bulk(settings)
            before = await database.get_config()
            # A rejected clear must leave the tariff's timestamps alone as well.
            db = await database._get_db()
            await db.execute("UPDATE config SET updated_at = '2020-01-01 00:00:00'")
            await db.commit()
            stamps = await database.get_config_updated_at()
            data = {}
            if seen_price or seen_currency:
                data = {"power_price_per_kwh": "", "electricity_price_per_kwh": "", "power_currency": "EUR"}
            with _auth_owner():
                async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as session:
                    response = await session.post(
                        "/api/config",
                        json={"data": data, "expected_tariff": {"price": seen_price, "currency": seen_currency}},
                    )

            assert response.status_code == 200
            if expected_status == "conflict":
                assert response.json() == {
                    "status": "conflict",
                    "saved": False,
                    "power_price_per_kwh": canonical or legacy,
                    "power_currency": saved_currency,
                }
                assert await database.get_config() == before
                assert await database.get_config_updated_at() == stamps
            else:
                assert response.json() == {"status": expected_status}
                assert await database.get_config() == before | data
                if not data:
                    assert await database.get_config_updated_at() == stamps
        finally:
            await database.close_shared()

    @pytest.mark.asyncio
    @pytest.mark.parametrize(
        ("prices", "data", "seen_price", "status"),
        [
            pytest.param(
                {"power_price_per_kwh": "0.73"}, {"power_price_per_kwh": ""}, "0.25", "conflict", id="canonical-clear"
            ),
            pytest.param(
                {"electricity_price_per_kwh": "0.73"},
                {"electricity_price_per_kwh": ""},
                "0.25",
                "conflict",
                id="legacy-clear",
            ),
            pytest.param(
                {"power_price_per_kwh": "0.73"}, {"power_price_per_kwh": "0.90"}, "0.25", "conflict", id="price-edit"
            ),
            pytest.param(
                {"power_price_per_kwh": "0.73"}, {"power_currency": "USD"}, "0.25", "conflict", id="currency-edit"
            ),
            pytest.param(
                {"power_price_per_kwh": "0.73", "electricity_price_per_kwh": "0.60"},
                {"electricity_price_per_kwh": ""},
                "0.25",
                "conflict",
                id="inactive-key-clear",
            ),
            pytest.param(
                {"power_price_per_kwh": "0.73", "electricity_price_per_kwh": "0.60"},
                {"power_price_per_kwh": ""},
                "0.73",
                "saved",
                id="expose-legacy",
            ),
            pytest.param(
                {"power_price_per_kwh": "0.73"}, {"power_price_per_kwh": ""}, "0.73", "cleared", id="matching-clear"
            ),
            pytest.param(
                {"power_price_per_kwh": "0.73"}, {"power_price_per_kwh": ""}, None, "saved", id="unconditional-clear"
            ),
            pytest.param(
                {"power_price_per_kwh": "0.73"}, {"worker_c1_rent": "7"}, "0.25", "saved", id="unrelated-edit"
            ),
        ],
    )
    async def test_tariff_precondition_covers_partial_writes(
        self, tmp_path, monkeypatch, prices, data, seen_price, status
    ):
        from app import database

        monkeypatch.setattr(database, "DB_DIR", tmp_path)
        monkeypatch.setattr(database, "DB_PATH", tmp_path / "config.db")
        try:
            await database.init_db()
            await database.set_config_bulk(prices | {"power_currency": "GBP"})
            before = await database.get_config()
            payload = {"data": data}
            if seen_price is not None:
                payload["expected_tariff"] = {"price": seen_price, "currency": "GBP"}
            with _auth_owner():
                async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as session:
                    response = await session.post("/api/config", json=payload)

            assert response.status_code == 200
            assert await database.get_config() == (before if status == "conflict" else before | data)
            assert response.json()["status"] == status
        finally:
            await database.close_shared()

    @pytest.mark.asyncio
    @pytest.mark.parametrize(
        ("data", "status", "after"),
        [
            pytest.param(
                {"power_price_per_kwh": "0.32", "power_currency": "GBP"},
                "conflict",
                {"power_price_per_kwh": "0.49", "power_currency": "EUR"},
                id="stale-currency-only",
            ),
            pytest.param(
                {"power_price_per_kwh": "0.49", "power_currency": "GBP"},
                "saved",
                {"power_price_per_kwh": "0.49", "power_currency": "GBP"},
                id="fresh-currency-only",
            ),
            pytest.param(
                {"power_price_per_kwh": "", "power_currency": "EUR", "electricity_price_per_kwh": ""},
                "cleared",
                {"power_price_per_kwh": "", "power_currency": "EUR"},
                id="deliberate-clear",
            ),
        ],
    )
    async def test_fleet_tariff_body_refuses_a_stale_currency_edit(self, tmp_path, monkeypatch, data, status, after):
        """N01-r2: the Fleet tab posts the tariff it loaded with every tariff write.

        The stale case is tab A (loaded 0.32 EUR) changing only the currency
        after tab B saved 0.49 EUR. The fresh cases loaded 0.49 EUR.
        """
        from app import database

        monkeypatch.setattr(database, "DB_DIR", tmp_path)
        monkeypatch.setattr(database, "DB_PATH", tmp_path / "config.db")
        seen = "0.32" if status == "conflict" else "0.49"
        try:
            await database.init_db()
            await database.set_config_bulk({"power_price_per_kwh": "0.49", "power_currency": "EUR"})
            with _auth_owner():
                async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as session:
                    response = await session.post(
                        "/api/config", json={"data": data, "expected_tariff": {"price": seen, "currency": "EUR"}}
                    )

            assert response.status_code == 200
            assert response.json()["status"] == status
            stored = await database.get_config()
            assert {key: stored.get(key) for key in after} == after
        finally:
            await database.close_shared()

    @pytest.mark.asyncio
    async def test_tariff_conflict_rejects_the_entire_config_write(self, tmp_path, monkeypatch):
        from app import database
        from app.collectors import fully_configured_slugs

        monkeypatch.setattr(database, "DB_DIR", tmp_path)
        monkeypatch.setattr(database, "DB_PATH", tmp_path / "config.db")
        try:
            await database.init_db()
            await database.set_config_bulk(
                {
                    "power_price_per_kwh": "0.73",
                    "power_currency": "GBP",
                    "honeygain_email": "owner@example.com",
                    "honeygain_password": "old-password",
                }
            )
            await database.save_deployment(slug="honeygain", container_id="", status="external")
            await database.remove_deployment("honeygain")
            before = await database.get_config()
            data = {
                "power_price_per_kwh": "",
                "electricity_price_per_kwh": "",
                "power_currency": "EUR",
                "worker_c1_rent": "7",
                "worker_c1_rent_currency": "GBP",
                "worker_c1_heat": "resistive",
                "worker_c1_heat_months": "1,2",
                "honeygain_password": "new-password",
            }
            assert "honeygain" in fully_configured_slugs(before | data)
            with _auth_owner():
                async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as session:
                    response = await session.post(
                        "/api/config", json={"data": data, "expected_tariff": {"price": "0.25", "currency": "EUR"}}
                    )

            assert response.status_code == 200
            assert await database.get_config() == before
            assert "honeygain" in await database.removed_slugs()
            assert await database.get_deployment("honeygain") is None
            assert response.json() == {
                "status": "conflict",
                "saved": False,
                "power_price_per_kwh": "0.73",
                "power_currency": "GBP",
            }
        finally:
            await database.close_shared()

    @pytest.mark.asyncio
    async def test_concurrent_clears_report_an_actual_clear_only_once(self, tmp_path, monkeypatch):
        import aiosqlite

        from app import database

        monkeypatch.setattr(database, "DB_DIR", tmp_path)
        monkeypatch.setattr(database, "DB_PATH", tmp_path / "config.db")
        try:
            await database.init_db()
            await database.set_config("electricity_price_per_kwh", "0.25")

            execute = aiosqlite.Connection._execute
            read_started = asyncio.Event()
            competing_write = asyncio.Event()

            async def overlap_reads(conn, operation, *args, **kwargs):
                sql = args[0] if operation.__name__ == "execute" and args else ""
                if sql == "BEGIN IMMEDIATE" and read_started.is_set():
                    # The second request has reached the write lock. Let the first commit.
                    competing_write.set()
                result = await execute(conn, operation, *args, **kwargs)
                if "FROM config WHERE key IN" in sql:
                    if read_started.is_set():
                        # Without the lock, both statements can see the old price.
                        competing_write.set()
                    else:
                        read_started.set()
                        await competing_write.wait()
                return result

            monkeypatch.setattr(aiosqlite.Connection, "_execute", overlap_reads)
            data = {"power_price_per_kwh": "", "electricity_price_per_kwh": "", "power_currency": "EUR"}
            with _auth_owner():
                async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as session:
                    first = asyncio.create_task(session.post("/api/config", json={"data": data}))
                    try:
                        await asyncio.wait_for(read_started.wait(), timeout=10)
                        responses = await asyncio.wait_for(
                            asyncio.gather(first, session.post("/api/config", json={"data": data})), timeout=10
                        )
                    finally:
                        competing_write.set()
                        await asyncio.gather(first, return_exceptions=True)

            assert [response.status_code for response in responses] == [200, 200]
            assert [response.json() for response in responses] == [{"status": "cleared"}, {"status": "saved"}]
        finally:
            await database.close_shared()

    def test_api_set_config(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.set_config_bulk", new_callable=AsyncMock),
            # Completeness is judged against the MERGED config, so the endpoint
            # reads it back after writing.
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.catalog.get_service", return_value=None),
        ):
            resp = client.post("/api/config", json={"data": {"key": "value"}})
            assert resp.status_code == 200
            assert resp.json()["status"] == "saved"

    def test_api_set_config_creates_external_deployment(self, client):
        svc = {"slug": "grass", "docker": {}}
        with (
            _auth_owner(),
            patch("app.main.database.set_config_bulk", new_callable=AsyncMock),
            # The save also writes the earnings login; mock it so the Grass
            # login does not leak into the shared test database.
            patch("app.main.database.set_earnings_login", new_callable=AsyncMock),
            patch(
                "app.main.database.get_config",
                new_callable=AsyncMock,
                return_value={"grass_access_token": "tok"},
            ),
            patch("app.main.catalog.get_service", return_value=svc),
            patch("app.main.database.get_deployment", new_callable=AsyncMock, return_value=None),
            patch("app.main.database.save_deployment", new_callable=AsyncMock) as mock_save,
        ):
            resp = client.post("/api/config", json={"data": {"grass_access_token": "tok"}})
            assert resp.status_code == 200
            mock_save.assert_called_once()

    def test_api_clear_service_config(self, client):
        svc = {"slug": "grass", "docker": {}}
        with (
            _auth_owner(),
            patch("app.main.database.delete_config_keys", new_callable=AsyncMock),
            patch("app.main.catalog.get_service", return_value=svc),
            patch("app.main.database.get_deployment", new_callable=AsyncMock, return_value=None),
            patch("app.main.database.remove_deployment", new_callable=AsyncMock),
        ):
            resp = client.delete("/api/config/grass")
            assert resp.status_code == 200

    def test_api_clear_config_unknown_service(self, client):
        with _auth_owner():
            resp = client.delete("/api/config/nonexistent")
            assert resp.status_code == 404


# ---------------------------------------------------------------------------
# API: Users
# ---------------------------------------------------------------------------


class TestApiUsers:
    def test_api_list_users(self, client):
        users = [{"id": 1, "username": "admin", "role": "owner"}]
        with (
            _auth_owner(),
            patch("app.main.database.list_users", new_callable=AsyncMock, return_value=users),
        ):
            resp = client.get("/api/users")
            assert resp.status_code == 200
            assert len(resp.json()) == 1

    def test_api_update_user_role(self, client):
        user = {"id": 2, "username": "bob", "role": "viewer"}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=user),
            patch("app.main.database.update_user_role", new_callable=AsyncMock),
            patch("app.main.database.revoke_user_sessions", new_callable=AsyncMock) as revoke,
            patch("app.main.auth.set_user_pwd_epoch") as set_epoch,
        ):
            resp = client.patch("/api/users/2", json={"role": "writer"})
            assert resp.status_code == 200
            revoke.assert_awaited_once_with(2, ANY)
            revoked_at = revoke.await_args.args[1]
            assert isinstance(revoked_at, float) and revoked_at > 0
            set_epoch.assert_called_once_with(2, revoked_at)

    def test_api_update_user_invalid_role(self, client):
        with _auth_owner():
            resp = client.patch("/api/users/2", json={"role": "superadmin"})
            assert resp.status_code == 400

    def test_api_update_user_not_found(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=None),
        ):
            resp = client.patch("/api/users/99", json={"role": "writer"})
            assert resp.status_code == 404

    def test_api_update_user_demote_self(self, client):
        user = {"id": 1, "username": "admin", "role": "owner"}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=user),
        ):
            resp = client.patch("/api/users/1", json={"role": "viewer"})
            assert resp.status_code == 400

    def test_api_update_user_demote_last_owner(self, client):
        user = {"id": 2, "username": "admin2", "role": "owner"}
        all_users = [{"id": 2, "username": "admin2", "role": "owner"}]
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=user),
            patch("app.main.database.list_users", new_callable=AsyncMock, return_value=all_users),
        ):
            resp = client.patch("/api/users/2", json={"role": "viewer"})
            assert resp.status_code == 400

    def test_api_delete_user(self, client):
        user = {"id": 2, "username": "bob", "role": "viewer"}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=user),
            patch("app.main.database.delete_user", new_callable=AsyncMock),
            patch("app.main.database.revoke_user_sessions", new_callable=AsyncMock) as revoke,
            patch("app.main.auth.set_user_pwd_epoch") as set_epoch,
        ):
            resp = client.delete("/api/users/2")
            assert resp.status_code == 200
            revoke.assert_awaited_once_with(2, ANY)
            revoked_at = revoke.await_args.args[1]
            assert isinstance(revoked_at, float) and revoked_at > 0
            set_epoch.assert_called_once_with(2, revoked_at)

    def test_api_delete_user_self(self, client):
        with _auth_owner():
            resp = client.delete("/api/users/1")
            assert resp.status_code == 400

    def test_api_delete_user_not_found(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=None),
        ):
            resp = client.delete("/api/users/99")
            assert resp.status_code == 404


# ---------------------------------------------------------------------------
# API: Change own password (H4)
# ---------------------------------------------------------------------------


class TestChangeOwnPassword:
    def test_change_own_password_ok(self, client):
        record = {
            "id": 1,
            "username": "admin",
            "password": "x-mock-hash",
            "role": "owner",
            "password_changed_at": 123.0,
        }
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=record),
            patch("app.main.auth.verify_password", return_value=True),
            patch("app.main.auth.hash_password", return_value="hashed-new"),
            patch("app.main.database.update_user_password", new_callable=AsyncMock) as mock_upd,
            patch("app.main.auth.set_user_pwd_epoch") as mock_epoch,
            patch("app.main.auth.create_session_token", return_value="tok"),
            patch("app.main.auth.set_session_cookie", side_effect=_set_session_cookie) as mock_cookie,
        ):
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "oldpassword1", "new_password": "newpassword123"},
            )
            assert resp.status_code == 200
            mock_cookie.assert_called_once()
            assert resp.json()["status"] == "password_changed"
            mock_upd.assert_called_once_with(1, "hashed-new")
            mock_epoch.assert_called_once_with(1, 123.0)

    def test_change_own_password_remints_cookie(self, client):
        # The caller must NOT be logged out by their own password change: the
        # route re-mints the session cookie with a fresh token (iat > new epoch).
        record = {
            "id": 1,
            "username": "admin",
            "password": "x-mock-hash",
            "role": "owner",
            "password_changed_at": 123.0,
        }
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=record),
            patch("app.main.auth.verify_password", return_value=True),
            patch("app.main.auth.hash_password", return_value="hashed-new"),
            patch("app.main.database.update_user_password", new_callable=AsyncMock),
            patch("app.main.auth.set_user_pwd_epoch"),
            patch("app.main.auth.create_session_token", return_value="fresh-tok") as mock_tok,
            patch("app.main.auth.set_session_cookie", side_effect=_set_session_cookie) as mock_cookie,
        ):
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "oldpassword1", "new_password": "newpassword123"},
            )
            assert resp.status_code == 200
            mock_tok.assert_called_once_with(1, "admin", "owner")
            # set_session_cookie must be called with the freshly-minted token.
            assert mock_cookie.call_args[0][1] == "fresh-tok"

    def test_change_own_password_user_vanished(self, client):
        # Authenticated session but the user row is gone → 404, no crash.
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=None),
        ):
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "oldpassword1", "new_password": "newpassword123"},
            )
            assert resp.status_code == 404

    def test_change_own_password_wrong_current(self, client):
        record = {"id": 1, "username": "admin", "password": "x-mock-hash", "role": "owner"}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=record),
            patch("app.main.auth.verify_password", return_value=False),
        ):
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "wrong", "new_password": "newpassword123"},
            )
            assert resp.status_code == 403

    def test_change_own_password_too_short(self, client):
        record = {"id": 1, "username": "admin", "password": "x-mock-hash", "role": "owner"}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=record),
            patch("app.main.auth.verify_password", return_value=True),
        ):
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "oldpassword1", "new_password": "short"},
            )
            assert resp.status_code == 400

    def test_change_own_password_same_as_old(self, client):
        record = {"id": 1, "username": "admin", "password": "x-mock-hash", "role": "owner"}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=record),
            patch("app.main.auth.verify_password", return_value=True),
        ):
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "samepassword1", "new_password": "samepassword1"},
            )
            assert resp.status_code == 400

    def test_change_own_password_uid0_rejected(self, client):
        """API-key sessions (uid=0) cannot change a password."""
        with patch("app.main.auth.get_current_user", return_value={"uid": 0, "u": "api", "r": "owner"}):
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "x", "new_password": "newpassword123"},
            )
            assert resp.status_code == 400

    def test_change_own_password_unauthenticated(self, client):
        with _no_auth():
            resp = client.post(
                "/api/users/me/password",
                json={"current_password": "x", "new_password": "newpassword123"},
            )
            assert resp.status_code == 401


# ---------------------------------------------------------------------------
# API: Admin reset password (H4)
# ---------------------------------------------------------------------------


class TestAdminResetPassword:
    def test_admin_reset_password_owner_ok(self, client):
        target = {"id": 2, "username": "bob", "password": "hashed", "role": "viewer", "password_changed_at": 456.0}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=target),
            patch("app.main.auth.hash_password", return_value="hashed-new"),
            patch("app.main.database.update_user_password", new_callable=AsyncMock) as mock_upd,
            patch("app.main.auth.set_user_pwd_epoch") as mock_epoch,
        ):
            resp = client.post("/api/users/2/password", json={"new_password": "newpassword123"})
            assert resp.status_code == 200
            assert resp.json()["status"] == "password_set"
            mock_upd.assert_called_once_with(2, "hashed-new", unless_owner=False)
            mock_epoch.assert_called_once_with(2, 456.0)

    def test_admin_reset_password_non_owner_403(self, client):
        with _auth_writer():
            resp = client.post("/api/users/2/password", json={"new_password": "newpassword123"})
            assert resp.status_code == 403

    def test_admin_reset_password_user_not_found_404(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=None),
        ):
            resp = client.post("/api/users/99/password", json={"new_password": "newpassword123"})
            assert resp.status_code == 404

    def test_admin_reset_password_too_short(self, client):
        target = {"id": 2, "username": "bob", "password": "hashed", "role": "viewer"}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_by_id", new_callable=AsyncMock, return_value=target),
        ):
            resp = client.post("/api/users/2/password", json={"new_password": "short"})
            assert resp.status_code == 400


# ---------------------------------------------------------------------------
# API: Preferences
# ---------------------------------------------------------------------------


class TestApiPreferences:
    def test_api_get_preferences(self, client):
        prefs = {"setup_mode": "fresh", "selected_categories": "[]", "timezone": "UTC", "setup_completed": False}
        with (
            _auth_owner(),
            patch("app.main.database.get_user_preferences", new_callable=AsyncMock, return_value=prefs),
        ):
            resp = client.get("/api/preferences")
            assert resp.status_code == 200
            assert resp.json()["setup_mode"] == "fresh"

    def test_api_get_preferences_default(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_user_preferences", new_callable=AsyncMock, return_value=None),
        ):
            resp = client.get("/api/preferences")
            assert resp.status_code == 200
            assert resp.json()["setup_mode"] == "fresh"

    def test_api_set_preferences(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_user_preferences", new_callable=AsyncMock, return_value=None),
            patch("app.main.database.save_user_preferences", new_callable=AsyncMock),
        ):
            resp = client.post("/api/preferences", json={"setup_mode": "monitoring"})
            assert resp.status_code == 200

    def test_api_set_preferences_invalid_mode(self, client):
        with _auth_owner():
            resp = client.post("/api/preferences", json={"setup_mode": "invalid"})
            assert resp.status_code == 400


# ---------------------------------------------------------------------------
# API: Env Info
# ---------------------------------------------------------------------------


class TestApiEnvInfo:
    def test_api_env_info(self, client):
        with _auth_owner():
            resp = client.get("/api/env-info")
            assert resp.status_code == 200
            data = resp.json()
            assert isinstance(data, list)
            keys = {e["key"] for e in data}
            assert "CASHPILOT_API_KEY" in keys

    def test_api_env_info_non_owner(self, client):
        with _auth_viewer():
            resp = client.get("/api/env-info")
            assert resp.status_code == 403

    def test_a_blank_api_key_is_not_set_via_env(self, client):
        with _auth_owner(), patch.dict(os.environ, {"CASHPILOT_API_KEY": "   "}, clear=False):
            rows = {e["key"]: e for e in client.get("/api/env-info").json()}
        fleet = rows["CASHPILOT_API_KEY"]
        assert fleet["set_via_env"] is False
        assert fleet["is_set"] is False

    def test_api_env_info_no_secret_value(self, client):
        """Secret rows must drop 'value' and expose 'is_set' instead."""
        with (
            _auth_owner(),
            patch.dict(os.environ, {"CASHPILOT_API_KEY": "test-placeholder-value"}, clear=False),
        ):
            resp = client.get("/api/env-info")
            assert resp.status_code == 200
            rows = {e["key"]: e for e in resp.json()}
            fleet = rows["CASHPILOT_API_KEY"]
            assert fleet["secret"] is True
            assert "value" not in fleet
            assert fleet["is_set"] is True
            # Non-secret rows keep their real value
            prefix = rows["CASHPILOT_HOSTNAME_PREFIX"]
            assert "value" in prefix
            assert "is_set" not in prefix

    @pytest.mark.parametrize("key", ["CASHPILOT_ADMIN_API_KEY", "CASHPILOT_READONLY_API_KEY"])
    def test_the_dashboard_api_keys_are_listed_by_presence_only(self, client, key):
        """F85: both keys authenticate dashboard API calls, so the inventory names them."""
        sentinel = "test-placeholder-value"
        with _auth_owner(), patch.dict(os.environ, {key: sentinel}, clear=False):
            resp = client.get("/api/env-info")
        row = {e["key"]: e for e in resp.json()}[key]
        assert row["secret"] is True and row["read_only"] is True
        assert row["is_set"] is True and row["set_via_env"] is True
        assert "value" not in row
        assert sentinel not in resp.text

    @pytest.mark.parametrize("key", ["CASHPILOT_ADMIN_API_KEY", "CASHPILOT_READONLY_API_KEY"])
    def test_an_unset_dashboard_api_key_reads_as_not_set(self, client, key):
        with _auth_owner(), patch.dict(os.environ, {key: ""}, clear=False):
            row = {e["key"]: e for e in client.get("/api/env-info").json()}[key]
        assert row["is_set"] is False and row["set_via_env"] is False

    @pytest.mark.parametrize(
        ("key", "label", "words"),
        [
            ("CASHPILOT_ADMIN_API_KEY", "Clave de API de administrador", "propietario"),
            ("CASHPILOT_READONLY_API_KEY", "Clave de API de solo lectura", "solo lectura"),
        ],
    )
    def test_the_dashboard_api_key_rows_follow_the_reader_language(self, client, key, label, words):
        """F85 review: the two new rows came back in English on a Spanish request."""
        with _auth_owner():
            rows = client.get("/api/env-info", headers={"Accept-Language": "es"}).json()
        row = {e["key"]: e for e in rows}[key]
        assert row["label"] == label
        assert words in row["description"]
        assert row["key"] == key

    def test_env_info_secret_key_never_leaks(self, client):
        """CASHPILOT_SECRET_KEY must never return a value; is_set + read_only true."""
        sentinel = "test-placeholder-value"
        with (
            _auth_owner(),
            patch.dict(os.environ, {"CASHPILOT_SECRET_KEY": sentinel}, clear=False),
        ):
            resp = client.get("/api/env-info")
            assert resp.status_code == 200
            rows = {e["key"]: e for e in resp.json()}
            sk = rows["CASHPILOT_SECRET_KEY"]
            assert "value" not in sk
            assert sk["is_set"] is True
            assert sk["read_only"] is True
            # The plaintext must not appear anywhere in the response body
            assert sentinel not in resp.text


# ---------------------------------------------------------------------------
# API: Fleet / Workers
# ---------------------------------------------------------------------------


class TestApiFleet:
    def test_api_worker_heartbeat_enrollment_issues_key(self, client):
        # A brand-new worker authenticates with the shared key and is issued its own.
        with (
            patch("app.main.FLEET_API_KEY", "test-fleet-key"),
            patch("app.main.database.get_worker_auth_state", new_callable=AsyncMock, return_value=(None, None, False)),
            patch("app.main.database.set_worker_key", new_callable=AsyncMock) as set_key,
            patch("app.main.database.upsert_worker", new_callable=AsyncMock, return_value=1),
        ):
            resp = client.post(
                "/api/workers/heartbeat",
                json={"name": "worker-1", "client_id": "c1"},
                headers={"Authorization": "Bearer test-fleet-key"},
            )
            assert resp.status_code == 200
            body = resp.json()
            assert body["worker_id"] == 1
            assert body.get("worker_key")  # a per-worker key was issued
            set_key.assert_awaited_once()  # it was persisted (encrypted)

    def test_api_worker_heartbeat_reissues_until_confirmed(self, client):
        from datetime import UTC, datetime

        # Enrolled but unconfirmed (worker missed the enrollment response): the
        # shared key is still accepted and the SAME key is re-delivered, so a
        # dropped response can't permanently lock the worker out.
        with (
            patch("app.main.FLEET_API_KEY", "test-fleet-key"),
            patch(
                "app.main.database.get_worker_auth_state",
                new_callable=AsyncMock,
                return_value=(1, "existing-key", False),
            ),
            patch("app.main.database.get_worker_key", new_callable=AsyncMock, return_value="existing-key"),
            # Minted just now, so the reissue window is open. Without this the
            # guard reads the real database (CashPilot-cvr).
            patch(
                "app.main.database.get_worker_key_issued_at",
                new_callable=AsyncMock,
                return_value=datetime.now(UTC).strftime("%Y-%m-%d %H:%M:%S"),
            ),
            patch("app.main.database.upsert_worker", new_callable=AsyncMock, return_value=1),
        ):
            resp = client.post(
                "/api/workers/heartbeat",
                json={"name": "w", "client_id": "c1"},
                headers={"Authorization": "Bearer test-fleet-key"},
            )
            assert resp.status_code == 200
            assert resp.json().get("worker_key") == "existing-key"  # re-delivered

    def test_api_worker_heartbeat_unenrolled_bad_key(self, client):
        with (
            patch("app.main.FLEET_API_KEY", "test-fleet-key"),
            patch("app.main.database.get_worker_auth_state", new_callable=AsyncMock, return_value=(None, None, False)),
        ):
            resp = client.post(
                "/api/workers/heartbeat",
                json={"name": "worker-1"},
                headers={"Authorization": "Bearer wrong-key"},
            )
            assert resp.status_code == 401

    def test_api_worker_heartbeat_no_fleet_key(self, client):
        with patch("app.main.FLEET_API_KEY", ""):
            resp = client.post(
                "/api/workers/heartbeat",
                json={"name": "worker-1"},
            )
            assert resp.status_code == 503

    def test_api_worker_heartbeat_confirmed_rejects_shared_key(self, client):
        # The finalized cutover: a CONFIRMED worker must use its own key; the shared
        # key is rejected, its own key is accepted, and no new key is re-issued.
        own_key = "the-worker-key"
        with (
            patch("app.main.FLEET_API_KEY", "test-fleet-key"),
            patch(
                "app.main.database.get_worker_auth_state",
                new_callable=AsyncMock,
                return_value=(1, own_key, True),
            ),
            patch("app.main.database.confirm_worker_key", new_callable=AsyncMock),
            patch("app.main.database.upsert_worker", new_callable=AsyncMock, return_value=1),
        ):
            shared = client.post(
                "/api/workers/heartbeat",
                json={"name": "w", "client_id": "c1"},
                headers={"Authorization": "Bearer test-fleet-key"},
            )
            assert shared.status_code == 401  # shared key no longer works once confirmed

            own = client.post(
                "/api/workers/heartbeat",
                json={"name": "w", "client_id": "c1"},
                headers={"Authorization": f"Bearer {own_key}"},
            )
            assert own.status_code == 200
            assert "worker_key" not in own.json()

    def test_api_list_workers(self, client):
        workers = [{"id": 1, "name": "w1", "status": "online", "containers": "[]", "apps": "[]", "system_info": "{}"}]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            # The endpoint reads config for the per-machine power settings the
            # running-costs card shows (CashPilot-jm6).
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        ):
            resp = client.get("/api/workers")
            assert resp.status_code == 200
            body = resp.json()
            assert "watts" in body[0] and "dedicated" in body[0]

    def test_api_list_workers_says_which_url_gets_no_commands(self, client):
        """The fleet page shows why a box on plain http to a public host gets nothing."""
        row = {"status": "online", "containers": "[]", "apps": "[]", "system_info": "{}"}
        workers = [
            {**row, "id": 1, "name": "public", "url": "http://203.0.113.5:8081"},
            {**row, "id": 2, "name": "lan", "url": "http://192.168.1.5:8081"},
            {**row, "id": 3, "name": "tls", "url": "https://203.0.113.6:8081"},
            {**row, "id": 4, "name": "phone", "url": ""},
        ]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        ):
            body = {w["name"]: w["url_refused"] for w in client.get("/api/workers").json()}
        assert "plain http:// to 203.0.113.5" in body["public"]
        assert "CASHPILOT_WORKER_URL" in body["public"]
        assert body["lan"] is None and body["tls"] is None and body["phone"] is None

    def test_heartbeat_miner_fields_are_sanitized(self, client):
        read_at = "2026-11-25T12:00:00Z"
        sample = {
            "target": "axeos://192.168.1.50",
            "protocol": "axeos",
            "ok": True,
            "read_at": read_at,
            "watts": 10,
            "ssid": "home",
            "hashrate_ghs": "1e999",
            "pool_user": "fixture-payout",
        }
        with (
            patch("app.main.FLEET_API_KEY", "test-fleet-key"),
            patch("app.main.database.get_worker_auth_state", new_callable=AsyncMock, return_value=(None, None, False)),
            patch("app.main.database.set_worker_key", new_callable=AsyncMock),
            patch("app.main.database.upsert_worker", new_callable=AsyncMock, return_value=1) as upsert,
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        ):
            beat = client.post(
                "/api/workers/heartbeat",
                json={"name": "box", "system_info": {"miners": {"read_at": read_at, "devices": [sample]}}},
                headers={"Authorization": "Bearer test-fleet-key"},
            )
            assert beat.status_code == 200, beat.text
            stored = upsert.call_args.kwargs["system_info"]
            stored_device = json.loads(stored)["miners"]["devices"][0]
            assert "ssid" not in stored_device
            assert stored_device["hashrate_ghs"] is None
            row = {"id": 1, "name": "box", "system_info": stored}
            with (
                patch("app.main.database.list_workers", AsyncMock(side_effect=lambda: [row.copy()])),
                patch("app.main.database.get_worker", AsyncMock(side_effect=lambda _: row.copy())),
            ):
                with _auth_owner():
                    response = client.get("/api/workers")
                    device = response.json()[0]["system_info"]["miners"]["devices"][0]
                    assert "ssid" not in device
                    assert device["hashrate_ghs"] is None
                    assert device["pool_user"] == "fixture-payout"
                with _auth_writer():
                    for path in ("/api/workers", "/api/workers/1"):
                        response = client.get(path)
                        assert response.status_code == 200
                        worker = response.json()[0] if path == "/api/workers" else response.json()
                        device = worker["system_info"]["miners"]["devices"][0]
                        assert device["pool_user"] is None

    @pytest.mark.parametrize(
        "currency, price, expected", [("USD", "0.20", 1.46), ("USD", "", None), ("EUR", "0.20", None)]
    )
    def test_lan_miner_estimates_are_separate_from_typed_costs(self, client, currency, price, expected):
        from datetime import UTC, datetime, timedelta

        now = datetime.now(UTC)
        fresh = {
            "target": "axeos://10.0.0.20",
            "protocol": "axeos",
            "watts": 10,
            "ok": True,
            "read_at": now.isoformat(),
        }
        stale = {**fresh, "target": "axeos://10.0.0.21", "read_at": (now - timedelta(minutes=4)).isoformat()}
        unknown = {**fresh, "target": "axeos://10.0.0.22", "watts": None, "hashrate_ghs": 2000}
        failed = {**fresh, "target": "axeos://10.0.0.23", "ok": False}
        ahead = {**fresh, "target": "axeos://10.0.0.24", "read_at": (now + timedelta(minutes=30)).isoformat()}
        reports = {"read_at": fresh["read_at"], "devices": [fresh, fresh, stale, unknown, failed, ahead]}
        config = {
            "power_price_per_kwh": price,
            "power_currency": currency,
            "worker_box_watts": "40",
            "power_device_ocean_watts": "25",
        }
        rows = [
            {"id": 1, "client_id": "box", "name": "box", "status": "online"},
            {"id": 2, "client_id": "old", "name": "old", "status": "offline"},
        ]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", AsyncMock(return_value=rows)),
            patch("app.main.database.get_config", AsyncMock(return_value=config)),
            patch("app.main.database.get_earned_by_platform", AsyncMock(return_value={})),
            patch("app.main._get_all_worker_containers", AsyncMock(return_value=[])),
            patch(
                "app.main.database.get_deployments", AsyncMock(return_value=[{"slug": "ocean", "status": "external"}])
            ),
            patch("app.main.catalog.get_service", return_value={"name": "OCEAN", "category": "mining"}),
            patch("app.main.exchange_rates.to_usd", return_value=None),
        ):
            without_telemetry = client.get("/api/fleet/economics").json()
            for row in rows:
                row["system_info"] = json.dumps({"miners": reports})
            response = client.get("/api/fleet/economics")

        assert response.status_code == 200, response.text
        with_telemetry = response.json()
        assert with_telemetry["lan_miners"] == [
            {
                "worker": "box",
                "target": fresh["target"],
                "watts": 10,
                "monthly_cost": expected,
                "quality": "device-reported",
            }
        ]
        assert with_telemetry["lan_miners_monthly_cost"] == expected
        for key in ("machines", "monthly_cost", "monthly_net"):
            assert with_telemetry[key] == without_telemetry[key]
        assert without_telemetry["lan_miners"] == []
        if expected is not None:
            assert with_telemetry["monthly_cost"] > expected

    def test_fleet_version_skew_uses_the_devices_release_line(self, client):
        devices = {
            "desktop": {"device_type": "desktop", "version": "1.4.0"},
            "android": {"device_type": "android", "version": "0.4.0"},
            "legacy-android": {"os": "Android", "version": "0.3.0"},
            "docker": {"os": "Linux", "version": "2.9.0"},
        }
        workers = [
            {"id": i, "name": name, "system_info": json.dumps(info)}
            for i, (name, info) in enumerate(devices.items(), 1)
        ]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.version.current", return_value="2.10.0"),
            patch("app.main.update_check.android_latest", return_value="v0.4.0"),
        ):
            resp = client.get("/api/workers")

        assert resp.status_code == 200, resp.text
        assert {w["name"]: (w["reference_version"], w["version_skew"]) for w in resp.json()} == {
            "desktop": (None, False),
            "android": ("v0.4.0", False),
            "legacy-android": ("v0.4.0", True),
            "docker": ("2.10.0", True),
        }

    def test_api_get_worker(self, client):
        worker = {"id": 1, "name": "w1", "status": "online", "containers": "[]", "apps": "[]", "system_info": "{}"}
        with (
            _auth_owner(),
            patch("app.main.database.get_worker", new_callable=AsyncMock, return_value=worker),
        ):
            resp = client.get("/api/workers/1")
            assert resp.status_code == 200

    def test_api_get_worker_not_found(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_worker", new_callable=AsyncMock, return_value=None),
        ):
            resp = client.get("/api/workers/99")
            assert resp.status_code == 404

    def test_api_delete_worker(self, client):
        worker = {"id": 1, "name": "w1", "status": "online"}
        with (
            _auth_owner(),
            patch("app.main.database.get_worker", new_callable=AsyncMock, return_value=worker),
            patch("app.main.database.delete_worker", new_callable=AsyncMock),
        ):
            resp = client.delete("/api/workers/1")
            assert resp.status_code == 200

    def test_api_delete_worker_not_found(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_worker", new_callable=AsyncMock, return_value=None),
        ):
            resp = client.delete("/api/workers/99")
            assert resp.status_code == 404

    def test_api_fleet_summary(self, client):
        workers = [
            {"id": 1, "name": "w1", "status": "online", "containers": "[]", "apps": "[]", "system_info": "{}"},
            {"id": 2, "name": "w2", "status": "offline", "containers": "[]", "apps": "[]", "system_info": "{}"},
        ]
        with (
            _auth_owner(),
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
        ):
            resp = client.get("/api/fleet/summary")
            assert resp.status_code == 200
            data = resp.json()
            assert data["total_workers"] == 2
            assert data["online_workers"] == 1

    def test_fleet_api_key_status_only(self, client):
        """GET returns presence only — never the key value."""
        with (
            _auth_owner(),
            patch("app.main.FLEET_API_KEY", "test-key"),
        ):
            resp = client.get("/api/fleet/api-key")
            assert resp.status_code == 200
            data = resp.json()
            assert data["is_set"] is True
            assert "api_key" not in data
            assert "source" in data

    def test_a_blank_env_key_does_not_report_env_as_the_source(self, client):
        with (
            _auth_owner(),
            patch("app.main.FLEET_API_KEY", "file-key"),
            patch.dict(os.environ, {"CASHPILOT_API_KEY": "   "}),
        ):
            data = client.get("/api/fleet/api-key").json()
        assert data["source"] == "file"

    def test_api_fleet_api_key_non_owner(self, client):
        with _auth_viewer():
            resp = client.get("/api/fleet/api-key")
            assert resp.status_code == 403

    def test_fleet_api_key_reveal_owner(self, client):
        """POST reveal returns the actual key for an owner, after its audit row."""
        with (
            _auth_owner(),
            patch("app.main.FLEET_API_KEY", "test-key"),
            patch("app.main.database.add_audit_event", new_callable=AsyncMock) as audit,
        ):
            resp = client.post("/api/fleet/api-key/reveal")
            assert resp.status_code == 200
            assert resp.json()["api_key"] == "test-key"
            audit.assert_awaited_once()

    def test_fleet_reveal_non_owner_403(self, client):
        with _auth_viewer():
            resp = client.post("/api/fleet/api-key/reveal")
            assert resp.status_code == 403


# ---------------------------------------------------------------------------
# API: Worker URL validation
# ---------------------------------------------------------------------------


class TestValidateWorkerUrl:
    def test_valid_url(self):
        from app.main import _validate_worker_url

        # Literal IP -> no pinning needed (httpx won't re-resolve).
        assert _validate_worker_url("http://192.168.1.10:8081") == ("http://192.168.1.10:8081", None)

    def test_trailing_slash_stripped(self):
        from app.main import _validate_worker_url

        # Patch DNS so the test is deterministic and never hits the real resolver.
        with patch("app.worker_proxy.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("192.168.1.9", 8081))]):
            assert _validate_worker_url("http://host:8081/")[0] == "http://host:8081"

    def test_invalid_scheme(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="Invalid worker URL scheme"):
            _validate_worker_url("ftp://host:21")

    def test_no_host(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="no host"):
            _validate_worker_url("http://")

    def test_loopback_blocked(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="loopback"):
            _validate_worker_url("http://127.0.0.1:8081")

    def test_localhost_blocked(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="localhost"):
            _validate_worker_url("http://localhost:8081")

    def test_tailscale_dns_allowed(self):
        from app.main import _validate_worker_url

        # Exact-match (not substring) so CodeQL's url-substring-sanitization rule
        # isn't tripped by a test assertion. Patch DNS to a Tailscale CGNAT IP so the
        # test is deterministic and never hits the real resolver.
        with patch("app.worker_proxy.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("100.100.100.100", 8081))]):
            result = _validate_worker_url("http://worker.mango.ts.net:8081")
        assert result[0] == "http://worker.mango.ts.net:8081"

    def test_tailscale_cgnat_ip_allowed(self):
        # 100.64.0.0/10 is neither private nor public in Python's ipaddress;
        # permissive default must still allow Tailscale literal IPs.
        from app.main import _validate_worker_url

        assert _validate_worker_url("http://100.100.100.100:8081") == ("http://100.100.100.100:8081", None)

    def test_rfc1918_lan_allowed(self):
        from app.main import _validate_worker_url

        assert _validate_worker_url("http://192.168.50.50:8081") == ("http://192.168.50.50:8081", None)

    def test_metadata_ipv4_blocked(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="metadata"):
            _validate_worker_url("http://169.254.169.254/latest/meta-data/")

    def test_metadata_ipv6_blocked(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="metadata"):
            _validate_worker_url("http://[fd00:ec2::254]:80/")

    def test_ipv6_loopback_blocked(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="loopback"):
            _validate_worker_url("http://[::1]:8081")

    def test_ipv4_mapped_loopback_blocked(self):
        from app.main import _validate_worker_url

        with pytest.raises(Exception, match="loopback"):
            _validate_worker_url("http://[::ffff:127.0.0.1]:8081")

    def test_dns_rebind_to_metadata_blocked(self):
        # A hostname that resolves to the metadata IP must be rejected even in
        # permissive mode (DNS-rebinding guard).
        from app.main import _validate_worker_url

        with (
            patch(
                "app.worker_proxy.socket.getaddrinfo",
                return_value=[(2, 1, 6, "", ("169.254.169.254", 80))],
            ),
            pytest.raises(Exception, match="metadata"),
        ):
            _validate_worker_url("http://evil.lan")

    def test_hostname_returns_validated_ip_to_pin(self):
        # A resolvable hostname returns the checked IP so the caller connects to it
        # directly, defeating a rebinding flip between validation and the request.
        from app.main import _validate_worker_url

        with patch("app.worker_proxy.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("192.168.20.7", 8081))]):
            assert _validate_worker_url("http://wk.lan:8081") == ("http://wk.lan:8081", "192.168.20.7")

    def test_pin_url_to_ip_rewrites_host_keeps_host_header(self):
        from app.main import _pin_url_to_ip

        assert _pin_url_to_ip("http://wk.lan:8081/x", "192.168.20.7") == (
            "http://192.168.20.7:8081/x",
            "wk.lan:8081",
        )
        # IPv6 pins are bracketed in the URL.
        url, host = _pin_url_to_ip("http://wk.lan:8081", "fd00::5")
        assert url == "http://[fd00::5]:8081"
        assert host == "wk.lan:8081"

    def test_get_verified_worker_url_pins_ip_and_sets_host_header(self):
        # End-to-end: the URL handed to httpx uses the validated IP (so httpx never
        # re-resolves the name) and the original host is preserved in the Host header.
        import asyncio

        import app.main as main

        worker = {"status": "online", "url": "http://wk.lan:8081", "client_id": ""}
        with (
            patch("app.worker_proxy.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("192.168.30.9", 8081))]),
            patch("app.main.database.get_worker_key", new_callable=AsyncMock, return_value=None),
        ):
            url, headers = asyncio.run(main._get_verified_worker_url(worker))
        assert url == "http://192.168.30.9:8081"
        assert headers["Host"] == "wk.lan:8081"

    def test_strict_mode_allows_listed_cidr(self):
        import app.worker_proxy as main

        orig = (main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS)
        try:
            main._WORKER_URL_POLICY = "strict"
            main._WORKER_ALLOWED_CIDRS = [main.ipaddress.ip_network("192.168.50.0/24")]
            assert main._validate_worker_url("http://192.168.50.50:8081") == ("http://192.168.50.50:8081", None)
        finally:
            main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS = orig

    def test_strict_mode_blocks_unlisted_ip(self):
        import app.worker_proxy as main

        orig = (main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS)
        try:
            main._WORKER_URL_POLICY = "strict"
            main._WORKER_ALLOWED_CIDRS = [main.ipaddress.ip_network("192.168.50.0/24")]
            with pytest.raises(Exception, match="strict mode"):
                main._validate_worker_url("http://10.0.0.5:8081")
        finally:
            main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS = orig

    def test_metadata_escape_hatch_allows(self):
        # The escape hatch un-blocks the metadata check only. Use the IPv6 IMDS
        # address (ULA fd00::/8, not link-local) so the loopback/link-local guard
        # doesn't independently block it — proving the hatch works in isolation.
        import app.worker_proxy as main

        orig = main._WORKER_ALLOW_METADATA
        try:
            main._WORKER_ALLOW_METADATA = True
            assert main._validate_worker_url("http://[fd00:ec2::254]:80/") == ("http://[fd00:ec2::254]:80", None)
        finally:
            main._WORKER_ALLOW_METADATA = orig

    def test_strict_mode_hostname_resolves_into_allowed_cidr(self):
        # Strict mode, Case B: hostname resolving to an allowed CIDR is accepted.
        import app.worker_proxy as main

        orig = (main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS)
        try:
            main._WORKER_URL_POLICY = "strict"
            main._WORKER_ALLOWED_CIDRS = [main.ipaddress.ip_network("192.168.50.0/24")]
            with patch("app.worker_proxy.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("192.168.50.50", 8081))]):
                # Hostname resolves into the allowed CIDR -> accepted, and the
                # validated IP is pinned for the request (anti-rebinding).
                assert main._validate_worker_url("http://wk.local:8081") == ("http://wk.local:8081", "192.168.50.50")
        finally:
            main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS = orig

    def test_strict_mode_hostname_resolves_outside_allowed_cidr_blocked(self):
        import app.worker_proxy as main

        orig = (main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS)
        try:
            main._WORKER_URL_POLICY = "strict"
            main._WORKER_ALLOWED_CIDRS = [main.ipaddress.ip_network("192.168.50.0/24")]
            with (
                patch("app.worker_proxy.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("10.0.0.5", 8081))]),
                pytest.raises(Exception, match="strict mode"),
            ):
                main._validate_worker_url("http://wk.local:8081")
        finally:
            main._WORKER_URL_POLICY, main._WORKER_ALLOWED_CIDRS = orig

    def test_strict_mode_unresolvable_hostname_blocked(self):
        import app.worker_proxy as main

        orig = main._WORKER_URL_POLICY
        try:
            main._WORKER_URL_POLICY = "strict"
            with (
                patch("app.worker_proxy.socket.getaddrinfo", side_effect=socket.gaierror),
                pytest.raises(Exception, match="does not resolve"),
            ):
                main._validate_worker_url("http://nope.lan:8081")
        finally:
            main._WORKER_URL_POLICY = orig


# ---------------------------------------------------------------------------
# Periodic tasks
# ---------------------------------------------------------------------------


class TestPeriodicTasks:
    def test_run_health_check(self):
        from app.main import _run_health_check

        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.record_health_event", new_callable=AsyncMock),
        ):
            asyncio.run(_run_health_check())

    def test_run_health_check_error(self):
        from app.main import _run_health_check

        with patch("app.main.database.list_workers", new_callable=AsyncMock, side_effect=Exception("db error")):
            asyncio.run(_run_health_check())  # Should not raise

    def test_run_data_retention(self):
        from app.main import _run_data_retention

        with patch("app.main.database.purge_old_data", new_callable=AsyncMock, return_value=5):
            asyncio.run(_run_data_retention())

    def test_run_data_retention_error(self):
        from app.main import _run_data_retention

        with patch("app.main.database.purge_old_data", new_callable=AsyncMock, side_effect=Exception("err")):
            asyncio.run(_run_data_retention())  # Should not raise

    def test_check_stale_workers(self):
        from datetime import UTC, datetime, timedelta

        from app.main import _check_stale_workers

        old_time = (datetime.now(UTC) - timedelta(seconds=300)).isoformat()
        workers = [{"id": 1, "client_id": "w1-cid", "name": "w1", "status": "online", "last_heartbeat": old_time}]
        with (
            patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=workers),
            patch(
                "app.main.database.mark_worker_offline_if_unchanged", new_callable=AsyncMock, return_value=True
            ) as mock_mark,
            patch("app.main.database.record_alert", new_callable=AsyncMock, return_value=False),
        ):
            asyncio.run(_check_stale_workers())
            mock_mark.assert_called_once_with(1, old_time)

    def test_check_stale_workers_error(self):
        from app.main import _check_stale_workers

        with patch("app.main.database.list_workers", new_callable=AsyncMock, side_effect=Exception("err")):
            asyncio.run(_check_stale_workers())  # Should not raise

    def test_run_collection(self):
        """CashPilot-55m / -rhn: this test had NO assertions at all.

        It ran _run_collection and checked nothing, so the entire success path
        — the payout check, the upsert, and the fx-rate snapshot taken with it
        — could be deleted and the suite would stay green. The only thing it
        proved was that the function did not raise.
        """
        from app.collectors.base import EarningsResult
        from app.main import _run_collection

        mock_collector = AsyncMock()
        mock_collector.collect.return_value = EarningsResult(platform="test", balance=5.0, currency="USD")
        with (
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[{"slug": "test"}]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.collectors.make_collectors", return_value=[mock_collector]),
            patch("app.main.database.upsert_earnings", new_callable=AsyncMock) as mock_upsert,
            patch("app.main._detect_payout", new_callable=AsyncMock) as mock_payout,
        ):
            asyncio.run(_run_collection())

        # The reading is actually stored, with the values the collector returned.
        mock_upsert.assert_awaited_once()
        kwargs = mock_upsert.await_args.kwargs
        assert kwargs["platform"] == "test"
        assert kwargs["balance"] == 5.0
        assert kwargs["currency"] == "USD"
        # USD is parity by definition — a stored rate here would let a bad rate
        # rewrite money the collector reported exactly.
        assert kwargs["fx_rate_usd"] == 1.0
        # And the payout branch is on the success path, so it must be reached.
        mock_payout.assert_awaited_once()

    def test_run_collection_snapshots_the_rate_for_a_non_usd_reading(self):
        """CashPilot-rhn: nothing asserted what fx_rate_usd was computed as.

        The snapshot is what makes a historical non-USD reading reconstructable
        later; forcing it to parity for every currency would have gone
        unnoticed.
        """
        from app.collectors.base import EarningsResult
        from app.main import _run_collection

        mock_collector = AsyncMock()
        mock_collector.collect.return_value = EarningsResult(platform="test", balance=10.0, currency="MYST")
        with (
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[{"slug": "test"}]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.collectors.make_collectors", return_value=[mock_collector]),
            patch("app.main.database.upsert_earnings", new_callable=AsyncMock) as mock_upsert,
            patch("app.main._detect_payout", new_callable=AsyncMock),
            patch("app.main.exchange_rates.to_usd", lambda amount, currency: 0.25 * amount),
        ):
            asyncio.run(_run_collection())

        assert mock_upsert.await_args.kwargs["fx_rate_usd"] == 0.25

    def test_run_collection_records_no_rate_when_the_currency_is_unpriced(self):
        """None, not 1.0. Parity would silently value an unpriced token as USD."""
        from app.collectors.base import EarningsResult
        from app.main import _run_collection

        mock_collector = AsyncMock()
        mock_collector.collect.return_value = EarningsResult(platform="test", balance=10.0, currency="GRASS")
        with (
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[{"slug": "test"}]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.collectors.make_collectors", return_value=[mock_collector]),
            patch("app.main.database.upsert_earnings", new_callable=AsyncMock) as mock_upsert,
            patch("app.main._detect_payout", new_callable=AsyncMock),
            patch("app.main.exchange_rates.to_usd", lambda amount, currency: None),
        ):
            asyncio.run(_run_collection())

        assert mock_upsert.await_args.kwargs["fx_rate_usd"] is None

    def test_run_collection_with_error(self):
        from app.collectors.base import EarningsResult
        from app.main import _run_collection

        mock_collector = AsyncMock()
        mock_collector.collect.return_value = EarningsResult(platform="test", balance=0.0, error="API failed")
        with (
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[{"slug": "test"}]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.collectors.make_collectors", return_value=[mock_collector]),
        ):
            asyncio.run(_run_collection())


# ---------------------------------------------------------------------------
# Security middleware
# ---------------------------------------------------------------------------


class TestSecurityHeaders:
    def test_security_headers_present(self, client):
        with _auth_owner():
            resp = client.get("/api/mode")
            assert resp.headers.get("X-Content-Type-Options") == "nosniff"
            assert resp.headers.get("X-Frame-Options") == "DENY"
            csp = resp.headers.get("Content-Security-Policy", "")
            # Additive CSP hardening (US-004); unsafe-inline stays until the guw refactor.
            assert "base-uri 'none'" in csp
            assert "object-src 'none'" in csp
            assert "form-action 'self'" in csp

    def test_hsts_absent_on_plain_http(self, client):
        with _auth_owner():
            resp = client.get("/api/mode")
            # A plain-HTTP (dev) request must never be pinned to https.
            assert "Strict-Transport-Security" not in resp.headers

    def test_hsts_present_when_forwarded_https_and_proxy_trusted(self, client):
        with _auth_owner(), patch("app.main._HSTS_TRUST_PROXY", True):
            resp = client.get("/api/mode", headers={"X-Forwarded-Proto": "https"})
            assert resp.headers.get("Strict-Transport-Security", "").startswith("max-age=")

    def test_hsts_ignores_forwarded_proto_when_proxy_untrusted(self, client):
        with _auth_owner(), patch("app.main._HSTS_TRUST_PROXY", False):
            resp = client.get("/api/mode", headers={"X-Forwarded-Proto": "https"})
            # An untrusted (spoofable) header must not trigger HSTS.
            assert "Strict-Transport-Security" not in resp.headers


class TestSessionCookieSecure:
    """CASHPILOT_SECURE_COOKIE=auto must set Secure when TLS terminates at a trusted proxy."""

    def _resp(self):
        from starlette.responses import RedirectResponse

        return RedirectResponse("/", status_code=303)

    def _req(self, xf_proto=None):
        r = MagicMock()
        r.headers = {"x-forwarded-proto": xf_proto} if xf_proto else {}
        return r

    def test_secure_from_forwarded_proto_when_trusted(self):
        import app.auth as a

        with patch.object(a, "_SECURE_COOKIE", "auto"), patch.object(a, "_TRUST_PROXY", True):
            resp = a.set_session_cookie(self._resp(), "tok", self._req("https"))
        assert "Secure" in resp.headers.get("set-cookie", "")

    def test_not_secure_when_proxy_untrusted(self):
        import app.auth as a

        with patch.object(a, "_SECURE_COOKIE", "auto"), patch.object(a, "_TRUST_PROXY", False):
            resp = a.set_session_cookie(self._resp(), "tok", self._req("https"))
        assert "Secure" not in resp.headers.get("set-cookie", "")

    def test_explicit_true_overrides(self):
        import app.auth as a

        with patch.object(a, "_SECURE_COOKIE", "true"):
            resp = a.set_session_cookie(self._resp(), "tok", self._req())
        assert "Secure" in resp.headers.get("set-cookie", "")

    def test_backward_compat_no_request_arg(self):
        # Callers that don't pass request still work (auto falls back to BASE_URL).
        import app.auth as a

        with patch.object(a, "_SECURE_COOKIE", "auto"), patch.dict("os.environ", {"CASHPILOT_BASE_URL": ""}):
            resp = a.set_session_cookie(self._resp(), "tok")
        assert "Secure" not in resp.headers.get("set-cookie", "")


# ---------------------------------------------------------------------------
# API: Collectors Meta
# ---------------------------------------------------------------------------


class TestApiCollectorsMeta:
    def test_api_collectors_meta(self, client):
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", return_value={"name": "Test"}),
        ):
            resp = client.get("/api/collectors/meta")
            assert resp.status_code == 200
            data = resp.json()
            assert isinstance(data, list)
            assert len(data) > 0
            # Each entry should have slug, name, fields
            assert "slug" in data[0]
            assert "fields" in data[0]

    def test_api_collectors_meta_hides_a_dead_provider_nobody_set_up(self, client):
        def svc(slug):
            return {"name": slug.title(), "status": "dead" if slug == "iproyal" else "active"}

        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", side_effect=svc),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        ):
            slugs = [c["slug"] for c in client.get("/api/collectors/meta").json()]
        assert "iproyal" not in slugs
        assert "honeygain" in slugs

    def test_api_collectors_meta_keeps_a_dead_provider_already_set_up(self, client):
        def svc(slug):
            return {"name": slug.title(), "status": "dead" if slug == "iproyal" else "active"}

        saved = {"iproyal_email": "demo@example.com", "iproyal_password": "x"}
        with (
            _auth_owner(),
            patch("app.main.catalog.get_service", side_effect=svc),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value=saved),
        ):
            slugs = [c["slug"] for c in client.get("/api/collectors/meta").json()]
        assert "iproyal" in slugs

    @pytest.mark.asyncio
    @pytest.mark.parametrize("status", ["running", "external"])
    async def test_retired_collector_after_clearing_login(self, tmp_path, monkeypatch, status):
        from app import database

        monkeypatch.setattr(database, "DB_DIR", tmp_path)
        monkeypatch.setattr(database, "DB_PATH", tmp_path / "config.db")
        try:
            await database.init_db()
            await database.set_config_bulk({"iproyal_email": "owner@example.com", "iproyal_password": "test"})
            managed = status == "running"
            await database.save_deployment("iproyal", container_id="box1" if managed else "", status=status)
            with _auth_owner():
                async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as session:
                    cleared = await session.delete("/api/config/iproyal")
                    assert cleared.status_code == 200
                    response = await session.get("/api/collectors/meta")

            assert response.status_code == 200
            assert not ({"iproyal_email", "iproyal_password"} & (await database.get_config()).keys())
            assert (await database.get_deployment("iproyal") is not None) == managed
            meta = {entry["slug"]: entry for entry in response.json()}
            if managed:
                assert {field["key"] for field in meta["iproyal"]["fields"]} == {"iproyal_email", "iproyal_password"}
            else:
                assert "iproyal" not in meta
        finally:
            await database.close_shared()

    def test_retired_collector_reported_only_by_a_worker_keeps_setup_fields(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
            patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=[{"slug": "iproyal"}]),
        ):
            response = client.get("/api/collectors/meta")
        assert response.status_code == 200
        assert any(entry["slug"] == "iproyal" and entry["fields"] for entry in response.json())

    def test_api_collectors_meta_non_owner(self, client):
        with _auth_viewer():
            resp = client.get("/api/collectors/meta")
            assert resp.status_code == 403


# ---------------------------------------------------------------------------
# API: Per-node earnings
# ---------------------------------------------------------------------------


class TestApiPerNodeEarnings:
    def test_per_node_earnings_unknown_slug(self, client):
        with (
            _auth_owner(),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        ):
            resp = client.get("/api/services/honeygain/per-node-earnings")
            assert resp.status_code == 200
            assert resp.json() == []


# ---------------------------------------------------------------------------
# Lifespan / scheduler wiring (audit: error listener + job hardening)
# ---------------------------------------------------------------------------


class TestLifespanScheduler:
    """Exercise the real lifespan() so the scheduler wiring is actually covered.

    External I/O (init_db, exchange refresh, collection) is mocked, but the real
    AsyncIOScheduler is started so we can assert every interval job is registered
    with the hardening kwargs and the EVENT_JOB_ERROR/MISSED listener is attached.

    The startup purge and VACUUM are stubbed too, and so must any new startup
    task that touches the DB. With connect_shared mocked, the real ones open a
    connection on this test's loop; asyncio.run then closes that loop, and
    conftest's drain awaits the connection's close forever (see conftest).
    """

    def test_lifespan_registers_jobs_and_error_listener(self):
        import app.main as main_mod

        async def _run():
            with (
                patch("app.main.database.init_db", new_callable=AsyncMock),
                patch("app.main.database.connect_shared", new_callable=AsyncMock),
                patch("app.main.database.close_shared", new_callable=AsyncMock),
                patch("app.main.database.list_users_with_pwd_epoch", new_callable=AsyncMock, return_value=[]),
                patch("app.main.database.list_session_revocations", new_callable=AsyncMock, return_value=[]),
                patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
                patch("app.main.catalog.load_services"),
                patch("app.main.catalog.register_sighup"),
                patch("app.main.exchange_rates.refresh", new_callable=AsyncMock),
                patch("app.main._run_collection", new_callable=AsyncMock),
                # One item, not two: a with-statement past 20 items is a SyntaxError.
                patch.multiple("app.main", _run_data_retention=AsyncMock(), _run_rate_backfill=AsyncMock()),
                patch("app.main._run_activity_purge", new_callable=AsyncMock),
                patch("app.main._run_vacuum", new_callable=AsyncMock),
                patch("app.main._run_proxy_cap_resets", new_callable=AsyncMock),
                patch("app.main._check_windowed_signals", new_callable=AsyncMock),
                patch("app.main.close_all_collectors", new_callable=AsyncMock, create=True),
                # The real stop runs (it touches no DB); the spy only counts it.
                patch("app.main.ip_quality.stop", new_callable=AsyncMock, side_effect=main_mod.ip_quality.stop) as stop,
            ):
                async with main_mod.lifespan(main_mod.app):
                    sched = main_mod.scheduler
                    jobs = {j.id: j for j in sched.get_jobs()}
                    # All interval jobs registered.
                    assert set(jobs) == {
                        "collect",
                        "health_check",
                        "stale_workers",
                        "data_retention",
                        # Fills rates missing from old readings; daily so a
                        # failed startup attempt is retried.
                        "rate_backfill",
                        "db_vacuum",
                        "exchange_rates",
                        "windowed_signals",
                        "update_check",
                        # The Android client's own release track. Separate job
                        # so a GitHub hiccup fetching one cannot suppress the
                        # other; it carries the same hardening kwargs, which the
                        # loop below asserts for every job uniformly.
                        "update_check_android",
                        # Which recent releases fix a security problem, so
                        # the banner shows those at once (issue #715).
                        "update_check_security",
                        # Proxy traffic caps that reset on a chosen day.
                        "proxy_cap_resets",
                        # Activity: raw-address purge, spike check, network
                        # table refresh. Not spawned at startup.
                        "activity_hourly",
                        # Device registrations the provider asked to retry later.
                        "retry_device_links",
                        # Backup files uploaded for a restore and then left.
                        "restore_sweep",
                        # Money waiting: stores clock starts and pushes each
                        # reminder once per stage. Hourly, and NOT spawned at
                        # startup, so there is no startup task to stub here.
                        "obligations",
                        # App image updates: a tick that starts the daily run
                        # at the owner's hour. NOT spawned at startup.
                        "image_updates",
                        # IP checks: list refresh and answer purge, first run
                        # two minutes after start. NOT spawned at startup.
                        "ip_checks_hourly",
                        # Daily rewards auto-claim: compares next_attempt_at
                        # and acts for no service until the owner opts in.
                        "claims_tick",
                    }
                    # Every job carries the hardening kwargs (audit fix).
                    for job in jobs.values():
                        assert job.max_instances == 1, f"{job.id} max_instances"
                        assert job.coalesce is True, f"{job.id} coalesce"
                        assert job.misfire_grace_time == 300, f"{job.id} misfire_grace_time"
                    # The release checks tick well inside the retry window so
                    # a refused check is retried about an hour later;
                    # refresh() itself keeps a working install to one GitHub
                    # call a day.
                    for job_id in ("update_check", "update_check_android", "update_check_security"):
                        tick = jobs[job_id].trigger.interval.total_seconds()
                        assert tick <= main_mod.update_check.RETRY_AFTER_FAILURE_SECONDS / 2, job_id
                    # The error/missed listener is attached.
                    assert len(sched._listeners) >= 1
                    stop.assert_not_awaited()
                # Shutdown stops the IP checks lookup queue.
                stop.assert_awaited_once()

        asyncio.run(_run())

    def test_on_job_event_logs_without_exception_attr(self):
        """A MISSED event has no .exception attr — the listener must not crash."""
        import app.main as main_mod

        captured = {}

        async def _run():
            with (
                patch("app.main.database.init_db", new_callable=AsyncMock),
                patch("app.main.database.connect_shared", new_callable=AsyncMock),
                patch("app.main.database.close_shared", new_callable=AsyncMock),
                patch("app.main.database.list_users_with_pwd_epoch", new_callable=AsyncMock, return_value=[]),
                patch("app.main.database.list_session_revocations", new_callable=AsyncMock, return_value=[]),
                patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=True),
                patch("app.main.catalog.load_services"),
                patch("app.main.catalog.register_sighup"),
                patch("app.main.exchange_rates.refresh", new_callable=AsyncMock),
                patch("app.main._run_collection", new_callable=AsyncMock),
                # One item, not two: a with-statement past 20 items is a SyntaxError.
                patch.multiple("app.main", _run_data_retention=AsyncMock(), _run_rate_backfill=AsyncMock()),
                patch("app.main._run_activity_purge", new_callable=AsyncMock),
                patch("app.main._run_vacuum", new_callable=AsyncMock),
                patch("app.main._run_proxy_cap_resets", new_callable=AsyncMock),
                patch("app.main._check_windowed_signals", new_callable=AsyncMock),
                patch("app.main.close_all_collectors", new_callable=AsyncMock, create=True),
                patch("app.main.logger.error") as err,
            ):
                async with main_mod.lifespan(main_mod.app):
                    listener = main_mod.scheduler._listeners[0][0]
                    # Simulate a MISSED event object lacking `.exception`.
                    event = type("Evt", (), {"job_id": "collect"})()
                    listener(event)  # must not raise
                    captured["called"] = err.called

        asyncio.run(_run())
        assert captured["called"] is True

    def test_lifespan_first_run_generates_setup_token(self):
        """With no users, startup generates + persists + activates a setup token."""
        import app.main as main_mod
        from app import setup_token

        async def _run():
            with (
                patch("app.main.database.init_db", new_callable=AsyncMock),
                patch("app.main.database.connect_shared", new_callable=AsyncMock),
                patch("app.main.database.close_shared", new_callable=AsyncMock),
                patch("app.main.database.list_users_with_pwd_epoch", new_callable=AsyncMock, return_value=[]),
                patch("app.main.database.list_session_revocations", new_callable=AsyncMock, return_value=[]),
                patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
                patch("app.main.database.get_config", new_callable=AsyncMock, return_value=None),
                patch("app.main.database.set_config", new_callable=AsyncMock) as set_cfg,
                patch("app.main.catalog.load_services"),
                patch("app.main.catalog.register_sighup"),
                patch("app.main.exchange_rates.refresh", new_callable=AsyncMock),
                patch("app.main._run_collection", new_callable=AsyncMock),
                # One item, not two: a with-statement past 20 items is a SyntaxError.
                patch.multiple("app.main", _run_data_retention=AsyncMock(), _run_rate_backfill=AsyncMock()),
                patch("app.main._run_activity_purge", new_callable=AsyncMock),
                patch("app.main._run_vacuum", new_callable=AsyncMock),
                patch("app.main._run_proxy_cap_resets", new_callable=AsyncMock),
                patch("app.main._check_windowed_signals", new_callable=AsyncMock),
                patch("app.main.close_all_collectors", new_callable=AsyncMock, create=True),
                patch("app.main.scheduler"),  # isolate from the real module scheduler
            ):
                async with main_mod.lifespan(main_mod.app):
                    assert setup_token.active() is not None
                    set_cfg.assert_awaited_once()  # persisted the freshly generated token

        asyncio.run(_run())


class TestRunVacuum:
    def test_run_vacuum_success(self):
        import app.main as main_mod

        with patch("app.main.database.vacuum_database", new_callable=AsyncMock) as vac:
            asyncio.run(main_mod._run_vacuum())
            vac.assert_awaited_once()

    def test_run_vacuum_swallows_error(self):
        import app.main as main_mod

        with patch(
            "app.main.database.vacuum_database",
            new_callable=AsyncMock,
            side_effect=Exception("boom"),
        ):
            # Must not raise — a failed VACUUM is logged, not fatal.
            asyncio.run(main_mod._run_vacuum())


class TestOutboundWorkerAuth:
    """US-003: UI->worker calls use the worker's own key once enrolled."""

    def _worker(self):
        return {"status": "online", "url": "http://192.168.1.5:8081", "client_id": "c1"}

    def _auth(self, key_state):
        """key_state is (key, confirmed) — the shape get_worker_key_state returns."""
        import app.main as m

        with (
            patch("app.main.FLEET_API_KEY", "shared-key"),
            patch("app.main.database.get_worker_key_state", new_callable=AsyncMock, return_value=key_state),
            patch("app.main._validate_worker_url", return_value=("http://192.168.1.5:8081", None)),
        ):
            _, headers = asyncio.run(m._get_verified_worker_url(self._worker()))
        return headers["Authorization"]

    def test_uses_per_worker_key_when_enrolled_and_confirmed(self):
        assert self._auth(("worker-1-key", True)) == "Bearer worker-1-key"

    def test_falls_back_to_shared_key_when_unenrolled(self):
        assert self._auth((None, False)) == "Bearer shared-key"

    def test_an_unconfirmed_key_is_not_used(self):
        """CashPilot-zcc: the worker may never have received this key.

        get_worker_key discarded the confirmed flag, so the UI signed outbound
        commands with a key the worker might not hold — reachable whenever the
        worker failed to persist it and logged "staying on shared key". The
        worker then read as ONLINE from its heartbeats while every deploy,
        start, stop, restart and logs call failed 401, with nothing on screen
        connecting the two.
        """
        assert self._auth(("worker-1-key", False)) == "Bearer shared-key"

    def _desktop(self):
        return {**self._worker(), "system_info": json.dumps({"device_type": "desktop"})}

    def test_a_joined_desktop_gets_the_key_this_server_issued_to_it(self):
        import app.main as m

        with (
            patch("app.main.FLEET_API_KEY", "shared-key"),
            patch("app.main.database.get_worker_key_state", new_callable=AsyncMock, return_value=("desk-key", True)),
            patch("app.main._validate_worker_url", return_value=("http://192.168.1.5:8081", None)),
        ):
            _, headers = asyncio.run(m._get_verified_worker_url(self._desktop()))
        assert headers["Authorization"] == "Bearer desk-key"

    @pytest.mark.parametrize("key_state", [(None, False), ("desk-key", False)])
    def test_a_desktop_never_gets_the_shared_key(self, key_state):
        """A joined Desktop takes only its own key, so the shared one is never sent to it."""
        import app.main as m

        with (
            patch("app.main.FLEET_API_KEY", "shared-key"),
            patch("app.main.database.get_worker_key_state", new_callable=AsyncMock, return_value=key_state),
            patch("app.main._validate_worker_url", return_value=("http://192.168.1.5:8081", None)),
            pytest.raises(m.HTTPException) as caught,
        ):
            asyncio.run(m._get_verified_worker_url(self._desktop()))
        assert caught.value.status_code == 503
        assert "not finished joining" in caught.value.detail


# ---------------------------------------------------------------------------
# Shared auth deps (app/deps.py) — guard branches
# ---------------------------------------------------------------------------


class TestDepsGuards:
    def test_require_writer_denies_viewer(self, client):
        # A writer-gated route (/api/stop) must 403 for a viewer.
        with _auth_viewer():
            resp = client.post("/api/stop/honeygain")
            assert resp.status_code == 403

    def test_require_private_network_blocks_public_ip(self):
        from fastapi import HTTPException

        from app.deps import _require_private_network

        req = MagicMock()
        req.client.host = "8.8.8.8"
        with pytest.raises(HTTPException) as ei:
            _require_private_network(req)
        assert ei.value.status_code == 403

    def test_require_private_network_allows_private_ip(self):
        from app.deps import _require_private_network

        req = MagicMock()
        req.client.host = "192.168.1.10"
        assert _require_private_network(req) is None

    def test_require_private_network_no_client_is_noop(self):
        from app.deps import _require_private_network

        req = MagicMock()
        req.client = None
        assert _require_private_network(req) is None


class TestWorkerAllowlistParsing:
    def test_parse_allowlist_mixed_entries(self):
        import app.worker_proxy as main

        with patch.dict(
            os.environ,
            {"CASHPILOT_WORKER_ALLOWED_HOSTS": "192.168.50.0/24, *.ts.net , charlie.local"},
        ):
            cidrs, suffixes, exact = main._parse_worker_allowlist()
        # Exact-collection asserts (not substring `in`) so CodeQL's
        # url-substring-sanitization heuristic isn't tripped by the test.
        assert cidrs == [main.ipaddress.ip_network("192.168.50.0/24")]
        assert suffixes == ["ts.net"]
        assert exact == {"charlie.local"}


class TestLoginRateLimitMetric:
    def test_login_rate_limit_records_metric(self, client):
        from fastapi import HTTPException

        def _raise_429(_ip, *_args):
            raise HTTPException(status_code=429, detail="Too many login attempts")

        with (
            patch("app.login_rate_limit.check_login_rate", side_effect=_raise_429),
            patch("app.main.metrics.record_rate_limit") as mock_metric,
        ):
            resp = client.post("/login", data={"username": "x", "password": "y"}, follow_redirects=False)
            assert resp.status_code == 429
            mock_metric.assert_called_once()


class TestImageDrift:
    """CashPilot-5wi: flag a deployed container whose image drifted from the catalog."""

    def test_split_image(self):
        from app.main import _split_image

        assert _split_image("ghcr.io/proxybaseorg/peer-cli@sha256:abc") == (
            "ghcr.io/proxybaseorg/peer-cli",
            "",
            "sha256:abc",
        )
        assert _split_image("proxybase/proxybase:latest") == ("proxybase/proxybase", "latest", "")
        assert _split_image("repo") == ("repo", "", "")
        # A registry:port is not mistaken for a tag.
        assert _split_image("localhost:5000/img:1.0")[0] == "localhost:5000/img"

    def test_image_outdated(self):
        from app.main import _image_outdated

        # Provider migrated the image path (the ProxyBase case) -> outdated.
        assert _image_outdated("proxybase/proxybase@sha256:old", "ghcr.io/proxybaseorg/peer-cli@sha256:new") is True
        # Same repo, re-pinned to a new digest -> outdated.
        assert _image_outdated("repo@sha256:aaa", "repo@sha256:bbb") is True
        # Same image -> not flagged.
        assert _image_outdated("repo@sha256:aaa", "repo@sha256:aaa") is False
        # Missing/empty images -> conservative, not flagged.
        assert _image_outdated("", "repo@sha256:x") is False
        assert _image_outdated("repo:1.0", "") is False
        # Same repo, tag vs digest (unresolvable) -> not flagged.
        assert _image_outdated("repo:1.0", "repo@sha256:x") is False


class TestAddingAUserDoesNotStealTheOwnersSession:
    """CashPilot-5e6: do_register signed the caller into the account it created.

    An owner adding a viewer was silently demoted into that viewer's session —
    losing their own access with no sign anything had happened beyond landing
    on a page with fewer controls. Only the first-run owner should be signed in
    here, which is the case the code was written for.
    """

    def _register(self, tmp_path, is_first):
        import app.auth as auth_module
        from app import database, setup_token
        from app.routers import auth as auth_router

        async def run():
            with (
                patch.object(database, "DB_DIR", tmp_path),
                patch.object(database, "DB_PATH", tmp_path / "u.db"),
            ):
                await database.init_db()
                setup_token.set_active("tok")
                if not is_first:
                    await database.create_user("owner", auth_module.hash_password("x" * 12), role="owner")
                request = MagicMock()
                request.session = {}
                request.headers = {}
                request.cookies = {}
                request.client = MagicMock(host="127.0.0.1")
                with patch.object(auth_module, "get_current_user", lambda r: {"uid": 1, "u": "owner", "r": "owner"}):
                    return await auth_router.do_register(
                        request,
                        username="newviewer",
                        password="A-real-passphrase-123",
                        password_confirm="A-real-passphrase-123",
                        setup_token="tok",
                    )

        return asyncio.run(run())

    def test_the_owner_keeps_their_own_session(self, tmp_path):
        resp = self._register(tmp_path, is_first=False)
        cookies = resp.raw_headers if hasattr(resp, "raw_headers") else []
        set_cookie = [v for k, v in cookies if k.lower() == b"set-cookie"]
        assert not set_cookie, "adding a user replaced the caller's session cookie"

    def test_the_owner_is_not_sent_to_the_dashboard_as_someone_else(self, tmp_path):
        resp = self._register(tmp_path, is_first=False)
        assert resp.headers["location"] == "/settings"

    def test_the_first_run_owner_is_still_signed_in(self, tmp_path):
        """The case this code exists for must keep working."""
        resp = self._register(tmp_path, is_first=True)
        set_cookie = [v for k, v in resp.raw_headers if k.lower() == b"set-cookie"]
        assert set_cookie, "the first owner was not signed in"
        assert resp.headers["location"] == "/setup"


class TestSpawnLogsAFailedTask:
    def test_a_failed_background_task_is_logged_and_its_callback_does_not_raise(self):
        import app.main as main

        callback_errors = []

        async def boom():
            raise RuntimeError("background boom")

        async def run():
            asyncio.get_running_loop().set_exception_handler(lambda loop, ctx: callback_errors.append(ctx))
            task = main._spawn(boom())
            for _ in range(3):
                await asyncio.sleep(0)
            return task

        with patch.object(main.logger, "error") as logged:
            task = asyncio.run(run())

        assert callback_errors == []
        assert task not in main._background_tasks
        logged.assert_called_once()
        assert isinstance(logged.call_args.kwargs["exc_info"], RuntimeError)

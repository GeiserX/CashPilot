"""Regression tests for worker command slug and worker proxy path validation."""

from __future__ import annotations

import asyncio
from unittest.mock import AsyncMock, patch

import httpx
import pytest
from fastapi import HTTPException
from fastapi.testclient import TestClient

from app import main


def _writer_session():
    return patch.object(main, "_require_writer", return_value={"username": "writer", "role": "writer"})


def _owner_session():
    return patch.object(main, "_require_owner", return_value={"username": "owner", "role": "owner"})


@pytest.fixture()
def client():
    return TestClient(main.app)


@pytest.mark.parametrize(
    ("command", "slug"),
    [
        ("start", "../update/self#"),
        ("remove", "../proxied/honeygain/1"),
        ("stop", "../proxied/honeygain/1/stop#"),
        ("start", "../isolation-check#"),
        ("remove", "honeygain?delete_volumes=true"),
        ("restart", "%2e%2e/update/self"),
        ("stop", "honeygain\\..\\status"),
        ("start", "honeygain\r\n"),
        ("stop", "."),
        ("stop", ".."),
        ("stop", ".hidden"),
        ("stop", "my app"),
        ("stop", ""),
        ("stop", "a/b"),
        ("remove", "honeygain#frag"),
    ],
)
def test_worker_command_rejects_traversal_and_query_injection(client, command, slug):
    sent: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        sent.append(request)
        return httpx.Response(200, json={"status": "ok"})

    transport = httpx.MockTransport(handler)
    worker = {"id": 1, "name": "w1", "status": "online", "url": "http://192.168.1.10:8081"}

    with (
        _writer_session(),
        patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
        patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=[]),
        patch.object(main, "_route_on", new_callable=AsyncMock, return_value=None),
        patch.object(main, "_get_verified_worker_url", new_callable=AsyncMock, return_value=(worker["url"], {})),
        patch("app.http_client.async_client", side_effect=lambda cls, **kw: httpx.AsyncClient(transport=transport)),
    ):
        resp = client.post("/api/workers/1/command", json={"command": command, "slug": slug})

    assert resp.status_code == 400, f"expected 400 for ({command!r}, {slug!r}), got {resp.status_code}: {resp.text}"
    assert sent == [], f"no outgoing worker request may be made, captured: {[str(r.url) for r in sent]}"


@pytest.mark.parametrize("slug", ["custom-my_app-1", "my.app", "MyApp"])
def test_worker_command_allows_valid_slug_and_hits_canonical_path(client, slug):
    sent: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        sent.append(request)
        return httpx.Response(200, json={"status": "stopped"})

    transport = httpx.MockTransport(handler)
    worker = {"id": 1, "name": "w1", "status": "online", "url": "http://192.168.1.10:8081"}

    with (
        _writer_session(),
        patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
        patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=[]),
        patch.object(main, "_route_on", new_callable=AsyncMock, return_value=None),
        patch.object(main, "_get_verified_worker_url", new_callable=AsyncMock, return_value=(worker["url"], {})),
        patch("app.http_client.async_client", side_effect=lambda cls, **kw: httpx.AsyncClient(transport=transport)),
    ):
        resp = client.post("/api/workers/1/command", json={"command": "stop", "slug": slug})

    assert resp.status_code == 200, resp.text
    assert len(sent) == 1
    assert sent[0].url.path == f"/api/containers/{slug}/stop"
    assert sent[0].url.query == b""


def test_worker_command_deploy_rejects_bad_slug_after_owner_auth(client):
    with _owner_session():
        resp = client.post("/api/workers/1/command", json={"command": "deploy", "slug": "../update/self#"})
    assert resp.status_code == 400


@pytest.mark.parametrize(
    "bad_path",
    [
        "api/containers/honeygain",
        "//evil.example/api/status",
        "/api/containers/../update/self",
        "/api/containers/./stop",
        "/api/containers//stop",
        "/api/containers/honeygain?delete_volumes=true",
        "/api/containers/honeygain#frag",
        "/api/containers/honeygain\\stop",
        "/api/containers/%2e%2e/update/self",
        "/api/containers/honeygain\n",
        "/api/containers/honey gain/stop",
        "/",
        "",
    ],
)
def test_proxy_to_worker_rejects_non_canonical_paths(bad_path):
    with pytest.raises(HTTPException) as exc_info:
        asyncio.run(main._proxy_to_worker(1, "POST", bad_path))
    assert exc_info.value.status_code == 400


@pytest.mark.parametrize("bad_slug", ["../update/self#", "honeygain?delete_volumes=true", ".hidden", ""])
def test_proxy_helpers_reject_invalid_slugs(bad_slug):
    with pytest.raises(HTTPException) as exc1:
        asyncio.run(main._proxy_worker_command(1, "stop", bad_slug))
    assert exc1.value.status_code == 400

    with pytest.raises(HTTPException) as exc2:
        asyncio.run(main._proxy_worker_logs(1, bad_slug))
    assert exc2.value.status_code == 400

    with pytest.raises(HTTPException) as exc3:
        asyncio.run(main._send_worker_deploy(1, bad_slug, {}))
    assert exc3.value.status_code == 400

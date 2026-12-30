"""Every client reads an answer up to a set size."""

from __future__ import annotations

import ast
import asyncio
import gzip
from pathlib import Path
from unittest.mock import AsyncMock, patch

import httpx
import pytest
from fastapi import HTTPException

from app import http_client, main

APP = Path(__file__).resolve().parents[1] / "app"


def _get(body: bytes, limit: int, **headers: str) -> httpx.Response:
    async def run():
        # A stream, as a real answer is: content= would be in memory already.
        async def chunks():
            for i in range(0, len(body), 1000):
                yield body[i : i + 1000]

        transport = httpx.MockTransport(lambda _: httpx.Response(200, headers=headers, content=chunks()))
        async with httpx.AsyncClient(transport=transport, event_hooks=http_client.limit_answer(limit)) as client:
            return await client.get("http://provider.test/")

    return asyncio.run(run())


def test_an_answer_is_read_whole_up_to_its_limit_only():
    body = b"x" * 30_000
    assert _get(body, len(body)).content == body
    with pytest.raises(http_client.AnswerTooLarge):
        _get(body, len(body) - 1)


def test_the_limit_counts_the_unpacked_answer():
    packed = gzip.compress(b'{"ok": 1}' + b" " * 100_000)
    headers = {"content-encoding": "gzip"}
    assert _get(packed, 200_000, **headers).json() == {"ok": 1}
    with pytest.raises(http_client.AnswerTooLarge):
        _get(packed, 50_000, **headers)


def test_a_worker_answer_past_the_limit_is_a_502(monkeypatch):
    monkeypatch.setattr(http_client, "MAX_WORKER_ANSWER", 100, raising=False)
    transport = httpx.MockTransport(lambda _: httpx.Response(200, json={"logs": "x" * 200}))
    worker = {"id": 1, "name": "w1", "url": "http://192.168.1.10:8081"}
    with (
        patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
        patch.object(main, "_get_verified_worker_url", new_callable=AsyncMock, return_value=(worker["url"], {})),
        patch.object(
            http_client, "async_client", lambda factory, **kw: httpx.AsyncClient(**{**kw, "transport": transport})
        ),
        pytest.raises(HTTPException) as refused,
    ):
        asyncio.run(main._proxy_to_worker(1, "GET", "/api/status"))
    assert refused.value.status_code == 502
    assert refused.value.detail.startswith("The worker's answer was too large to read.")
    # The worker may have done what it was asked.
    assert main._outcome_unknown(refused.value)


#: The clients that count what they read themselves, and the worker's own report to its server.
OWN_LIMIT = {"miner_read.py": 1, "worker_api.py": 2}


def test_every_client_that_reads_whole_answers_has_a_limit():
    without: dict[str, int] = {}
    seen = 0
    for path in sorted(APP.rglob("*.py")):
        for node in ast.walk(ast.parse(path.read_text(encoding="utf-8"))):
            if not isinstance(node, ast.Call) or ast.unparse(node.func) not in (
                "httpx.AsyncClient",
                "http_client.async_client",
            ):
                continue
            seen += 1
            if path.name == "base.py":
                # Its keywords come from a dict; the next test reads the client.
                continue
            if "event_hooks" not in {k.arg for k in node.keywords}:
                without[path.name] = without.get(path.name, 0) + 1
    assert seen > 15
    assert without == OWN_LIMIT


def test_a_collector_client_has_the_limit():
    from app.collectors.storj import StorjCollector

    client = StorjCollector(api_url="http://node.test")._get_client()
    assert client.event_hooks["response"]
    asyncio.run(client.aclose())


def test_an_oversized_reputation_answer_falls_back(monkeypatch):
    import json

    from app import ipgeo

    ipgeo.clear_reputation_cache()
    monkeypatch.setattr(http_client, "MAX_PROVIDER_ANSWER", 120)

    def make_client(body: bytes):
        def chunks():
            for i in range(0, len(body), 32):
                yield body[i : i + 32]

        transport = httpx.MockTransport(lambda req: httpx.Response(200, content=chunks(), request=req))
        real_client = httpx.Client

        def factory(*args, **kwargs):
            return real_client(*args, transport=transport, **kwargs)

        return factory

    small = json.dumps({"is_datacenter": False, "is_proxy": False, "is_vpn": False, "asn": {"type": "isp"}}).encode()
    assert len(small) <= 120
    big = json.dumps(
        {"is_datacenter": False, "is_proxy": False, "is_vpn": False, "asn": {"type": "isp"}, "pad": "x" * 200}
    ).encode()
    assert len(big) > 120

    try:
        with patch.object(httpx, "Client", side_effect=make_client(small)):
            ok = ipgeo.classify_ip("81.61.1.9", force=True)
        assert ok["checked"] is True
        assert ok["ip_type"] == "residential"

        ipgeo.clear_reputation_cache()
        with patch.object(httpx, "Client", side_effect=make_client(big)):
            over = ipgeo.classify_ip("81.61.1.9", force=True)
        assert over["checked"] is False
        assert over["ip_type"] == "unknown"
        assert over["source"] == "fallback"
    finally:
        ipgeo.clear_reputation_cache()

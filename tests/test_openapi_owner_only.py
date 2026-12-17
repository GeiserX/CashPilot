"""The API schema and its reference page answer the owner only (ux-plan N13).

CashPilot-4ks turned FastAPI's anonymous /docs, /redoc and /openapi.json off,
because the schema maps the whole admin surface. app/routers/api_docs.py serves
the same schema again, behind the owner guard: /api/openapi.json for scripts
with the admin API key, and /api/docs as a plain HTML page in the app's theme.
"""

from __future__ import annotations

import re

import httpx
import pytest
import pytest_asyncio

from app import auth, database, main

pytestmark = pytest.mark.asyncio
SCHEMA = "/api/openapi.json"
DOCS = "/api/docs"


@pytest_asyncio.fixture
async def db(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    await database.init_db()
    yield database
    await database.close_shared()


_ASSET = re.compile(r"""<(?:script|link|img|iframe)\b[^>]*\b(?:src|href)=["']?((?:https?:)?//[^"'\s>]+)""", re.I)
_SCRIPT = re.compile(r"<script\b[^>]*>", re.I)


def _external_assets(html: str) -> set[str]:
    return set(_ASSET.findall(html))


def _scripts(html: str) -> set[str]:
    return {re.sub(r'nonce="[^"]*"', "", tag) for tag in _SCRIPT.findall(html)}


def _client(credential: str, monkeypatch) -> httpx.AsyncClient:
    monkeypatch.setenv("CASHPILOT_READONLY_API_KEY", "test-reader")
    monkeypatch.setenv("CASHPILOT_ADMIN_API_KEY", "test-admin")
    monkeypatch.setattr(auth._fleet_key_mod, "resolve_fleet_key", lambda: "test-fleet")
    headers, cookies = {}, {}
    if credential in {"reader", "fleet", "admin"}:
        headers["Authorization"] = f"Bearer test-{credential}"
    if credential in {"viewer", "writer", "owner"}:
        cookies[auth.SESSION_COOKIE] = auth.create_session_token(2, credential, credential)
    return httpx.AsyncClient(
        transport=httpx.ASGITransport(app=main.app),
        base_url="http://test",
        headers=headers,
        cookies=cookies,
        follow_redirects=False,
    )


@pytest.mark.parametrize(
    ("credential", "status"),
    [("anonymous", 401), ("viewer", 403), ("writer", 403), ("reader", 403), ("fleet", 403)],
)
async def test_the_schema_refuses_everyone_but_the_owner(db, monkeypatch, credential, status):
    async with _client(credential, monkeypatch) as client:
        response = await client.get(SCHEMA)
    assert response.status_code == status
    assert "paths" not in response.text


@pytest.mark.parametrize("credential", ["owner", "admin"])
async def test_the_owner_and_the_admin_key_get_the_schema(db, monkeypatch, credential):
    async with _client(credential, monkeypatch) as client:
        response = await client.get(SCHEMA)
    assert response.status_code == 200, response.text
    assert response.headers["cache-control"] == "no-store"
    doc = response.json()
    assert doc["openapi"].startswith("3.")
    assert doc["info"]["title"]
    paths = doc["paths"]
    assert {"/api/health", "/api/services", "/api/workers/heartbeat"} <= set(paths)
    # The two routes that serve the schema are not part of it.
    assert SCHEMA not in paths and DOCS not in paths


async def test_the_page_sends_an_anonymous_caller_to_login(db, monkeypatch):
    async with _client("anonymous", monkeypatch) as client:
        response = await client.get(DOCS)
    assert response.status_code == 303
    # The sign-in comes back here (F100).
    assert response.headers["location"] == "/login?next=%2Fapi%2Fdocs"


@pytest.mark.parametrize("credential", ["viewer", "writer", "reader", "fleet"])
async def test_the_page_refuses_a_non_owner(db, monkeypatch, credential):
    async with _client(credential, monkeypatch) as client:
        response = await client.get(DOCS)
    assert response.status_code == 403
    assert "/api/health" not in response.text


async def test_the_owner_page_lists_the_operations_with_no_external_asset(db, monkeypatch):
    async with _client("owner", monkeypatch) as client:
        response = await client.get(DOCS)
    assert response.status_code == 200, response.text
    assert response.headers["cache-control"] == "no-store"
    html = response.text
    assert ">/api/health<" in html
    assert 'href="/api/openapi.json"' in html
    # Every operation in the schema is on the page, with its method badge.
    schema = main.app.openapi()
    operations = sum(
        1 for item in schema["paths"].values() for m in ("get", "post", "put", "patch", "delete") if m in item
    )
    assert html.count('class="api-method ') == operations
    assert html.count('class="api-method api-m-delete"') >= 1
    # No Swagger, no ReDoc, no CDN: the page adds no asset from another origin
    # to what base.html already loads (its fonts, which plan item G8 vendors),
    # and no script of its own, so it keeps working when the CSP is 'self'.
    async with _client("owner", monkeypatch) as client:
        settings = (await client.get("/settings")).text
    assert _external_assets(html) <= _external_assets(settings)
    assert _scripts(html) <= _scripts(settings)
    assert "swagger" not in html.lower() and "redoc" not in html.lower()


async def test_the_settings_page_links_to_the_reference(db, monkeypatch):
    async with _client("owner", monkeypatch) as client:
        response = await client.get("/settings")
    assert response.status_code == 200
    assert 'href="/api/docs"' in response.text


async def test_the_count_sentence_carries_its_own_punctuation(db, monkeypatch):
    # The full stop is part of the translated message, so a locale can end the
    # sentence its own way (。 in Japanese, । in Hindi, none in Thai); the
    # template adds none after it.
    async with _client("owner", monkeypatch) as client:
        response = await client.get(DOCS)
    assert re.search(r" \d+ operations\.</p>", response.text)
    async with _client("owner", monkeypatch) as client:
        response = await client.get(DOCS, headers={"Accept-Language": "ja"})
    assert re.search(r"\d+ 件の操作。</p>", response.text), response.text[:2000]


async def test_the_curl_line_follows_a_trusted_proxy_only(db, monkeypatch):
    from app import deps

    forwarded = {"X-Forwarded-Proto": "https", "X-Forwarded-Host": "cp.example.net"}
    async with _client("owner", monkeypatch) as client:
        html = (await client.get(DOCS, headers=forwarded)).text
    assert 'Bearer $CASHPILOT_ADMIN_API_KEY" http://test/api/openapi.json' in html
    # Behind a TLS proxy the app sees http; with the opt-in the line shows the
    # address the owner actually used, so the admin key is not sent in clear.
    monkeypatch.setattr(deps, "_TRUST_PROXY", True)
    async with _client("owner", monkeypatch) as client:
        html = (await client.get(DOCS, headers=forwarded)).text
    assert 'Bearer $CASHPILOT_ADMIN_API_KEY" https://cp.example.net/api/openapi.json' in html


async def test_the_page_lights_the_settings_nav_and_hides_developer_notes(db, monkeypatch):
    async with _client("owner", monkeypatch) as client:
        html = (await client.get(DOCS)).text
    assert re.search(r'href="/settings" class="sidebar-link active"', html)
    assert 'data-page="api-docs"' in html
    # Source files and bead ids in parentheses, from the handlers' docstrings,
    # are not shown.
    shown = " ".join(re.findall(r'class="api-(?:sum|desc)">([^<]*)<', html))
    assert "The newest owner-action audit rows, owner only." in shown
    assert "(app/" not in shown and "(CashPilot-" not in shown


async def test_an_optional_model_body_lists_its_fields():
    # PR #1253 review: FastAPI writes an optional model body (`Model | None`)
    # as anyOf [$ref, null]. The page named it "Model | null" and found no
    # component of that name, so its fields were missing.
    from app.routers import api_docs

    schema = main.app.openapi()
    components = schema["components"]["schemas"]
    seen = 0
    for item in schema["paths"].values():
        for method in ("get", "post", "put", "patch", "delete"):
            operation = item.get(method) or {}
            for spec in ((operation.get("requestBody") or {}).get("content") or {}).values():
                options = (spec.get("schema") or {}).get("anyOf") or []
                refs = [o["$ref"].rsplit("/", 1)[-1] for o in options if "$ref" in o]
                if len(refs) != 1 or {"type": "null"} not in options:
                    continue
                seen += 1
                body = api_docs._body(operation, components)
                assert body["name"] == f"{refs[0]} | null"
                assert [f["name"] for f in body["fields"]] == list(components[refs[0]].get("properties", {})), refs[0]
                assert body["fields"], f"{method.upper()} body {refs[0]} lists no fields"
    assert seen, "no optional model body left to check; FastAPI's shape changed"

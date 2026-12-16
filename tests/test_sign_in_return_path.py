"""F100: signing in returns to the page that asked for it, and never leaves this site.

A bookmarked /fleet or /settings sent a signed-out owner to /login, and the
sign-in then always landed on /. The page now goes to /login?next=<path>, and
the sign-in follows ``next`` only when it is a path on this server.
"""

from __future__ import annotations

import asyncio
from urllib.parse import quote

import pytest
from fastapi.testclient import TestClient

from app import auth, database
from app import login_rate_limit as rl
from app.main import app

PW = "owner-password-1"


@pytest.fixture
def client(tmp_path, monkeypatch):
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "t.db")

    async def _init():
        await database.init_db()
        await database.create_user("owner1", auth.hash_password(PW), "owner")

    asyncio.run(_init())
    rl._login_attempts.clear()
    yield TestClient(app, raise_server_exceptions=False, follow_redirects=False)
    rl._login_attempts.clear()


def _sign_in(client, next_value=None):
    data = {"username": "owner1", "password": PW}
    if next_value is not None:
        data["next"] = next_value
    return client.post("/login", data=data)


@pytest.mark.parametrize(
    ("page", "back"),
    [("/fleet", "/fleet"), ("/settings", "/settings"), ("/catalog?service=honeygain", "/catalog?service=honeygain")],
)
def test_a_signed_out_page_names_itself_to_the_sign_in(client, page, back):
    res = client.get(page)
    assert res.status_code == 303
    assert res.headers["location"] == f"/login?next={quote(back, safe='')}"


def test_the_root_needs_no_return_path(client):
    assert client.get("/").headers["location"] == "/login"


def test_the_dashboard_with_a_query_names_it(client):
    """F100 review: /?view=week lost its query on the way to the sign-in."""
    res = client.get("/?view=week")
    assert res.status_code == 303
    assert res.headers["location"] == "/login?next=" + quote("/?view=week", safe="")
    assert _sign_in(client, "/?view=week").headers["location"] == "/?view=week"


def test_the_api_reference_names_itself(client):
    """F100 review: a bookmarked /api/docs went to plain /login."""
    res = client.get("/api/docs")
    assert res.status_code == 303
    assert res.headers["location"] == "/login?next=" + quote("/api/docs", safe="")
    assert _sign_in(client, "/api/docs").headers["location"] == "/api/docs"


def test_the_sign_in_form_carries_it(client):
    html = client.get("/login?next=%2Ffleet").text
    assert '<input type="hidden" name="next" value="/fleet">' in html


def test_the_sign_in_returns_there(client):
    res = _sign_in(client, "/settings#set-notifications")
    assert res.status_code == 303
    assert res.headers["location"] == "/settings#set-notifications"


def test_a_failed_sign_in_keeps_it(client):
    res = client.post("/login", data={"username": "owner1", "password": "wrong", "next": "/fleet"})
    assert res.status_code == 401
    assert '<input type="hidden" name="next" value="/fleet">' in res.text


def test_a_signed_in_visit_to_the_sign_in_goes_there(client):
    _sign_in(client)
    assert client.get("/login?next=%2Ffleet").headers["location"] == "/fleet"


@pytest.mark.parametrize(
    "bad",
    [
        "https://evil.example/",
        "//evil.example/",
        "/\\evil.example/",
        "\\\\evil.example",
        "javascript:alert(1)",
        "evil.example",
        "/\r\nSet-Cookie: x=1",
        "/\tevil",
        "/login",
        "/logout",
        "",
        "/" + "a" * 600,
        # The review's cases (F100): every way a value can name another site.
        "//evil.example",
        "/\\evil.example",
        "//user:pass@evil.example/",
        "/%2F%2Fevil.example",
        "/%2f/evil.example",
        "/%5Cevil.example",
        "/%5C%5Cevil.example",
        "/fl\teet",
        "/fleet\n/evil",
        "/fleet%0d%0aSet-Cookie:%20x=1",
        "/fleet%09",
        "javascript:alert(1)//",
        "JavaScript:alert(1)",
        " /fleet",
        "/fleet?" + "a" * 5000,
    ],
)
def test_anything_but_a_path_on_this_server_lands_on_the_dashboard(client, bad):
    form = client.get("/login?next=" + quote(bad, safe=""))
    assert form.status_code == 200
    assert 'name="next"' not in form.text
    res = _sign_in(client, bad)
    assert res.status_code == 303
    assert res.headers["location"] == "/"


@pytest.mark.parametrize("bad", ["//evil.example", "/%2F%2Fevil.example", "/%5Cevil.example", "javascript:alert(1)"])
def test_a_signed_out_page_never_names_another_site(client, bad):
    """The redirect to the sign-in takes the page's own path: whatever the query holds stays a path here."""
    res = client.get("/fleet?x=" + quote(bad, safe=""))
    location = res.headers["location"]
    assert location.startswith("/login?next=%2Ffleet%3Fx%3D")
    assert "//" not in location and "\\" not in location


@pytest.mark.parametrize("good", ["/fleet", "/catalog?service=honeygain", "/settings?tab=a%2Fb", "/fleet/" + "a" * 400])
def test_a_path_on_this_server_is_followed(client, good):
    """Negative control for the list above: a plain path still goes through."""
    assert _sign_in(client, good).headers["location"] == good


def test_the_path_is_escaped_in_the_form(client):
    html = client.get("/login?next=" + quote('/fleet"><script>alert(1)</script>', safe="")).text
    assert "<script>alert(1)</script>" not in html
    assert 'value="/fleet&#34;&gt;&lt;script&gt;' in html or 'value="/fleet&quot;&gt;&lt;script&gt;' in html

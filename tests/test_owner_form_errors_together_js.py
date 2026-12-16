"""N06: the owner form reports a bad password and a bad setup token together.

The first-run form stopped at a short password before it sent anything, so a
wrong setup token showed only on a second submit. When a token is typed, the
form now sends the request anyway: the server checks the token before the
password (do_register) and creates nothing with a bad password, so a 403
means both are wrong and both are shown at once. With no token the form says
so next to the password problem, without a request.

The inline script that declares handleRegister runs whole in node, cut at its
own <script> and </script> tags. The server half runs through the real
/register route on a throwaway database.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from html.parser import HTMLParser
from pathlib import Path
from unittest.mock import patch

import httpx
import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
ONBOARDING = ROOT / "app/templates/onboarding.html"
SHORT = "Password must be at least 10 characters"
REJECTED = "That setup token was not accepted."
MISSING = "The setup token is required."

_HARNESS = r"""
const [code, scenario] = process.argv.slice(-2).map((a, i) => i ? JSON.parse(a) : a);
const make = (tag) => ({ tag, children: [], textContent: '', innerHTML: '', disabled: false, value: '',
  classList: { set: new Set(), add(c) { this.set.add(c); }, remove(c) { this.set.delete(c); } },
  replaceChildren(...kids) { this.children = kids; this.textContent = kids.map(k => k.textContent).join('\n'); } });
const el = {};
for (const id of ['reg-error', 'submit-btn', 'username', 'password', 'password_confirm', 'setup_token']) el[id] = make('div');
for (const n of [1, 2, 3, 4]) el[`step-${n}`] = make('div');
el.username.value = 'owner';
el.password.value = scenario.password;
el.password_confirm.value = scenario.password;
el.setup_token.value = scenario.token;
const document = { getElementById: id => el[id] || null, createElement: make,
  querySelectorAll: sel => sel === '.step' ? [1, 2, 3, 4].map(n => el[`step-${n}`]) : [] };
const requests = [];
const fetch = async (url, opts) => { requests.push(url); return { type: 'basic', status: scenario.status, text: async () => '' }; };
const setTimeout = () => {};
const run = new Function('document', 'fetch', 'setTimeout', 't',
  code + '; return handleRegister;')(document, fetch, setTimeout, globalThis.t);
(async () => {
  await run({ preventDefault() {} });
  const step = [1, 2, 3, 4].find(n => el[`step-${n}`].classList.set.has('active')) ?? null;
  console.log(JSON.stringify({ requests, step, error: el['reg-error'].textContent,
    visible: el['reg-error'].classList.set.has('visible') }));
})();
"""


class _ScriptExtractor(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=False)
        self.scripts: list[str] = []
        self._buf: list[str] | None = None

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag.lower() == "script":
            self._buf = []

    def handle_endtag(self, tag: str) -> None:
        if tag.lower() == "script" and self._buf is not None:
            self.scripts.append("".join(self._buf))
            self._buf = None

    def handle_data(self, data: str) -> None:
        if self._buf is not None:
            self._buf.append(data)


def _code() -> str:
    """The whole inline script that declares handleRegister, its Jinja filled with a marker."""
    html = ONBOARDING.read_text(encoding="utf-8")
    parser = _ScriptExtractor()
    parser.feed(html)
    blocks = [b for b in parser.scripts if "function handleRegister(" in b]
    assert len(blocks) == 1, "onboarding.html must declare handleRegister in exactly one inline script"
    return re.sub(r"\{\{.*?\}\}", json.dumps("CashPilot setup token:"), blocks[0])


def _run(**scenario) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, _code(), json.dumps(scenario)], capture_output=True, text=True, timeout=30
    )
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_a_short_password_and_a_wrong_token_show_both_after_one_submit():
    result = _run(password="ninechars", token="wrong", status=403)
    assert result["requests"] == ["/register"]
    assert SHORT in result["error"] and REJECTED in result["error"], result
    assert result["visible"] and result["step"] is None


def test_a_short_password_with_a_good_token_shows_only_the_password():
    result = _run(password="ninechars", token="right", status=400)
    assert result["error"] == SHORT and result["step"] is None


def test_a_short_password_with_no_token_says_both_without_a_request():
    result = _run(password="ninechars", token="", status=403)
    assert result["requests"] == []
    assert SHORT in result["error"] and MISSING in result["error"], result
    assert result["visible"]


TOKEN = "the-real-one-time-token"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("token", "password", "confirm", "status"),
    [
        pytest.param("wrong", "ninechars", "ninechars", 403, id="bad-token-short-password"),
        pytest.param("wrong", "A-real-passphrase-123", "another-passphrase-1", 403, id="bad-token-mismatch"),
        pytest.param(TOKEN, "ninechars", "ninechars", 400, id="good-token-short-password"),
    ],
)
async def test_the_server_refuses_the_token_first_and_creates_no_user(
    tmp_path, monkeypatch, token, password, confirm, status
):
    """The form relies on this: a 403 answers for the token and leaves no account behind.

    The good-token case shows the gate is armed and the password is still
    checked after it.
    """
    from app import auth, database, setup_token
    from app.main import app

    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "owner-form.db")
    form = {"username": "newowner", "password": password, "password_confirm": confirm, "setup_token": token}
    try:
        await database.init_db()
        setup_token.set_active(TOKEN)
        with patch.object(auth, "hash_password_async", wraps=auth.hash_password_async) as hashed:
            async with httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://test") as session:
                response = await session.post("/register", data=form, follow_redirects=False)
        assert response.status_code == status, response.text[:300]
        assert await database.list_users() == []
        hashed.assert_not_called()
    finally:
        await database.close_shared()

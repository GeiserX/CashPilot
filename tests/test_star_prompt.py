"""The one-time GitHub star note (app/routers/star_prompt.py).

The first payout someone confirms arms it. A click on the link or on the cross
ends it for the install, and nothing re-arms it. Only people who can confirm
payouts see it, and the browser runs the real app.js functions in node.
"""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import subprocess
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest
from fastapi.testclient import TestClient

from app import database
from app.main import app
from app.routers import star_prompt
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app/static/js/app.js"


@asynccontextmanager
async def _noop_lifespan(a):
    yield


@pytest.fixture
def real_db(tmp_path):
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
    ):
        asyncio.run(database.init_db())
        yield


def _as(role):
    return patch("app.auth.get_current_user", return_value={"u": "someone", "r": role, "uid": 1})


@pytest.fixture
def client(real_db):
    app.router.lifespan_context = _noop_lifespan
    with TestClient(app, raise_server_exceptions=False) as c:
        yield c


class TestOncePerInstall:
    def test_the_first_confirmation_arms_it(self, real_db):
        assert asyncio.run(database.get_config(star_prompt.STATE_KEY)) is None
        assert asyncio.run(star_prompt.arm()) is True
        assert asyncio.run(database.get_config(star_prompt.STATE_KEY)) == "armed"
        # A second payout before an answer keeps it showing, nothing more.
        assert asyncio.run(star_prompt.arm()) is True

    @pytest.mark.parametrize("action", ["clicked", "dismissed"])
    def test_an_answer_ends_it_for_good(self, client, action):
        asyncio.run(star_prompt.arm())
        with _as("writer"):
            assert client.get("/api/star-prompt").json() == {"show": True}
            assert client.post("/api/star-prompt", json={"action": action}).json() == {"show": False}
            assert client.get("/api/star-prompt").json() == {"show": False}
        # Later payouts never bring it back.
        assert asyncio.run(star_prompt.arm()) is False
        assert asyncio.run(database.get_config(star_prompt.STATE_KEY)) == action

    def test_a_slow_first_confirmation_cannot_overwrite_a_dismissal(self, real_db):
        get_config = database.get_config

        async def read_before_another_writer_answers(key):
            state = await get_config(key)
            if state is None:
                await database.set_config(key, "dismissed")
            return state

        with patch.object(database, "get_config", read_before_another_writer_answers):
            assert asyncio.run(star_prompt.arm()) is False
        assert asyncio.run(get_config(star_prompt.STATE_KEY)) == "dismissed"

    def test_no_payout_means_no_note(self, client):
        with _as("owner"):
            assert client.get("/api/star-prompt").json() == {"show": False}

    def test_a_failed_save_never_fails_the_payout(self):
        with patch.object(database, "get_config", AsyncMock(side_effect=Exception("database is locked"))):
            assert asyncio.run(star_prompt.arm()) is False


class TestTheConfirmEndpoint:
    def test_the_first_confirmation_says_show_it(self, client):
        with (
            _as("writer"),
            patch("app.main.database.confirm_payout", AsyncMock(return_value=True)),
            patch("app.main._retire_payout_alert", AsyncMock()),
        ):
            first = client.post("/api/earnings/payouts/1/confirm").json()
            client.post("/api/star-prompt", json={"action": "dismissed"})
            second = client.post("/api/earnings/payouts/2/confirm").json()
        assert first["confirmed"] is True and first["star_prompt"] is True
        assert second["confirmed"] is True and second["star_prompt"] is False


class TestWhoSeesIt:
    def test_a_viewer_cannot_read_or_end_it(self, client):
        asyncio.run(star_prompt.arm())
        with _as("viewer"):
            assert client.get("/api/star-prompt").status_code == 403
            assert client.post("/api/star-prompt", json={"action": "dismissed"}).status_code == 403
        assert asyncio.run(database.get_config(star_prompt.STATE_KEY)) == "armed"

    def test_only_the_two_answers_are_accepted(self, client):
        with _as("owner"):
            assert client.post("/api/star-prompt", json={"action": "armed"}).status_code == 400
            assert client.post("/api/star-prompt", json=["clicked"]).status_code == 400
        assert asyncio.run(database.get_config(star_prompt.STATE_KEY)) is None

    @pytest.mark.parametrize(("role", "shown"), [("owner", True), ("writer", True), ("viewer", False)])
    def test_the_dashboard_carries_the_note_hidden(self, client, role, shown):
        with _as(role):
            html = client.get("/").text
        assert ('id="star-note"' in html) is shown
        if shown:
            note = html.split('id="star-note"', 1)[1].split("</p>", 1)[0]
            assert note.lstrip().startswith("hidden")
            assert 'href="https://github.com/GeiserX/CashPilot"' in note
            assert note.count('data-action="starPromptDone"') == 2


_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const grab = name => {
  const i = src.indexOf(`function ${name}(`);
  if (i < 0) throw new Error(`${name} is not in app.js`);
  const end = src.indexOf('\n  }\n', i);
  return src.slice(src.lastIndexOf('\n', i) + 1, end + 4);
};
if (!/\n    starPromptDone,\n/.test(src)) throw new Error('starPromptDone is not on CP');
const fns = ['showStarPrompt', 'loadStarPrompt', 'starPromptDone', 'confirmPayout'].map(grab).join('\n');
const note = { hidden: true, remove() { this.removed = true; } };
const calls = [];
let confirmReply = { ok: true, confirmed: true, star_prompt: true };
let stateReply = { show: true };
let postFails = false;
const api = async (url, opts = {}) => {
  calls.push(`${opts.method || 'GET'} ${url} ${opts.body ? JSON.stringify(opts.body) : ''}`.trim());
  if (url.endsWith('/confirm')) return confirmReply;
  if (url === '/api/star-prompt' && opts.method === 'POST') { if (postFails) throw new Error('500'); return { show: false }; }
  if (url === '/api/star-prompt') return stateReply;
  return {};
};
const document = { getElementById: id => (id === 'star-note' && !note.removed ? note : null) };
const stubs = { toast() {}, loadPayoutQueue() {}, loadDashboardStats() {}, loadCollectorAlerts() {} };
const names = Object.keys(stubs);
const make = canWrite => new Function('document', 'api', 't', '_canWrite', ...names,
  `${fns}; return { loadStarPrompt, starPromptDone, confirmPayout };`,
)(document, api, k => k, canWrite, ...names.map(n => stubs[n]));
(async () => {
  const out = {};
  const w = make(true);
  await w.confirmPayout('1', 'Honeygain');
  out.afterFirstConfirm = note.hidden;
  const pendingLoad = w.loadStarPrompt();
  await w.starPromptDone('dismissed');
  await pendingLoad;
  out.afterDismiss = { hidden: note.hidden, last: calls[calls.length - 1] };
  confirmReply = { ok: true, confirmed: true, star_prompt: false };
  await w.confirmPayout('2', 'Honeygain');
  out.afterLaterConfirm = note.hidden;
  note.removed = false; // A fresh dashboard load.
  await w.loadStarPrompt();
  out.afterLoad = note.hidden;
  postFails = true;
  await w.starPromptDone('clicked');
  out.afterFailedSave = note.hidden;
  note.hidden = true;
  calls.length = 0;
  await make(false).loadStarPrompt();
  out.viewer = { hidden: note.hidden, calls: [...calls] };
  console.log(JSON.stringify(out));
})().catch(err => { console.log(JSON.stringify({ error: String(err && err.stack || err) })); });
"""


@pytest.fixture(scope="module")
def browser():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    data = json.loads(out.stdout)
    assert "error" not in data, data.get("error")
    return data


class TestTheBrowserSide:
    def test_the_first_confirmation_shows_the_note_at_once(self, browser):
        assert browser["afterFirstConfirm"] is False

    def test_dismiss_hides_it_and_saves_the_answer(self, browser):
        assert browser["afterDismiss"]["hidden"] is True
        assert browser["afterDismiss"]["last"] == 'POST /api/star-prompt {"action":"dismissed"}'

    def test_a_later_confirmation_keeps_it_hidden(self, browser):
        assert browser["afterLaterConfirm"] is True

    def test_the_dashboard_load_shows_an_armed_note(self, browser):
        assert browser["afterLoad"] is False

    def test_a_failed_save_still_hides_it(self, browser):
        assert browser["afterFailedSave"] is True

    def test_a_viewer_never_asks(self, browser):
        assert browser["viewer"] == {"hidden": True, "calls": []}

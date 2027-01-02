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
if (!/\n    starPromptDone,\n/.test(src)) throw new Error('starPromptDone is not on CP');
const fns = src.slice(src.indexOf('  async function confirmPayout('), src.indexOf('  async function rejectPayout('));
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
const stubs = { toast() {}, loadPayoutQueue() {}, loadDashboardStats() {}, loadCollectorAlerts() {}, loadServicesTable() {} };
const names = Object.keys(stubs);
const stored = new Map();
const storage = {
  getItem: key => stored.get(key) ?? null,
  setItem: (key, value) => stored.set(key, value),
  removeItem: key => stored.delete(key),
};
const make = (canWrite, local = storage) => new Function('document', 'api', 't', '_canWrite', 'localStorage', ...names,
  `${fns}; return { loadStarPrompt, starPromptDone, confirmPayout };`,
)(document, api, k => k, canWrite, local, ...names.map(n => stubs[n]));
(async () => {
  const out = {};
  const w = make(true);
  await w.confirmPayout('1', 'Honeygain');
  out.afterFirstConfirm = note.hidden;
  const pendingLoad = w.loadStarPrompt();
  const saving = w.starPromptDone('dismissed');
  out.hiddenBeforeSave = note.hidden;
  await saving;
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
  for (const action of ['clicked', 'dismissed']) {
    stored.clear();
    postFails = true;
    note.removed = false;
    note.hidden = false;
    await make(true).starPromptDone(action);
    const failed = { hidden: note.hidden, saved: [...stored.values()] };
    const reload = async () => {
      note.removed = false;
      note.hidden = true;
      calls.length = 0;
      await make(true).loadStarPrompt();
      return { hidden: note.hidden, calls: [...calls], saved: [...stored.values()] };
    };
    const offline = await reload();
    postFails = false;
    out[action] = { failed, offline, recovered: await reload() };
  }
  // A different install at the same origin must not retry the first one's answer.
  globalThis.CP_BASE = '/one';
  postFails = true;
  await make(true).starPromptDone('dismissed');
  globalThis.CP_BASE = '/two';
  postFails = false;
  note.removed = false;
  calls.length = 0;
  await make(true).loadStarPrompt();
  out.otherInstall = { hidden: note.hidden, calls: [...calls], saved: [...stored.values()] };
  globalThis.CP_BASE = '/one';
  calls.length = 0;
  await make(true).loadStarPrompt();
  out.firstInstall = { hidden: note.hidden, calls: [...calls], saved: [...stored.values()] };
  delete globalThis.CP_BASE;
  // A browser that denies storage must still be able to send the answer.
  const denied = new Proxy({}, { get() { throw new Error('Storage denied'); } });
  note.removed = false;
  calls.length = 0;
  const restricted = make(true, denied);
  await restricted.loadStarPrompt();
  out.shownWhenRestricted = !note.hidden;
  await restricted.starPromptDone('clicked');
  out.restricted = { hidden: note.hidden, calls: [...calls] };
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
        assert browser["hiddenBeforeSave"] is True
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

    @pytest.mark.parametrize("action", ["dismissed", "clicked"])
    def test_a_failed_action_is_retried_before_showing_the_note(self, browser, action):
        post = f'POST /api/star-prompt {{"action":"{action}"}}'
        assert browser[action]["failed"] == {"hidden": True, "saved": [action]}
        assert browser[action]["offline"] == {"hidden": True, "calls": [post], "saved": [action]}
        assert browser[action]["recovered"] == {"hidden": True, "calls": [post], "saved": []}

    def test_pending_answers_are_scoped_to_the_installation_base_path(self, browser):
        assert browser["otherInstall"] == {"hidden": False, "calls": ["GET /api/star-prompt"], "saved": ["dismissed"]}
        assert browser["firstInstall"] == {
            "hidden": True,
            "calls": ['POST /api/star-prompt {"action":"dismissed"}'],
            "saved": [],
        }

    def test_blocked_storage_does_not_block_showing_or_answering(self, browser):
        assert browser["shownWhenRestricted"] is True
        assert browser["restricted"] == {
            "hidden": True,
            "calls": ["GET /api/star-prompt", 'POST /api/star-prompt {"action":"clicked"}'],
        }


def test_only_primary_and_middle_clicks_on_the_star_link_record_a_click():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    script = r"""
const fs = require('fs');
const handlers = {};
const document = { addEventListener(type, fn) { handlers[type] = fn; } };
const actions = [];
const CP = { starPromptDone: action => actions.push(action) };
new Function('document', 'CP', fs.readFileSync(process.argv[1], 'utf8'))(document, CP);
const fire = (type, button, isLink, onBrowsersPage = false) => {
  const target = {
    dataset: { action: 'starPromptDone', a1: isLink ? 'clicked' : 'dismissed' },
    hasAttribute: () => false,
    closest(selector) {
      if (selector === '[data-action]') return this;
      // The browsers page runs its own actions.
      if (selector === '.cp-browsers') return onBrowsersPage ? this : null;
      if (selector === '#star-note a[data-action="starPromptDone"]') return isLink ? this : null;
      throw Error(selector);
    },
  };
  // Cancelling navigation or stopping propagation fails this harness.
  handlers[type]({ target, button });
};
fire('click', 0, true);
fire('click', 0, true, true);
fire('auxclick', 1, true);
fire('auxclick', 2, true);
fire('auxclick', 0, true);
fire('auxclick', 1, false);
console.log(JSON.stringify(actions));
"""
    result = subprocess.run(
        [node, "-e", script, str(APP_JS.with_name("delegate.js"))],
        capture_output=True,
        text=True,
        check=True,
        timeout=10,
    )
    assert json.loads(result.stdout) == ["clicked", "clicked"]

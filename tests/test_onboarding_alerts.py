"""The optional alerts card on the last onboarding step.

It offers only the channels app/notify.py can send to, reads which ones are
set through the Settings > Notifications API, and makes a private ntfy topic
in the browser. The browser half runs the page's real functions in node.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import notify
from app.i18n import t
from app.main import app
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = ROOT / "app/templates/onboarding.html"
LINE = re.compile(r"^CASHPILOT_NTFY_URL=(https://ntfy\.sh/cashpilotclub-[0-9a-f]{32})$")


@asynccontextmanager
async def _noop_lifespan(a):
    yield


@pytest.fixture
def page():
    app.router.lifespan_context = _noop_lifespan
    with (
        TestClient(app, raise_server_exceptions=False) as c,
        patch("app.main.database.has_any_users", new_callable=AsyncMock, return_value=False),
    ):
        return c.get("/onboarding").text


def test_the_card_sits_on_the_last_step_and_is_optional(page):
    step4 = page.split('id="step-4"', 1)[1]
    card = step4.split('id="onboarding-alerts"', 1)[1].split("</section>", 1)[0]
    assert 'data-action="makeNtfyTopic"' in card
    assert 'href="/settings#set-notifications"' in card
    assert "https://geiserx.github.io/CashPilot/configuration/#notifications" in card
    # The step's own way on still works without touching the card.
    assert 'href="/setup"' in step4.split("</section>", 1)[1]


def test_it_names_only_channels_the_app_can_send_to(monkeypatch):
    monkeypatch.setenv("CASHPILOT_NTFY_URL", "https://ntfy.sh/x")
    monkeypatch.setenv("CASHPILOT_WEBHOOK_URL", "https://example.com/hook")
    monkeypatch.setenv("CASHPILOT_TELEGRAM_BOT_TOKEN", "1:x")
    monkeypatch.setenv("CASHPILOT_TELEGRAM_CHAT_ID", "1")
    supported = notify.configured_targets()
    assert supported == ["ntfy", "webhook", "telegram"]
    lede = t("onboarding.alerts.lede").lower()
    for name in supported:
        assert name in lede
    for invented in ("discord", "slack", "email", "pushover", "gotify"):
        assert invented not in lede


_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[1], 'utf8');
const grab = name => {
  const i = src.indexOf(`function ${name}(`);
  if (i < 0) throw new Error(`${name} is not in onboarding.html`);
  const end = src.indexOf('\n    }\n', i);
  return src.slice(src.lastIndexOf('\n', i) + 1, end + 6);
};
const fns = ['goToStep', 'loadAlertChannels', 'makeNtfyTopic', 'copyNtfyLine'].map(grab).join('\n');
const el = {
  'onboarding-alerts-status': { textContent: 'x' },
  'onboarding-ntfy-env': { textContent: '' },
  'onboarding-ntfy-copy': { textContent: '' },
  'onboarding-ntfy': { hidden: true },
};
const steps = { 'step-2': { classList: { add() {} } }, 'step-4': { classList: { add() {} } } };
const document = {
  getElementById: id => el[id] || steps[id] || null,
  querySelectorAll: () => [],
};
const setTimeout = () => {};
let reply = { ok: true, body: { channels: ['ntfy', 'telegram'] } };
const fetched = [];
const fetch = async (url, opts) => {
  fetched.push([url, opts && opts.credentials]);
  if (reply.throws) throw new Error('offline');
  return { ok: reply.ok, json: async () => reply.body };
};
let clip = null;
let clipFails = false;
const navigator = { clipboard: { writeText: async s => { if (clipFails) throw new Error('denied'); clip = s; } } };
let selected = null;
const window = { getSelection: () => ({ selectAllChildren: n => { selected = n; } }) };
const t = (k, p) => (p ? `${k} ${JSON.stringify(p)}` : k);
const run = new Function('document', 'fetch', 'navigator', 'window', 't', 'crypto', 'setTimeout',
  `${fns}; return { goToStep, loadAlertChannels, makeNtfyTopic, copyNtfyLine };`,
)(document, fetch, navigator, window, t, globalThis.crypto, setTimeout);
(async () => {
  const out = {};
  // The step buttons pass the step as a string, the way data-a1 does.
  run.goToStep('2');
  out.fetchedOnStep2 = fetched.length;
  run.goToStep('4');
  await new Promise(r => setImmediate(r));
  out.set = el['onboarding-alerts-status'].textContent;
  reply = { ok: true, body: { channels: [] } };
  await run.loadAlertChannels();
  out.none = el['onboarding-alerts-status'].textContent;
  el['onboarding-alerts-status'].textContent = '';
  reply = { ok: false, body: {} };
  await run.loadAlertChannels();
  out.refused = el['onboarding-alerts-status'].textContent;
  reply = { throws: true };
  await run.loadAlertChannels();
  out.offline = el['onboarding-alerts-status'].textContent;
  out.fetched = fetched;
  run.makeNtfyTopic();
  out.first = el['onboarding-ntfy-env'].textContent;
  out.shown = !el['onboarding-ntfy'].hidden;
  await run.copyNtfyLine();
  out.copied = { clip, label: el['onboarding-ntfy-copy'].textContent };
  run.makeNtfyTopic();
  out.second = el['onboarding-ntfy-env'].textContent;
  out.labelReset = el['onboarding-ntfy-copy'].textContent;
  clipFails = true;
  await run.copyNtfyLine();
  out.selectedOnFailure = selected === el['onboarding-ntfy-env'];
  console.log(JSON.stringify(out));
})().catch(err => { console.log(JSON.stringify({ error: String(err && err.stack || err) })); });
"""


@pytest.fixture(scope="module")
def browser():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(TEMPLATE)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    data = json.loads(out.stdout)
    assert "error" not in data, data.get("error")
    return data


class TestTheBrowserSide:
    def test_reaching_the_last_step_reads_the_channels(self, browser):
        assert browser["fetchedOnStep2"] == 0
        assert browser["fetched"][0] == ["/api/notifications", "same-origin"]

    def test_it_reads_the_channels_from_the_settings_api(self, browser):
        assert browser["fetched"][0] == ["/api/notifications", "same-origin"]
        assert browser["set"] == 'settings.notify.channels {"list":"ntfy, telegram"}'
        assert browser["none"] == "settings.notify.no_channel"

    def test_an_unreadable_answer_says_nothing(self, browser):
        assert browser["refused"] == ""
        assert browser["offline"] == ""

    def test_the_topic_is_private_and_fresh_each_time(self, browser):
        first, second = LINE.match(browser["first"]), LINE.match(browser["second"])
        assert first and second, (browser["first"], browser["second"])
        assert first.group(1) != second.group(1)
        assert browser["shown"] is True

    def test_copy_takes_the_whole_line_or_selects_it(self, browser):
        assert browser["copied"] == {"clip": browser["first"], "label": "onboarding.alerts.copied"}
        assert browser["labelReset"] == "onboarding.alerts.copy"
        assert browser["selectedOnFailure"] is True

    def test_the_line_it_makes_arms_ntfy_on_the_server(self, browser, monkeypatch):
        """The variable name and URL shape are what app/notify.py reads."""
        name, value = browser["first"].split("=", 1)
        for var in ("CASHPILOT_NTFY_URL", "CASHPILOT_WEBHOOK_URL", "CASHPILOT_TELEGRAM_BOT_TOKEN"):
            monkeypatch.delenv(var, raising=False)
        monkeypatch.setenv(name, value)
        assert notify.configured_targets() == ["ntfy"]

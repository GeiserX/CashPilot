"""A 3.7 install is offered a newer 3.7.x release first, while 4.x is still
mentioned as the next major.

When v4.x is GitHub's Latest release and a 3.7.x maintenance release ships
with ``make_latest=false``, ``/releases/latest`` returns only 4.x. The
releases list already fetched by ``refresh_security()`` holds both tracks, so
a 3.7 install must offer the newer 3.7.x release as its update and mention
4.x as the next major.
"""

from __future__ import annotations

import asyncio
import json
import shutil
import subprocess
from pathlib import Path
from unittest.mock import AsyncMock, patch

import httpx
import pytest

from app import update_check
from tests.i18n_source import NODE_T

APP_JS = Path(__file__).resolve().parent.parent / "app/static/js/app.js"

_BANNER_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  // A newer release is available (CashPilot-w0ss).');
const to = src.indexOf('  // The full ids and links of devices a provider says');
if (from < 0 || to < from) { console.log(JSON.stringify({ error: 'checkForUpdate moved' })); process.exit(0); }
const { state, storage, now } = JSON.parse(process.argv[process.argv.length - 1]);
const store = { ...storage };
const localStorage = {
  getItem: (k) => (k in store ? store[k] : null),
  setItem: (k, v) => { store[k] = String(v); },
};
const classes = new Set();
const els = {
  'update-banner': { hidden: true, classList: { toggle: (c, on) => (on ? classes.add(c) : classes.delete(c)) } },
  'update-banner-text': { textContent: '' },
  'update-banner-link': { href: '#' },
  'update-banner-dismiss': { onclick: null },
};
const env = {
  document: { getElementById: (id) => els[id] || null },
  localStorage,
  Date: { now: () => now },
  t: (k, p) => `${k}|${JSON.stringify(p || {})}`,
  api: async () => state,
};
const run = new Function(...Object.keys(env), `${src.slice(from, to)}; return checkForUpdate;`)(...Object.values(env));
(async () => {
  await run();
  console.log(JSON.stringify({
    shown: !els['update-banner'].hidden,
    text: els['update-banner-text'].textContent,
    link: els['update-banner-link'].href,
    security: classes.has('update-banner-security'),
  }));
})();
"""


@pytest.fixture(autouse=True)
def _clean():
    update_check._reset_for_tests()
    yield
    update_check._reset_for_tests()


def _release(tag: str, body: str = "### Fixes\n\n- maintenance fix\n") -> dict:
    return {
        "tag_name": tag,
        "html_url": f"https://github.com/GeiserX/CashPilot-Club/releases/tag/{tag}",
        "url": "https://api.github.com/repos/GeiserX/CashPilot-Club/releases/1",
        "body": body,
        "draft": False,
        "prerelease": False,
    }


def _reply(url: str, payload) -> httpx.Response:
    return httpx.Response(200, json=payload, request=httpx.Request("GET", url))


def _state_for(latest: str, releases: list[dict], running: str = "3.7.7") -> dict:
    client = AsyncMock()
    client.get.side_effect = [
        _reply(update_check.LATEST_URL, _release(latest)),
        _reply(update_check.RELEASES_URL, releases),
    ]
    client.__aenter__.return_value = client
    with (
        patch.dict("os.environ", {"CASHPILOT_VERSION": running}, clear=False),
        patch("app.update_check.httpx.AsyncClient", return_value=client),
    ):
        asyncio.run(update_check.refresh(force=True))
        asyncio.run(update_check.refresh_security(force=True))
        return update_check.state()


def _run_banner(state: dict, storage: dict | None = None) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    args = {"state": state, "storage": storage or {}, "now": 1_800_000_000_000}
    out = subprocess.run(
        [node, *NODE_T, "-e", _BANNER_HARNESS, str(APP_JS), json.dumps(args)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


class TestMaintenanceSeriesOffer:
    def test_both_3_7_8_and_4_0_5_published_offers_3_7_8_and_mentions_4_0_5(self):
        releases = [_release("v4.0.5"), _release("v3.7.8"), _release("v3.7.7")]
        state = _state_for("v4.0.5", releases, running="3.7.7")
        assert state["known"] is True
        assert state["series_latest"] == "v3.7.8"
        assert state["next_major"] == "v4.0.5"
        assert state["latest"] == "v4.0.5"

        banner = _run_banner(state)
        assert banner["shown"] is True
        assert banner["link"].endswith("/releases/tag/v3.7.8")
        assert '"latest":"v3.7.8"' in banner["text"]
        assert "app.banner.next_major|" in banner["text"]
        assert '"major":"v4.0.5"' in banner["text"]

    def test_only_4_0_5_published_offers_4_0_5_without_repeating_next_major(self):
        releases = [_release("v4.0.5"), _release("v3.7.7")]
        state = _state_for("v4.0.5", releases, running="3.7.7")
        assert state["known"] is True
        assert state["series_latest"] is None
        assert state["next_major"] == "v4.0.5"
        assert state["behind"] is True

        banner = _run_banner(state)
        assert banner["shown"] is True
        assert banner["link"].endswith("/releases/tag/v4.0.5")
        assert '"latest":"v4.0.5"' in banner["text"]
        assert "app.banner.next_major" not in banner["text"]

    def test_none_newer_shows_no_banner(self):
        releases = [_release("v3.7.7"), _release("v3.7.6")]
        state = _state_for("v3.7.7", releases, running="3.7.7")
        assert state["known"] is True
        assert state["series_latest"] is None
        assert state["next_major"] is None
        assert state["behind"] is False

        banner = _run_banner(state)
        assert banner["shown"] is False

    def test_security_fix_on_3_7_8_is_offered_even_when_4_0_5_also_has_security_notes(self):
        sec = "### Security\n\n- fix\n"
        releases = [_release("v4.0.5", sec), _release("v3.7.8", sec), _release("v3.7.7")]
        state = _state_for("v4.0.5", releases, running="3.7.7")
        assert state["security"] is True
        assert state["security_latest"] == "v3.7.8"
        assert state["next_major"] == "v4.0.5"

        banner = _run_banner(state)
        assert banner["shown"] is True
        assert banner["security"] is True
        assert banner["link"].endswith("/releases/tag/v3.7.8")
        assert '"version":"v3.7.8"' in banner["text"]
        assert "app.banner.next_major|" in banner["text"]
        assert '"major":"v4.0.5"' in banner["text"]

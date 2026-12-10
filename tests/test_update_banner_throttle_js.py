"""The update banner shows a plain release at most once a week, a security one at once.

Issue #715: releases came up to seven a day, and a banner for each teaches the
operator to dismiss it unread. After a dismissal the banner stays hidden for a
week whatever plain releases come. A release that fixes a security problem
(the server marks it from a "### Security" section in its notes) shows at once,
until that release itself is dismissed. A version dismissed under the old
per-version rule stays dismissed.

checkForUpdate runs in node against the real app.js, with a fake document,
localStorage and clock.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

APP_JS = Path(__file__).resolve().parent.parent / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  // A newer release is available (CashPilot-w0ss).');
const to = src.indexOf('  // The full ids and links of devices a provider says');
if (from < 0 || to < from) { console.log(JSON.stringify({ error: 'checkForUpdate moved' })); process.exit(0); }
const { state, storage, now, click, noStorage } = JSON.parse(process.argv[process.argv.length - 1]);
const store = { ...storage };
const localStorage = noStorage
  ? { getItem() { throw new Error('denied'); }, setItem() { throw new Error('denied'); } }
  : { getItem: (k) => (k in store ? store[k] : null), setItem: (k, v) => { store[k] = String(v); } };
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
  const shown = !els['update-banner'].hidden;
  if (click && shown) els['update-banner-dismiss'].onclick();
  console.log(JSON.stringify({
    shown,
    text: els['update-banner-text'].textContent,
    link: els['update-banner-link'].href,
    security: classes.has('update-banner-security'),
    store,
  }));
})();
"""

HOUR = 60 * 60 * 1000
DAY = 24 * HOUR
NOW = 1_800_000_000_000


def _state(latest="v3.8.0", current="3.7.0", behind=True, security_latest=None):
    return {
        "enabled": True,
        "known": True,
        "current": current,
        "latest": latest,
        "behind": behind,
        "security": security_latest is not None,
        "security_latest": security_latest,
    }


def _run(state, storage=None, *, now=NOW, click=False, no_storage=False) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    args = {"state": state, "storage": storage or {}, "now": now, "click": click, "noStorage": no_storage}
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps(args)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_never_dismissed_shows_the_banner():
    result = _run(_state())
    assert result["shown"] is True
    assert result["text"].startswith("app.banner.update|")
    assert result["link"].endswith("/releases/tag/v3.8.0")
    assert result["security"] is False


def test_a_newer_plain_release_three_days_after_a_dismissal_stays_hidden():
    storage = {"cp-update-dismissed": "v3.7.5", "cp-update-dismissed-at": str(NOW - 3 * DAY)}
    assert _run(_state(latest="v3.8.0"), storage)["shown"] is False


def test_eight_days_after_a_dismissal_a_newer_release_shows_again():
    storage = {"cp-update-dismissed": "v3.7.5", "cp-update-dismissed-at": str(NOW - 8 * DAY)}
    assert _run(_state(latest="v3.8.0"), storage)["shown"] is True


def test_a_security_release_shows_an_hour_after_a_dismissal():
    storage = {"cp-update-dismissed": "v3.7.5", "cp-update-dismissed-at": str(NOW - HOUR)}
    result = _run(_state(latest="v3.8.0", security_latest="v3.7.6"), storage)
    assert result["shown"] is True
    assert result["text"].startswith("app.banner.update_security|")
    assert '"version":"v3.7.6"' in result["text"]
    assert result["link"].endswith("/releases/tag/v3.7.6"), "the link must open the notes of the security fix"
    assert result["security"] is True


def test_the_security_release_once_dismissed_stays_hidden():
    state = _state(latest="v3.8.0", security_latest="v3.7.6")
    first = _run(state, {"cp-update-dismissed-at": str(NOW - HOUR)}, click=True)
    assert first["shown"] is True
    assert first["store"]["cp-update-dismissed-security"] == "v3.7.6"
    assert first["store"]["cp-update-dismissed-at"] == str(NOW)
    assert _run(state, first["store"], now=NOW + HOUR)["shown"] is False
    # A NEWER security release after that shows at once again.
    newer = _run(_state(latest="v3.8.1", security_latest="v3.8.1"), first["store"], now=NOW + 2 * HOUR)
    assert newer["shown"] is True


def test_dismissing_an_older_security_release_does_not_dismiss_the_newest_plain_one():
    # Monday v3.7.6 fixes a security problem, Tuesday v3.8.0 is plain. The
    # banner named v3.7.6; the user never saw a v3.8.0 banner, so after the
    # week it must show.
    state = _state(latest="v3.8.0", security_latest="v3.7.6")
    first = _run(state, click=True)
    assert _run(state, first["store"], now=NOW + 6 * DAY)["shown"] is False
    later = _run(state, first["store"], now=NOW + 8 * DAY)
    assert later["shown"] is True
    assert later["text"].startswith("app.banner.update|")
    assert later["link"].endswith("/releases/tag/v3.8.0")


def test_a_dismissed_security_release_that_is_the_newest_stays_dismissed():
    state = _state(latest="v3.8.1", security_latest="v3.8.1")
    first = _run(state, click=True)
    assert _run(state, first["store"], now=NOW + 30 * DAY)["shown"] is False


def test_a_security_patch_in_the_running_series_shows_though_not_behind():
    result = _run(_state(latest="v3.7.1", current="3.7.0", behind=False, security_latest="v3.7.1"))
    assert result["shown"] is True
    assert result["security"] is True


def test_a_version_dismissed_under_the_old_rule_stays_dismissed():
    assert _run(_state(latest="v3.8.0"), {"cp-update-dismissed": "v3.8.0"})["shown"] is False


def test_dismissing_starts_the_week():
    first = _run(_state(), click=True)
    assert first["store"] == {"cp-update-dismissed": "v3.8.0", "cp-update-dismissed-at": str(NOW)}
    assert _run(_state(latest="v3.9.0"), first["store"], now=NOW + 6 * DAY)["shown"] is False
    assert _run(_state(latest="v3.9.0"), first["store"], now=NOW + 7 * DAY)["shown"] is True


def test_disabled_storage_shows_the_banner():
    assert _run(_state(), no_storage=True)["shown"] is True


@pytest.mark.parametrize(
    "state",
    [
        _state(behind=False),
        {**_state(security_latest="v3.7.6"), "known": False, "latest": None, "behind": False, "security": False},
        {**_state(current="dev"), "known": False, "behind": False},
    ],
)
def test_nothing_newer_or_unknown_shows_nothing(state):
    assert _run(state)["shown"] is False


# PR #1253 review: a security notice stands on its own, and the two dismissals
# (ordinary release, security release) are kept apart.


def test_a_security_release_shows_when_the_newest_tag_is_unknown():
    # Cold start: /releases/latest was refused, the release list was read.
    state = {**_state(security_latest="v3.7.6"), "known": False, "latest": None, "behind": False}
    result = _run(state)
    assert result["shown"] is True, "a verified security fix was hidden because the newest tag is unknown"
    assert result["link"].endswith("/releases/tag/v3.7.6")
    assert result["security"] is True


def test_a_release_dismissed_before_it_was_known_as_security_stays_dismissed():
    storage = {"cp-update-dismissed": "v3.8.0", "cp-update-dismissed-at": str(NOW - HOUR)}
    assert _run(_state(latest="v3.8.0", security_latest="v3.8.0"), storage)["shown"] is False


def test_dismissing_a_security_notice_keeps_the_ordinary_dismissal():
    # v3.8.0 dismissed while the release list was unreachable; later the list
    # names v3.7.6 as a security fix, and that notice is dismissed too.
    plain = _run(_state(latest="v3.8.0"), click=True)
    assert plain["store"]["cp-update-dismissed"] == "v3.8.0"
    state = _state(latest="v3.8.0", security_latest="v3.7.6")
    sec = _run(state, plain["store"], now=NOW + HOUR, click=True)
    assert sec["shown"] is True
    assert sec["store"]["cp-update-dismissed"] == "v3.8.0", "the security dismissal replaced the ordinary one"
    assert sec["store"]["cp-update-dismissed-security"] == "v3.7.6"
    assert sec["store"]["cp-update-dismissed-at"] == str(NOW + HOUR)
    assert _run(state, sec["store"], now=NOW + 9 * DAY)["shown"] is False, "a dismissed release came back"

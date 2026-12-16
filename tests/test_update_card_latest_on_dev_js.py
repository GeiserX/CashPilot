"""F84: About names the fetched release even when it cannot judge the running build.

A dev build (or any version with no clean release number) gets known=false
from /api/update-info, which is right: nothing can say it is behind or up to
date. But the release check did run and fetched a tag, and About replaced
that tag with "unknown — check disabled, not yet run, or GitHub unreachable",
three causes none of which was true. The Latest release cell now shows any
fetched tag; the up-to-date wording still needs known.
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
const from = src.indexOf('  function renderUpdateCard(');
const to = src.indexOf('\n  }\n', from) + 4;
if (from < 0 || to <= from) { console.log(JSON.stringify({ error: 'block moved' })); process.exit(0); }
const info = JSON.parse(process.argv[process.argv.length - 1]);
const container = { innerHTML: '', querySelector: () => null };
const helpers = {
  document: { getElementById: id => (id === 'update-card-container' ? container : null) },
  escapeHtml: s => String(s).replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;'),
  t: globalThis.t,
};
const fn = new Function(...Object.keys(helpers),
  `let updateCardWorkerOnly = false; let updateCardWorkerId = 1; ${src.slice(from, to)}; return renderUpdateCard;`)(
  ...Object.values(helpers));
fn(info, [{ id: 1, name: 'box-a' }]);
const html = container.innerHTML;
const t = globalThis.t;
console.log(JSON.stringify({
  latest: (html.match(/about-k">[^<]*<\/div><div class="about-v">([^<]*)</g) || [])[1] || null,
  unknownCell: html.includes(t('app.update.latest_unknown')),
  newestNote: html.includes(t('app.update.newest_note')),
  unknownNote: html.includes(t('app.update.unknown_note')),
}));
"""


def _card(info: dict) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps(info)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


_DEV = {"compose_managed": True, "upgrade_mode": "managed", "current": "dev", "known": False, "latest": "v3.7.0"}


def test_a_dev_build_still_sees_the_fetched_release():
    card = _card(_DEV)
    assert "v3.7.0" in card["latest"]
    assert not card["unknownCell"]


def test_a_dev_build_is_not_told_it_runs_the_newest_release():
    card = _card(_DEV)
    assert not card["newestNote"] and card["unknownNote"]


def test_no_fetched_release_is_still_unknown():
    card = _card({**_DEV, "latest": None})
    assert card["unknownCell"]

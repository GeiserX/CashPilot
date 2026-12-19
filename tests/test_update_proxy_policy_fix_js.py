"""The update card renders Unraid proxy-policy fixes with and without fix.promote.

Legacy 3.x Unraid workers emit a three-step fix with ``fix.promote``, while 4.0
Unraid workers emit a single-block repository update without ``fix.promote``.
renderUpdateCard runs in node against the real app.js.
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
const linkFrom = src.indexOf('  function proxyPolicyLink(');
const cardFrom = src.indexOf('  function renderUpdateCard(');
const cardTo = src.indexOf('\n  }\n', cardFrom) + 4;
if (linkFrom < 0 || cardFrom < 0 || cardTo <= cardFrom || linkFrom >= cardFrom) {
  console.log(JSON.stringify({ error: 'block moved' }));
  process.exit(0);
}
const info = JSON.parse(process.argv[process.argv.length - 1]);
const container = { innerHTML: '', querySelector: () => null };
const helpers = {
  document: { getElementById: id => (id === 'update-card-container' ? container : null) },
  escapeHtml: s => String(s)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;'),
  t: globalThis.t,
};
const fn = new Function(...Object.keys(helpers),
  `let updateCardWorkerOnly = false; let updateCardWorkerId = 1; ${src.slice(linkFrom, cardTo)}; return renderUpdateCard;`)(
  ...Object.values(helpers));
fn(info, [{ id: 1, name: 'box-a' }]);
console.log(JSON.stringify({ html: container.innerHTML }));
"""


def _render(info: dict) -> str:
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
    return result["html"]


_BASE = {
    "compose_managed": False,
    "known": True,
    "latest": "4.0.0",
    "current_display": "v4.0.0",
    "client_id": "c1",
}


def test_unraid_legacy_fix_with_promote_renders_all_blocks_and_legacy_copy():
    fix = {
        "kind": "unraid",
        "release": "v3.7.0",
        "command": "curl -fsSL https://example/stage.sh | sh",
        "recreate": "diff -u old.yml new.yml",
        "promote": "mv /tmp/new.yml /boot/config/sockguard.yml && echo <ok>",
        "url": "https://github.com/GeiserX/CashPilot/blob/main/unraid/README.md",
    }
    html = _render({**_BASE, "proxy_policy_fix": fix})
    assert "Run each block separately in the Unraid terminal." in html
    assert "set Repository to the value below" not in html
    assert '<pre class="mono">curl -fsSL https://example/stage.sh | sh</pre>' in html
    assert '<pre class="mono">diff -u old.yml new.yml</pre>' in html
    assert '<pre class="mono">mv /tmp/new.yml /boot/config/sockguard.yml &amp;&amp; echo &lt;ok&gt;</pre>' in html
    assert f'<a href="{fix["url"]}" target="_blank" rel="noopener">{fix["url"]}</a>' in html


def test_unraid_legacy_fix_with_promote_omits_recreate_pre_when_absent():
    fix = {
        "kind": "unraid",
        "release": "v3.7.0",
        "command": "step-one",
        "promote": "step-promote",
        "url": "https://github.com/GeiserX/CashPilot/blob/main/unraid/README.md",
    }
    html = _render({**_BASE, "proxy_policy_fix": fix})
    assert html.count('<pre class="mono">') == 2
    assert '<pre class="mono">step-one</pre>' in html
    assert '<pre class="mono">step-promote</pre>' in html


def test_unraid_baked_image_fix_without_promote_uses_4_0_copy():
    fix = {
        "kind": "unraid",
        "release": "v4.0.0",
        "command": "drumsergio/cashpilot-socket-proxy:4.0.0",
        "url": "https://github.com/GeiserX/CashPilot/blob/main/unraid/README.md",
    }
    html = _render({**_BASE, "proxy_policy_fix": fix})
    assert "set Repository to the value below" in html
    assert "Run each block separately in the Unraid terminal." not in html
    assert html.count('<pre class="mono">') == 1
    assert '<pre class="mono">drumsergio/cashpilot-socket-proxy:4.0.0</pre>' in html

"""Settings, About: "Invite a friend" and the README badge.

Both are buttons the user goes looking for, never a prompt. The invite shares
the plain download page through the browser's share sheet, or copies it where
there is none. The badge is a static snippet. Neither carries a code, a
reward, a tracking parameter or any data from the install, and nothing on the
page loads the badge image.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app/static/js/app.js"
SETTINGS = ROOT / "app/templates/settings.html"


def _share_block() -> str:
    html = SETTINGS.read_text(encoding="utf-8")
    start = html.index('id="share-cashpilotclub"')
    return html[start : html.index("</section>", start)]


def test_the_invite_link_is_the_plain_download_page():
    block = _share_block()
    assert "<pre>https://cashpilot.club/download/</pre>" in block
    source = APP_JS.read_text(encoding="utf-8")
    assert "const INVITE_URL = 'https://cashpilot.club/download/';" in source
    # No query string, fragment or code anywhere in what is shared.
    for url in re.findall(r"https://cashpilot\.club/download[^\s<\"')\]]*", block + source):
        assert "?" not in url and "#" not in url, url


def test_the_badge_is_static_and_never_loaded_here():
    block = _share_block()
    snippets = re.findall(r"<pre>(.*?)</pre>", block, re.S)
    assert len(snippets) == 3
    markdown, html = snippets[1], snippets[2]
    assert markdown == (
        "[![Earning with CashPilot Club](https://img.shields.io/badge/earning%20with-CashPilot%20Club-fb7185)]"
        "(https://cashpilot.club)"
    )
    assert html == (
        '&lt;a href="https://cashpilot.club"&gt;&lt;img alt="Earning with CashPilot Club" '
        'src="https://img.shields.io/badge/earning%20with-CashPilot%20Club-fb7185"&gt;&lt;/a&gt;'
    )
    # Escaped text, never a live <img>: the page must not fetch shields.io.
    assert "<img" not in block and "&lt;img" in html
    assert "{{" not in markdown + html  # no data from the install


def test_the_section_is_buttons_not_a_prompt():
    block = _share_block()
    assert 'data-action="inviteFriend"' in block
    assert "dialog" not in block and "modal" not in block


_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  const INVITE_URL');
const body = src.slice(from, src.indexOf('\n  }\n', src.indexOf('  async function inviteFriend(')) + 4);
const mode = process.argv[process.argv.length - 1];
const calls = [];
const navigator = {};
if (mode !== 'none') {
  navigator.share = async (d) => {
    calls.push(['share', d]);
    if (mode === 'abort') { const e = new Error('closed'); e.name = 'AbortError'; throw e; }
    if (mode === 'deny') { const e = new Error('no'); e.name = 'NotAllowedError'; throw e; }
  };
}
const copyText = async (s) => { calls.push(['copy', s]); };
const inviteFriend = new Function('navigator', 'copyText', 't', `${body}; return inviteFriend;`)(navigator, copyText, globalThis.t);
inviteFriend().then(() => console.log(JSON.stringify(calls)));
"""


def _invite(mode: str) -> list:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), mode],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return json.loads(out.stdout)


def test_it_opens_the_share_sheet_with_the_download_page():
    (call,) = _invite("ok")
    assert call[0] == "share"
    assert call[1]["url"] == "https://cashpilot.club/download/"
    assert call[1]["title"] == "CashPilot Club"
    assert "CashPilot Club" in call[1]["text"]


def test_without_a_share_sheet_it_copies_the_link():
    assert _invite("none") == [["copy", "https://cashpilot.club/download/"]]


def test_closing_the_share_sheet_does_nothing_more():
    assert [c[0] for c in _invite("abort")] == ["share"]


def test_a_refused_share_falls_back_to_copying():
    assert [c[0] for c in _invite("deny")] == ["share", "copy"]

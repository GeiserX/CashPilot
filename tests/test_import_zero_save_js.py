"""F101: Save stays off while no service is ticked.

A bank statement or an empty money4band config, read with the tool picked by
hand, gave a preview with no rows ("These files set up no service
CashPilotClub can bring over.") and an enabled "Save the 0 ticked services".
Pressing it only said to tick one. The button is now off with nothing ticked
and comes back on the first tick.

updateApplyButton runs in node against the real import.js.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

IMPORT_JS = Path(__file__).resolve().parent.parent / "app/static/js/import.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const { ticked, pending } = JSON.parse(process.argv[process.argv.length - 1]);
const from = src.indexOf('  function setStatus(');
const to = src.indexOf('  async function readFiles(');
if (from < 0 || to < from) { console.log(JSON.stringify({ error: 'updateApplyButton moved' })); process.exit(0); }
const button = { disabled: false, textContent: '' };
const document = {
  getElementById: id => (id === 'import-apply' ? button : null),
  querySelectorAll: sel => (sel === '.import-pick:checked' ? Array(ticked).fill({}) : []),
};
const fn = new Function('document', 't', `let applyPending = ${pending}; ${src.slice(from, to)}; return updateApplyButton;`)(document, globalThis.t);
fn();
console.log(JSON.stringify(button));
"""


def _button(ticked: int, pending: bool = False) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(IMPORT_JS), json.dumps({"ticked": ticked, "pending": pending})],
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert out.returncode == 0, out.stderr[-2000:]
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_nothing_ticked_leaves_save_off():
    assert _button(0)["disabled"] is True


def test_a_tick_turns_save_on():
    assert _button(1)["disabled"] is False


def test_a_save_on_its_way_keeps_it_off():
    assert _button(2, pending=True)["disabled"] is True

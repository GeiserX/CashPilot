"""The update card shows the Update button only for a box set to managed.

Each server starts announce-only (CashPilot-t5ja). renderUpdateCard runs in
node against the real app.js, so a change that puts the button back for an
announce or locked box fails here.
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
console.log(JSON.stringify({
  button: html.includes('data-action="runSelfUpdate"'),
  select: html.includes('id="update-mode-select"'),
  managedSelected: /<option value="managed" selected/.test(html),
  locked: html.includes(globalThis.t('app.update.mode_locked')),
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


_BASE = {"compose_managed": True, "known": True, "latest": "3.4.5", "current_display": "v3.4.1", "client_id": "c1"}


def test_an_announce_box_gets_the_switch_and_no_button():
    card = _card({**_BASE, "upgrade_mode": "announce"})
    assert card == {"button": False, "select": True, "managedSelected": False, "locked": False}


def test_a_box_with_no_mode_is_announce():
    assert _card(dict(_BASE))["button"] is False


def test_a_managed_box_gets_the_button():
    card = _card({**_BASE, "upgrade_mode": "managed"})
    assert card == {"button": True, "select": True, "managedSelected": True, "locked": False}


def test_a_locked_box_gets_neither():
    card = _card({**_BASE, "upgrade_mode": "managed", "upgrade_lock": True})
    assert card == {"button": False, "select": False, "managedSelected": False, "locked": True}


def test_a_box_without_a_client_id_has_no_switch():
    card = _card({**_BASE, "client_id": "", "upgrade_mode": "announce"})
    assert card["select"] is False
    assert card["button"] is False


_SAVE_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  async function saveUpdateMode(');
const to = src.indexOf('\n  }\n', from) + 4;
if (from < 0 || to <= from) { console.log(JSON.stringify({ error: 'block moved' })); process.exit(0); }
const [outcome, picked] = process.argv[process.argv.length - 1].split(':');
const otherBoxPicked = picked === '1';
const button = { disabled: false };
const status = { textContent: '' };
const sel = { value: 'managed', disabled: false };
const state = { reads: 0, loads: 0 };
const helpers = {
  document: { getElementById: id => ({ 'update-run': button, 'update-mode-status': status })[id] || null },
  t: globalThis.t,
  api: async () => {
    // The owner picks another box while the save is on its way: that starts a read.
    if (otherBoxPicked) state.reads += 1;
    if (outcome === 'fail') throw new Error('save refused');
  },
  loadUpdateCard: async () => { state.loads += 1; },
  state,
};
const fn = new Function(...Object.keys(helpers), `
  ${src.slice(from, to).replaceAll('_updateCardReads', 'state.reads')}
  return saveUpdateMode;`)(...Object.values(helpers));
fn('c1', sel, 'announce').then(() => console.log(JSON.stringify({
  button: button.disabled, select: sel.disabled, value: sel.value, status: status.textContent, loads: state.loads,
})));
"""


def _save(other_box_picked: bool, outcome: str = "fail") -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _SAVE_HARNESS, str(APP_JS), f"{outcome}:{1 if other_box_picked else 0}"],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_a_failed_save_gives_the_controls_back():
    assert _save(False) == {"button": False, "select": False, "value": "announce", "status": "save refused", "loads": 0}


def test_a_failed_save_after_another_box_was_picked_leaves_its_button_off():
    """The button on screen would update the newly picked box from the old box's card."""
    result = _save(True)
    assert result["button"] is True
    assert result["select"] is True


def test_a_saved_mode_reloads_the_card():
    assert _save(False, "ok")["loads"] == 1


def test_a_save_that_lands_after_another_box_was_picked_does_not_reload_the_card():
    """The newer read renders the box now picked. A reload from here would read that
    box's stored mode while its own save may still be on its way, and switch its
    controls back on mid-save."""
    assert _save(True, "ok")["loads"] == 0

"""A Boxes row keeps the watts and rent that the user typed, and sends a rent only when it changed.

Two ways to lose a rent:

- A tab that loaded before another tab saved a rent still shows the old value.
  A watts-only save from it must not send that stale rent back.
- The Fleet page rebuilds the rows on every refresh. A rent or watts value that
  the user is still typing must survive it.

Clearing the field is a real change, so it still sends "".

The helpers in fleet.html run in node against a stub DOM.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
FLEET = ROOT / "app/templates/fleet.html"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  function powerDrafts(container) {');
const to = src.indexOf('  function renderWorkers(workers) {');
if (from < 0 || to <= from) { console.log(JSON.stringify({ error: 'block moved' })); process.exit(0); }
const { powerDrafts, restorePowerDrafts, rentToSend } = new Function(
  `${src.slice(from, to)}; return { powerDrafts, restorePowerDrafts, rentToSend };`)();
const input = (kind, id, defaultValue, value) => ({ kind, dataset: { clientId: id }, defaultValue, value });
const box = inputs => ({ querySelectorAll: sel => inputs.filter(i => sel === `.power-${i.kind}`) });
const out = {};

// rentToSend
out.stale = rentToSend(input('rent', 'a', '', ''));
out.unchanged = rentToSend(input('rent', 'a', '20', '20'));
out.changed = rentToSend(input('rent', 'a', '20', ' 25 '));
out.cleared = rentToSend(input('rent', 'a', '20', ''));
out.noField = rentToSend(null);

// A refresh keeps the typed values and nothing else
const before = box([
  input('watts', 'a', '30', '45'), input('rent', 'a', '', '12'),
  input('watts', 'b', '10', '10'), input('rent', 'b', '5', '5'),
]);
const drafts = powerDrafts(before);
const after = [
  input('watts', 'a', '30', '30'), input('rent', 'a', '', ''),
  input('watts', 'b', '10', '10'), input('rent', 'b', '7', '7'),
];
restorePowerDrafts(box(after), drafts);
out.after = after.map(i => `${i.kind}|${i.dataset.clientId}=${i.value}`);
console.log(JSON.stringify(out));
"""


@pytest.fixture(scope="module")
def result() -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(FLEET), "{}"],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    data = json.loads(out.stdout)
    assert "error" not in data, data
    return data


def test_a_save_from_a_stale_tab_sends_no_rent(result):
    # A field that loaded empty and was not touched sends nothing, so a rent
    # that another tab saved meanwhile stays.
    assert "stale" not in result
    assert "unchanged" not in result


def test_a_changed_rent_is_sent_trimmed(result):
    assert result["changed"] == "25"


def test_clearing_the_rent_still_sends_an_empty_value(result):
    assert result["cleared"] == ""


def test_a_page_without_the_field_sends_no_rent(result):
    assert "noField" not in result


def test_a_refresh_keeps_what_the_user_is_typing(result):
    # Row a had typed watts and rent, row b had none. Row b takes the new
    # server values and row a keeps the drafts.
    assert result["after"] == ["watts|a=45", "rent|a=12", "watts|b=10", "rent|b=7"]


def test_the_page_uses_the_helpers():
    src = FLEET.read_text(encoding="utf-8")
    render = src[src.index("  function renderWorkers(workers) {") : src.index("  function renderMiners(")]
    assert "const drafts = powerDrafts(container);" in render
    assert "restorePowerDrafts(container, drafts);" in render
    assert "const sentRent = rentToSend(rent);" in src
    assert "if (sentRent !== undefined) rent.defaultValue = sentRent;" in src

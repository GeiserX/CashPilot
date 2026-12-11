"""The Settings supporter controls handle requests that finish out of order."""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]

_HARNESS = r"""
const fs = require('node:fs');
const [file, scenario, action, timing] = process.argv.slice(1);
const src = fs.readFileSync(file, 'utf8');
const from = src.indexOf('  // Settings > About: the optional supporter key.');
const to = src.indexOf('  function selectUpdateWorker(', from);
if (from < 0 || to < 0) throw new Error('Supporter controls not found');

const nodes = {
  'supporter-key': {},
  'supporter-key-input': { value: 'key A' },
  'supporter-mark': { hidden: true, textContent: '' },
  'supporter-key-remove': { hidden: true },
  'supporter-key-status': { textContent: '' },
};
const requests = [];
const api = (url, options) => new Promise((resolve, reject) => {
  if (url !== '/api/supporter-key') throw new Error('Unexpected URL: ' + url);
  requests.push({ options, resolve, reject });
});
const document = { getElementById: id => nodes[id] || null };
const controls = new Function('document', 'api', 't',
  src.slice(from, to) + '\nreturn { loadSupporterKey, saveSupporterKey, removeSupporterKey };'
)(document, api, key => key);
const state = () => ({
  markHidden: nodes['supporter-mark'].hidden,
  removeHidden: nodes['supporter-key-remove'].hidden,
  note: nodes['supporter-key-status'].textContent,
});
const old = { supporter: true, stored: true, name: 'Old supporter' };

async function race() {
  const initial = state();
  const read = controls.loadSupporterKey();
  const saving = action === 'save';
  const write = saving ? controls.saveSupporterKey() : controls.removeSupporterKey();
  let duringWrite = null;
  if (timing === 'during-write') {
    requests[0].resolve(old);
    await read;
    duringWrite = state();
  }
  requests[1].resolve({ supporter: saving, stored: saving });
  await write;
  if (timing === 'late-result') requests[0].resolve(old);
  if (timing === 'late-error') requests[0].reject(new Error('Network error'));
  await read;
  return { initial, duringWrite, final: state() };
}

async function paste() {
  const input = nodes['supporter-key-input'];
  const write = controls.saveSupporterKey();
  if (action === 'edited') input.value = 'key B';
  requests[0].resolve({ supporter: true, stored: true });
  await write;
  return { submitted: requests[0].options.body.key, value: input.value };
}

(scenario === 'race' ? race() : paste())
  .then(out => console.log(JSON.stringify(out)))
  .catch(err => { console.error(err); process.exitCode = 1; });
"""


def _run(scenario: str, action: str, timing: str = "") -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _HARNESS, str(ROOT / "app/static/js/app.js"), scenario, action, timing],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return json.loads(out.stdout)


@pytest.mark.parametrize(("action", "note"), [("save", "saved"), ("remove", "removed")])
@pytest.mark.parametrize("timing", ["during-write", "late-result", "late-error"])
def test_initial_supporter_read_cannot_overwrite_a_mutation(action, note, timing):
    result = _run("race", action, timing)
    if timing == "during-write":
        assert result["duringWrite"] == result["initial"]
    assert result["final"] == {
        "markHidden": action == "remove",
        "removeHidden": action == "remove",
        "note": f"app.supporter.{note}",
    }


@pytest.mark.parametrize(("action", "expected"), [("unchanged", ""), ("edited", "key B")])
def test_save_only_clears_the_value_it_submitted(action, expected):
    assert _run("paste", action) == {"submitted": "key A", "value": expected}

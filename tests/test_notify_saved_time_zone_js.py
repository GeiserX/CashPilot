"""F110: the Notifications save time names its zone.

The quiet-hours schedule says "Times are in UTC." and, after Save, the status
said "Saved at 09:11 PM." in the browser's own zone with no zone named, so the
two times beside each other read as one clock when they were not. The save
time now carries its zone.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

APP_JS = Path(__file__).resolve().parent.parent / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 1], 'utf8');
const i = src.indexOf('  async function saveNotifications(');
if (i < 0) { console.log(JSON.stringify({ error: 'saveNotifications moved' })); process.exit(0); }
const body = src.slice(i, src.indexOf('\n  }\n', i) + 4);
const el = {
  'notify-container': { inert: false },
  'notify-save-status': { textContent: '' },
  'notify-quiet-on': { checked: true },
  'notify-quiet-from': { value: '22:30' },
  'notify-quiet-to': { value: '07:00' },
};
const document = { getElementById: id => el[id] || null, querySelector: () => null };
const env = { document, t: globalThis.t, api: async () => ({}), notifyKindsFromForm: () => ({}), renderNotifications() {} };
const run = new Function(...Object.keys(env),
  `let _notifyGroups = [{ id: 'payouts' }]; let _notifyDays = [0]; ${body}; return saveNotifications;`)(...Object.values(env));
(async () => {
  await run();
  console.log(JSON.stringify({ status: el['notify-save-status'].textContent }));
})();
"""


def test_the_save_time_names_its_zone():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
        env={**os.environ, "TZ": "Europe/Madrid", "LANG": "en_US.UTF-8"},
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    status = result["status"]
    assert status.startswith("Saved at ")
    # Madrid is GMT+1 or GMT+2 (CET/CEST): either way the zone is named.
    assert "GMT+1" in status or "GMT+2" in status or "CET" in status or "CEST" in status, status

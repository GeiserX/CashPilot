"""app/static/js/session.js in node: a tab that could not ask about its session asks again."""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

SESSION_JS = Path(__file__).resolve().parent.parent / "app/static/js/session.js"

DRIVER = """
const [answers, code] = [JSON.parse(process.argv[1]), require('fs').readFileSync(process.argv[2], 'utf8')];
const on = {}; let asked = 0; const went = [];
const listen = (name, f) => { on[name] = f; };
globalThis.window = { CP_BASE: '', addEventListener: listen };
globalThis.document = { querySelector: () => ({ addEventListener() {} }), addEventListener: listen,
  visibilityState: 'visible', documentElement: { style: {} } };
globalThis.localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
globalThis.location = { replace: u => went.push(u), reload() {} };
globalThis.fetch = async () => { const a = answers[asked++]; if (!a) throw new Error('offline'); return { status: a, ok: a < 400 }; };
eval(code);
const settle = () => new Promise(r => setTimeout(r, 5));
(async () => {
  on.storage({ key: 'cp-signing-out:', newValue: null }); await settle();
  for (let i = 0; i < 3; i++) { on.visibilitychange(); await settle(); }
  console.log(JSON.stringify({ asked, went }));
})();
"""


def _run(answers):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", DRIVER, json.dumps(answers), str(SESSION_JS)], capture_output=True, text=True, timeout=30
    )
    assert out.returncode == 0, out.stderr[-2000:]
    return json.loads(out.stdout)


def test_a_failed_check_is_made_again_when_the_tab_is_shown():
    assert _run([None, 401, 200, 200])["went"] == ["/login"]
    assert _run([503, 401, 200, 200])["went"] == ["/login"]


def test_an_answered_check_is_not_repeated():
    assert _run([200, 200, 200, 200]) == {"asked": 1, "went": []}

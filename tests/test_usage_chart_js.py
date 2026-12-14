"""The resource-use charts keep room on the right for a day label near the edge.

The real usageChart runs in node against the real app.js, with a stand-in
Chart that records the config it gets.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent

_HARNESS = r"""
const fs = require('fs');
const src = fs.readFileSync(process.argv[process.argv.length - 1], 'utf8');
const cut = (a, b) => {
  const from = src.indexOf(a); const to = src.indexOf(b, from);
  if (from < 0 || to <= from) throw new Error(`block moved: ${a}`);
  return src.slice(from, to);
};
let seen = null;
global.Chart = class { constructor(_, cfg) { seen = cfg; } };
global.document = { getElementById: () => ({}), documentElement: {} };
global.getComputedStyle = () => ({ getPropertyValue: () => '' });
const code = [
  'const usageState = { step: 3600, days: 7 };',
  'const usageHourTitle = () => "";',
  'const usageTick = () => "";',
  cut('  const usageCrosshair = {', '  function usageSetChart('),
  'return usageChart;',
].join('\n');
new Function(code)()('usage-cpu', [{ label: 'CPU', color: '--series-1' }], (v) => v);
console.log(JSON.stringify({ padding: (seen.options.layout || {}).padding || null, size: seen.options.scales.x.ticks.font.size }));
"""


@pytest.fixture(scope="module")
def run():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, "-e", _HARNESS, str(ROOT / "app/static/js/app.js")],
        capture_output=True,
        text=True,
        timeout=60,
        check=True,
    )
    return json.loads(out.stdout)


def test_chart_leaves_room_for_half_a_tick_label_on_the_right(run):
    # A monospace glyph is about 0.6 em wide; "Dec 1" is the widest label.
    half_label = 5 * 0.6 * run["size"] / 2
    assert run["padding"] is not None
    assert run["padding"]["right"] >= half_label

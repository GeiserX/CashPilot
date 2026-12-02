"""Exercise the dashboard's placement renderer with worker and service payloads."""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

APP_JS = Path(__file__).resolve().parents[1] / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[1], 'utf8');
const holder = {innerHTML: ''};
const document = {getElementById: id => id === 'placement-grid' ? holder : null};
const t = key => ({'app.status.missing': 'Missing', 'app.place.external': 'Runs elsewhere'}[key] || key);
const from = src.indexOf('  function instanceState(');
const to = src.indexOf('  function attentionAlertItems(', from);
const render = new Function('document', 't', 'escapeHtml',
  `${src.slice(from, to)}; return renderPlacement;`)(document, t, String);
render(JSON.parse(process.argv[2]), [{id: 1, name: 'Birch', status: 'online'}]);
console.log(holder.innerHTML);
"""


def _render():
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    services = [
        {
            "name": "Healthy service",
            "container_status": "running",
            "instance_details": [{"worker_id": 1, "status": "running"}],
        },
        {"name": "Unplaced service", "container_status": "unknown"},
        {"name": "External service", "container_status": "external"},
        {"name": "Absent service", "container_status": "missing"},
    ]
    return subprocess.run(
        [node, "-e", _HARNESS, str(APP_JS), json.dumps(services)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    ).stdout


def test_missing_placement_has_a_failed_zero_count():
    missing = _render().split("Absent service", 1)[1].split("</tr>", 1)[0]
    assert '<td class="pg-count pg-count-fail">0/0</td>' in missing


def test_missing_placement_has_a_translated_label_and_keeps_other_rows():
    html = _render()
    missing = html.split("Absent service", 1)[1].split("</tr>", 1)[0]
    assert ">Missing<" in missing
    assert html.index("Absent service") < html.index("Healthy service") < html.index("External service")
    assert 'class="cell cell-ok"' in html and '<td class="pg-count">1/1</td>' in html
    assert 'class="cell cell-none"' in html and '<td class="pg-count">0/0</td>' in html
    assert "Runs elsewhere" in html

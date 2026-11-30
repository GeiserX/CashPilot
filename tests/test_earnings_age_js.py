"""CashPilot-4g8s: a balance says how old it is.

Every balance keeps its last reading, so a collector that stopped left a
week-old balance on the Total card, the service row and the claim modal,
looking exactly like a fresh one. /api/earnings/breakdown already sent
last_updated and nothing read it.

The summary now sends the day of the newest reading, and the dashboard says
"As of <day>" under the Total, a warning once that day is two or more days
back; a stale row and the claim modal say when their balance was read.
"""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import subprocess
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app/static/js/app.js"


def _summary(earnings: list[dict]) -> dict:
    from app.main import api_earnings_summary

    with (
        patch("app.main._require_reader", return_value=None),
        patch(
            "app.main.database.get_earnings_dashboard_summary",
            new_callable=AsyncMock,
            return_value={"total": 0.0, "today": 0.0, "month": 0.0},
        ),
        patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=earnings),
        patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
        patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=[]),
    ):
        return asyncio.run(api_earnings_summary(MagicMock()))


class TestSummaryLatestReading:
    def test_it_is_the_newest_reading_day(self):
        body = _summary(
            [
                {"platform": "a", "balance": 1.0, "currency": "USD", "date": "2026-11-20"},
                {"platform": "b", "balance": 2.0, "currency": "USD", "date": "2026-11-28"},
            ]
        )
        assert body["latest_reading"] == "2026-11-28"

    def test_it_is_none_with_no_readings(self):
        assert _summary([])["latest_reading"] is None


_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const cut = (head) => {
  const from = src.indexOf(head);
  if (from < 0) { console.log(JSON.stringify({ error: `${head} moved` })); process.exit(0); }
  return src.slice(from, src.indexOf('\n  }\n', from) + 4);
};
const { now, cases, card } = JSON.parse(process.argv[process.argv.length - 1]);
const head = src.slice(src.indexOf('  const STALE_READING_DAYS'), src.indexOf('  function readingAge('));
const readingAge = new Function(`${head}${cut('  function readingAge(')}; return readingAge;`)();
const ages = cases.map((d) => readingAge(d, Date.parse(now)));

// The Total card note, through the real loadDashboardStats.
const els = {};
const el = (id) => (els[id] ||= { id, textContent: '', title: '', style: { display: 'none' },
  classList: { set: new Set(), toggle(c, on) { on ? this.set.add(c) : this.set.delete(c); } } });
const env = {
  api: async () => card,
  document: { getElementById: (id) => el(id) },
  formatCurrency: (v) => `$${v}`,
  setTextContent: (id, v) => { el(id).textContent = v; },
  setChangeIndicator: () => {},
  toast: (m) => { throw new Error(m); },
  readingAge: (d) => readingAge(d, Date.parse(now)),
};
const load = new Function(...Object.keys(env), `${cut('  async function loadDashboardStats(')}; return loadDashboardStats;`)(...Object.values(env));
(async () => {
  await load();
  const n = el('total-age-note');
  console.log(JSON.stringify({ ages, note: { text: n.textContent, shown: n.style.display !== 'none', warn: n.classList.set.has('stat-note-warn') } }));
})();
"""


def _run(now: str, cases: list[str | None], card: dict) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps({"now": now, "cases": cases, "card": card})],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
        env={**os.environ, "TZ": "Pacific/Kiritimati"},
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


_NOW = "2026-11-30T00:30:00Z"


def test_the_age_counts_utc_days_and_two_days_is_stale():
    # The browser's own zone (UTC+14 here) must not shift the day count.
    ages = _run(_NOW, ["2026-11-30", "2026-11-29", "2026-11-28", "2026-11-23", "nonsense", None], {})["ages"]
    assert [a and (a["days"], a["stale"]) for a in ages] == [
        (0, False),
        (1, False),
        (2, True),
        (7, True),
        None,
        None,
    ]


def test_a_fresh_total_says_as_of():
    note = _run(_NOW, [], {"has_readings": True, "latest_reading": "2026-11-30"})["note"]
    assert note["shown"] and note["text"].startswith("As of ") and not note["warn"]


def test_an_old_total_warns_with_its_age():
    note = _run(_NOW, [], {"has_readings": True, "latest_reading": "2026-11-23"})["note"]
    assert note == {"text": "Newest reading is 7 days old", "shown": True, "warn": True}


def test_no_readings_shows_no_age():
    note = _run(_NOW, [], {"has_readings": False, "latest_reading": None})["note"]
    assert not note["shown"]


def test_a_stale_row_and_the_claim_modal_read_the_age():
    source = APP_JS.read_text(encoding="utf-8")
    row = source[source.index("  function renderServiceRow(") :]
    row = row[: row.index("\n  }\n")]
    assert "readingAge(bk.last_updated)" in row and row.count("${ageLabel}") == 3
    claim = source[source.index("  async function openClaimModal(") :]
    claim = claim[: claim.index("\n  }\n")]
    assert "readingAge(svc.last_updated)" in claim and "${ageSection}" in claim

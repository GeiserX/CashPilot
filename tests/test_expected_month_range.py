"""The empty dashboard shows what the deployed services could make this month.

Before the first reading the cards showed a dash and "Nothing collected yet".
New bandwidth accounts earn cents a day, so the first real number takes hours
or days, and the user saw nothing in that time. The catalog already holds a
monthly range for most services. Until the first reading arrives, the month
card now shows "Estimate: $low–$high this month", summed over the deployed
services, and says how many deployed services have no range. Real data
replaces it.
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

from app import catalog
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app/static/js/app.js"

_FAKE = {
    "a": {"slug": "a", "earnings": {"monthly_low": 1, "monthly_high": 5, "currency": "USD", "per": "device"}},
    "b": {"slug": "b", "earnings": {"monthly_low": 0.5, "monthly_high": 2.25, "per": "node"}},
    "zero": {"slug": "zero", "earnings": {"monthly_low": 0, "monthly_high": 0, "currency": "ONO"}},
    "eur": {"slug": "eur", "earnings": {"monthly_low": 0, "monthly_high": 2, "currency": "EUR"}},
    "none": {"slug": "none"},
    "upside": {"slug": "upside", "earnings": {"monthly_low": 9, "monthly_high": 3}},
    "text": {"slug": "text", "earnings": {"monthly_low": "1", "monthly_high": "4"}},
    "gone": {"slug": "gone", "status": "dead", "earnings": {"monthly_low": 1, "monthly_high": 8}},
    "inf": {"slug": "inf", "earnings": {"monthly_low": 1, "monthly_high": float("inf"), "currency": "USD"}},
    "nan": {"slug": "nan", "earnings": {"monthly_low": float("nan"), "monthly_high": 4, "currency": "USD"}},
}


@pytest.fixture
def fake_catalog():
    with patch.object(catalog, "get_service", side_effect=lambda s: dict(_FAKE[s]) if s in _FAKE else None):
        yield


class TestExpectedMonthlyRange:
    def test_it_sums_the_usd_ranges(self, fake_catalog):
        assert catalog.expected_monthly_range({"a", "b"}) == {
            "low": 1.5,
            "high": 7.25,
            "services": 2,
            "without_estimate": 0,
        }

    def test_services_without_a_usable_range_are_left_out_and_counted(self, fake_catalog):
        got = catalog.expected_monthly_range({"a", "zero", "eur", "none", "upside", "text", "gone", "custom-thing"})
        assert got == {"low": 1.0, "high": 5.0, "services": 1, "without_estimate": 7}

    def test_a_range_that_is_not_finite_is_left_out_and_counted(self, fake_catalog):
        # YAML reads `.inf` and `.nan` as floats. Summing one would put inf or nan
        # into the summary, which strict JSON cannot encode.
        got = catalog.expected_monthly_range({"a", "inf", "nan"})
        assert got == {"low": 1.0, "high": 5.0, "services": 1, "without_estimate": 2}
        json.dumps(got, allow_nan=False)

    def test_nothing_usable_gives_zero_services(self, fake_catalog):
        assert catalog.expected_monthly_range({"none"}) == {
            "low": 0.0,
            "high": 0.0,
            "services": 0,
            "without_estimate": 1,
        }

    def test_the_real_catalog_has_ranges(self):
        # honeygain carries a USD range in services/bandwidth/honeygain.yml.
        got = catalog.expected_monthly_range({"honeygain"})
        assert got["services"] == 1 and got["high"] > got["low"] >= 0


def _summary(earnings: list[dict], deployments: list[dict], containers: list[dict]) -> dict:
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
        patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
        patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=containers),
        patch("app.main._node_totals", new_callable=AsyncMock, return_value={}),
        patch("app.main.database.get_confirmed_payout_totals", new_callable=AsyncMock, return_value={}),
        patch("app.main.database.count_unpriced_confirmed_payouts", new_callable=AsyncMock, return_value=0),
    ):
        return asyncio.run(api_earnings_summary(MagicMock()))


class TestSummaryExpectedMonth:
    def test_no_readings_sums_deployments_and_worker_containers(self, fake_catalog):
        body = _summary(
            [],
            [{"slug": "a"}],
            [{"slug": "b", "status": "running"}, {"slug": "a", "status": "running"}, {"slug": "none"}],
        )
        assert body["has_readings"] is False
        assert body["expected_month"] == {"low": 1.5, "high": 7.25, "services": 2, "without_estimate": 1}

    def test_it_disappears_once_anything_was_read(self, fake_catalog):
        body = _summary(
            [{"platform": "a", "balance": 0.01, "currency": "USD", "date": "2026-12-01"}],
            [{"slug": "a"}],
            [],
        )
        assert body["expected_month"] is None

    def test_nothing_deployed_gives_no_estimate(self, fake_catalog):
        assert _summary([], [], [])["expected_month"] is None

    def test_a_failed_deployment_read_still_uses_the_workers(self, fake_catalog):
        from app.main import api_earnings_summary

        with (
            patch("app.main._require_reader", return_value=None),
            patch(
                "app.main.database.get_earnings_dashboard_summary",
                new_callable=AsyncMock,
                return_value={"total": 0.0, "today": 0.0, "month": 0.0},
            ),
            patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
            patch("app.main.database.get_config", new_callable=AsyncMock, return_value={}),
            patch("app.main.database.get_deployments", new_callable=AsyncMock, side_effect=RuntimeError("locked")),
            patch(
                "app.main._get_all_worker_containers",
                new_callable=AsyncMock,
                return_value=[{"slug": "a", "status": "running"}],
            ),
        ):
            body = asyncio.run(api_earnings_summary(MagicMock()))
        assert body["expected_month"]["services"] == 1


_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const cut = (head) => {
  const from = src.indexOf(head);
  if (from < 0) { console.log(JSON.stringify({ error: `${head} moved` })); process.exit(0); }
  return src.slice(from, src.indexOf('\n  }\n', from) + 4);
};
const card = JSON.parse(process.argv[process.argv.length - 1]);
const els = {};
const el = (id) => (els[id] ||= { id, textContent: '', title: '', style: { display: 'none' },
  classList: { set: new Set(), toggle(c, on) { on ? this.set.add(c) : this.set.delete(c); } } });
const env = {
  api: async () => card,
  document: { getElementById: (id) => el(id) },
  formatCurrency: (v) => `$${v}`,
  estimateAmount: (v) => `$${Math.round(v)}`,
  setTextContent: (id, v) => { el(id).textContent = v; },
  setChangeIndicator: () => {},
  toast: (m) => { throw new Error(m); },
  readingAge: () => null,
};
const load = new Function(...Object.keys(env), `${cut('  async function loadDashboardStats(')}; return loadDashboardStats;`)(...Object.values(env));
(async () => {
  await load();
  const n = el('month-expected-note');
  console.log(JSON.stringify({ text: n.textContent, tip: n.title, shown: n.style.display !== 'none',
    month: el('month-earnings').textContent }));
})();
"""


def _render(card: dict) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps(card)],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
        env=dict(os.environ),
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def test_the_tooltip_says_one_catalog_unit_not_one_device():
    # sia-hostd's range is per TB, a GPU service's per GPU: "one device each" was wrong.
    import hashlib

    en = json.loads((ROOT / "app/i18n/en.json").read_text(encoding="utf-8"))["app.stats.expected_tip"]
    assert "device each" not in en
    assert "TB" in en
    src = hashlib.sha256(en.encode()).hexdigest()[:12]
    for path in sorted((ROOT / "app/i18n").glob("*.json")):
        if path.name == "en.json":
            continue
        entry = json.loads(path.read_text(encoding="utf-8"))["app.stats.expected_tip"]
        assert entry["source"] == src, f"{path.name} still translates the old tooltip"


def test_the_empty_month_card_shows_the_estimate_and_the_skipped_count():
    got = _render(
        {"has_readings": False, "expected_month": {"low": 1.5, "high": 12, "services": 4, "without_estimate": 3}}
    )
    assert got["shown"]
    assert got["text"] == "Estimate: $2–$12 this month · 3 services have no estimate"
    assert "estimate" in got["tip"]
    # The value itself stays a dash: an estimate is never shown as a reading.
    assert got["month"] == "—"


def test_one_skipped_service_is_singular():
    got = _render(
        {"has_readings": False, "expected_month": {"low": 0, "high": 5, "services": 1, "without_estimate": 1}}
    )
    assert got["text"] == "Estimate: $0–$5 this month · 1 service has no estimate"


def test_no_range_at_all_still_says_so():
    got = _render(
        {"has_readings": False, "expected_month": {"low": 0, "high": 0, "services": 0, "without_estimate": 2}}
    )
    assert got["text"] == "2 services have no estimate"


def test_real_data_hides_the_estimate():
    got = _render(
        {
            "has_readings": True,
            "month": 3,
            "expected_month": {"low": 1, "high": 9, "services": 2, "without_estimate": 0},
        }
    )
    assert not got["shown"] and got["text"] == ""


def test_nothing_deployed_shows_nothing():
    assert not _render({"has_readings": False, "expected_month": None})["shown"]

"""F77: changing the currency redraws the header total on every page.

Both currency pickers stored the new currency, but only the Dashboard redrew
its figures. On Settings (and any page but the Dashboard) the header total
stayed in the old unit until a reload. Each change handler now asks for the
header total again off the Dashboard; on the Dashboard loadDashboardStats
already redraws it.
"""

from __future__ import annotations

import json
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const { fn, select, page } = JSON.parse(process.argv[process.argv.length - 1]);
const from = src.indexOf(`  async function ${fn}(`);
if (from < 0) { console.log(JSON.stringify({ error: `${fn} moved` })); process.exit(0); }
const body = src.slice(from, src.indexOf('\n  }\n', from) + 4);
const calls = [];
const handlers = {};
const mkSelect = (id) => ({ id, value: 'USD', innerHTML: '', appendChild() {}, addEventListener(ev, h) { handlers[id] = h; } });
const els = { 'settings-currency': mkSelect('settings-currency'), 'topbar-currency': mkSelect('topbar-currency') };
const env = {
  document: { getElementById: (id) => els[id] || null, body: { dataset: { page } }, createElement: () => ({}) },
  localStorage: { setItem() {} },
  loadExchangeRates: async () => {},
  partitionFiatCodes: () => [['USD', 'EUR'], []],
  escapeHtml: String,
  toast() {},
  renderStaleRateNotice() {},
  loadTopbarEarnings: () => calls.push('loadTopbarEarnings'),
  loadDashboardStats: () => calls.push('loadDashboardStats'),
  loadServicesTable() {}, loadUsagePanel() {}, refreshPayoutQueueCurrency() {}, filterCatalog() {},
};
const rates = { fiat: { USD: 1, EUR: 0.9 } };
const init = new Function(...Object.keys(env), 'rates', `let _displayCurrency = 'USD'; const _exchangeRates = rates; ${body}; return ${fn};`)(...Object.values(env), rates);
(async () => {
  await init();
  els[select].value = 'EUR';
  handlers[select]();
  console.log(JSON.stringify({ calls }));
})();
"""


def _calls(fn: str, select: str, page: str) -> list[str]:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps({"fn": fn, "select": select, "page": page})],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result["calls"]


def test_the_settings_picker_redraws_the_header_total():
    assert "loadTopbarEarnings" in _calls("populateCurrencyDropdown", "settings-currency", "settings")


@pytest.mark.parametrize("page", ["settings", "fleet", "payouts", "catalog"])
def test_the_header_picker_redraws_the_total_off_the_dashboard(page):
    assert "loadTopbarEarnings" in _calls("initTopbarCurrency", "topbar-currency", page)


def test_the_dashboard_redraws_it_through_its_own_stats():
    assert _calls("initTopbarCurrency", "topbar-currency", "dashboard") == ["loadDashboardStats"]

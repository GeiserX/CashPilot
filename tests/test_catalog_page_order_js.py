"""The Catalog page leads each group with the services that pay the project.

#435 gave the catalog a `priority` (1 first) so every list opens with the
services whose referral programme pays the project best. A later redesign of the
Catalog page sorted both groups by name again, so Anyone Protocol and Bitping,
which pay nothing, sat above Honeygain. The page has to keep the same order as
the API, the setup wizard, the README and Desktop: priority first, then the
rest by category and name, as Desktop sorts them.

filterCatalog runs in node against a stub DOM, with the real catalog as input.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
from pathlib import Path

import pytest

from app import catalog
from app.constants import UNDEPLOYABLE_STATUSES
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const from = src.indexOf('  function filterCatalog() {');
const to = src.indexOf('  function renderCatalogCard(svc) {');
if (from < 0 || to <= from) { console.log(JSON.stringify({ error: 'block moved' })); process.exit(0); }
const { services, category } = JSON.parse(process.argv[process.argv.length - 1]);
const grid = { innerHTML: '' };
const document = {
  querySelector: sel => (sel === '.filter-tab.active' ? { dataset: { category } } : null),
  getElementById: id => (id === 'catalog-grid' ? grid : id === 'catalog-search' ? { value: '' } : null),
};
const renderCatalogCard = svc => `<tr data-slug="${svc.slug}"></tr>`;
const filterCatalog = new Function('document', 'catalogServices', 'renderCatalogCard',
  `${src.slice(from, to)}; return filterCatalog;`)(document, services, renderCatalogCard);
filterCatalog();
console.log(JSON.stringify({ html: grid.innerHTML }));
"""


def _groups(services: list[dict], category: str = "all") -> dict[str, list[str]]:
    """Run filterCatalog and return the slugs of each group, in page order."""
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(APP_JS), json.dumps({"services": services, "category": category})],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    groups = {}
    for body in re.findall(r'<tbody class="cat-group">(.*?)</tbody>', result["html"], re.S):
        label = re.search(r'scope="colgroup">([^<]+?) <span', body).group(1)
        groups[label] = re.findall(r'data-slug="([^"]+)"', body)
    return groups


def _page_services() -> list[dict]:
    """The services the Catalog page gets: /api/services/available hides these statuses."""
    return [
        {"slug": s["slug"], "name": s["name"], "category": s["category"], "priority": s.get("priority")}
        for s in catalog.get_services()
        if s.get("status") not in UNDEPLOYABLE_STATUSES
    ]


def _expected(services: list[dict]) -> list[str]:
    return [s["slug"] for s in sorted(services, key=catalog.catalog_order_key)]


class TestTheRealCatalog:
    def test_the_first_bandwidth_row_is_the_first_priority(self):
        assert _groups(_page_services(), "bandwidth")["Not running"][0] == "bytelixir"

    def test_every_tab_lists_by_priority_then_category_then_name(self):
        services = _page_services()
        for category in ["all", *sorted({s["category"] for s in services})]:
            shown = [s for s in services if category == "all" or s["category"] == category]
            assert _groups(services, category)["Not running"] == _expected(shown), category


class TestBothGroups:
    ROWS = [
        {"slug": "alpha", "name": "alpha", "category": "bandwidth"},
        {"slug": "zeta", "name": "Zeta", "category": "bandwidth", "priority": 2},
        {"slug": "beta", "name": "Beta", "category": "bandwidth"},
        {"slug": "mu", "name": "Mu", "category": "bandwidth", "priority": 1},
        {"slug": "omega", "name": "Omega", "category": "bandwidth", "priority": 3},
    ]

    def test_running_and_not_running_each_lead_with_priority(self):
        rows = [dict(r, deployed=r["slug"] in {"alpha", "zeta", "mu"}) for r in self.ROWS]
        groups = _groups(rows)
        assert groups["Running in your fleet"] == ["mu", "zeta", "alpha"]
        assert groups["Not running"] == ["omega", "beta"]

    def test_an_installed_service_that_does_not_run_is_not_listed_as_running(self):
        """`running` is absent when no box can say, and the service then stays where `deployed` puts it."""
        rows = [
            {"slug": "up", "name": "Up", "category": "bandwidth", "deployed": True, "running": True},
            {"slug": "stopped", "name": "Stopped", "category": "bandwidth", "deployed": True, "running": False},
            {"slug": "unseen", "name": "Unseen", "category": "bandwidth", "deployed": True},
            {"slug": "absent", "name": "Absent", "category": "bandwidth", "deployed": False},
        ]
        groups = _groups(rows)
        assert groups["Running in your fleet"] == ["unseen", "up"]
        assert groups["Not running"] == ["absent", "stopped"]

    def test_entries_without_a_priority_follow_by_name_whatever_the_case(self):
        assert _groups(self.ROWS)["Not running"] == ["mu", "zeta", "omega", "alpha", "beta"]

    def test_accented_names_match_onboarding_and_keep_equal_keys_in_input_order(self):
        rows = [
            {"slug": "zeta", "name": "Zeta", "category": "bandwidth", "priority": 2},
            {"slug": "accented", "name": "Éclair", "category": "bandwidth", "priority": 2},
            {"slug": "plain", "name": "eclair", "category": "bandwidth", "priority": 2},
        ]
        for services in (rows, rows[::-1]):
            expected = [r["slug"] for r in services if r["slug"] != "zeta"] + ["zeta"]
            assert _expected(services) == expected
            assert _groups(services)["Not running"] == expected

    def test_names_that_differ_only_in_case_keep_the_catalog_order(self):
        upper = {"slug": "upper", "name": "Alpha", "category": "bandwidth"}
        lower = {"slug": "lower", "name": "alpha", "category": "bandwidth"}
        assert _groups([upper, lower])["Not running"] == ["upper", "lower"]
        assert _groups([lower, upper])["Not running"] == ["lower", "upper"]

    def test_the_all_tab_groups_entries_without_a_priority_by_category(self):
        rows = [
            {"slug": "aaa-miner", "name": "Aaa", "category": "mining"},
            {"slug": "zzz-proxy", "name": "Zzz", "category": "bandwidth"},
            {"slug": "top", "name": "Top", "category": "mining", "priority": 1},
        ]
        assert _groups(rows)["Not running"] == ["top", "zzz-proxy", "aaa-miner"]

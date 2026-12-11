"""The UI never shows the catalog's monthly earnings estimate.

What a service pays changes too often for a fixed "$low-$high / month" to stay
true, so the catalog page, the service detail and the server-rendered detail
page do not show one. The catalog YAML and its schema keep the
``earnings.monthly_low``, ``monthly_high`` and ``per`` fields for now, and the
loader still reads them. Only the browser scripts and the templates are
checked here. What the user's own nodes report (balances, history, machine
economics) is not this estimate and is not affected.
"""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# monthly_low / monthly_high in any form, and the estimate's unit, earnings.per
# (also earnings?.per and earnings['per']).
ESTIMATE = re.compile(
    r"""monthly_(?:low|high)"""
    r"""|earnings\??\.per\b"""
    r"""|earnings\[\s*['"]per['"]\s*\]"""
)


def _ui_sources() -> list[Path]:
    files = sorted((ROOT / "app/static/js").glob("*.js"))
    files += sorted((ROOT / "app/templates").rglob("*"))
    return [p for p in files if p.is_file()]


def test_no_ui_source_reads_the_catalog_earnings_estimate():
    found = []
    for path in _ui_sources():
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if ESTIMATE.search(line):
                found.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()[:120]}")
    assert not found, (
        "the UI reads the catalog's earnings estimate again; it goes stale, so it must not be shown:\n"
        + "\n".join(found)
    )


def test_the_guard_sees_every_form_of_the_estimate():
    for line in (
        "svc.earnings.monthly_low",
        "{{ service.earnings.monthly_high }}",
        "per: svc.earnings.per || 'month'",
        "svc.earnings?.per",
        "service.earnings['per']",
    ):
        assert ESTIMATE.search(line), line
    for line in ("perNode", "earnings.period", "earnings per day", "svc.earnings.notes"):
        assert not ESTIMATE.search(line), line

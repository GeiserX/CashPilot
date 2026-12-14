"""Every surface, every referral provider, both states: the links the web app draws.

A provider with a referral link (referral.code and referral.signup_url) is in
one of two states that never mix, decided once on the server
(app/main.py _services_in_use):

* not in use: the only link to the provider is its referral signup, exactly;
* in use: no referral signup, and every link to the provider is an account
  link from its catalog entry that passes scripts/referral_text_lint.py.

This test asks the real API for each state (the service list, a service's
detail, the deployed rows, the payout dialog's breakdown and the bell), runs
the real app/static/js/app.js render functions on the answers in node
(tests/render_matrix_harness.cjs), and checks the links in the HTML they
draw. A new render site is covered without a change here. It also walks one
provider through not in use -> in use -> removed -> not in use, with a bell
alert cached from while it was in use, and checks the exact links at each step.

Every citation link must carry a class citationLink() can draw, and none of
those may be a primary button.

The mutation controls at the end break app.js in the ways earlier reviews
found, and each must turn this red.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import tempfile
from contextlib import contextmanager
from html.parser import HTMLParser
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import catalog
from scripts import referral_text_lint as lint
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
APP_JS = ROOT / "app/static/js/app.js"
HARNESS = ROOT / "tests/render_matrix_harness.cjs"
RULES = lint.load_rules(ROOT / "services")
PRIMARY = {"primary", "btn-primary", "cta"}


def referral_services() -> list[dict]:
    return [s for s in catalog.get_services() if lint.provider_of(s, RULES)]


def account_urls(svc: dict) -> set[str]:
    """The catalog's account links of a service, as the bell and dialogs carry them."""
    out = {
        (svc.get("cashout") or {}).get("dashboard_url"),
        (svc.get("daily_reward") or {}).get("url"),
        svc.get("support_url"),
        device_url(svc),
    }
    out |= {o.get("url") for o in svc.get("obligations") or []}
    return {u for u in out if u}


def device_url(svc: dict) -> str:
    return re.sub(r"\$\{\w+\}", "X", (svc.get("device_link") or {}).get("url") or "")


# ---------------------------------------------------------------------------
# The API in one state.
# ---------------------------------------------------------------------------
def filled_accounts() -> dict[str, str]:
    """Every catalog account_fields key saved, as Settings stores it (<slug>_<name>)."""
    return {
        f"{svc['slug']}_{name}": "saved"
        for svc in catalog.get_services()
        for name in (svc.get("referral") or {}).get("account_fields") or []
    }


@contextmanager
def state(
    used: set[str],
    balances: dict[str, float] | None = None,
    alerts: list[dict] | None = None,
    account: dict[str, str] | None = None,
):
    """The app with ``used`` deployed and running, the given balances and cached bell alerts.

    ``account`` is what Settings holds for the catalog's account_fields; by default
    every one is saved, so a deployed node is on its account.
    """
    from app import main

    saved = filled_accounts() if account is None else account
    real_config = main.database.get_config

    async def get_config(key=None):
        if key is None:
            return {**(await real_config() or {}), **saved}
        return saved[key] if key in saved else await real_config(key)

    deployments = [{"slug": slug, "worker_id": 1} for slug in sorted(used)]
    containers = [
        {"slug": slug, "status": "running", "_node": "local", "_worker_id": 1, "name": f"cashpilot-{slug}"}
        for slug in sorted(used)
    ]
    balances = balances or {}
    summary = [{"platform": p, "balance": b, "currency": "USD", "date": "2026-12-14"} for p, b in balances.items()]
    per_service = [{**row, "prev_balance": row["balance"], "largest_balance": row["balance"]} for row in summary]
    with (
        patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}),
        patch("app.main._signed_in_owner", return_value=True),
        patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=deployments),
        patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=containers),
        patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=summary),
        patch("app.main.database.get_earnings_per_service", new_callable=AsyncMock, return_value=per_service),
        patch("app.main._reminder_bell", new_callable=AsyncMock, return_value=[]),
        patch.object(main, "_collector_alerts", alerts or []),
        patch("app.main.database.get_config", side_effect=get_config),
    ):
        yield TestClient(main.app)


def get(client, path):
    response = client.get(path)
    assert response.status_code == 200, (path, response.text[:500])
    return response.json()


def bell_alerts(services: list[dict]) -> list[dict]:
    """A disabled-account alert and an unlinked-device alert per provider, as a collection leaves them."""
    alerts = []
    for svc in services:
        alerts.append(
            {
                "kind": "account_disabled",
                "platform": svc["slug"],
                "error": "disabled",
                "name": svc["name"],
                "support_url": svc.get("support_url") or "",
            }
        )
        if device_url(svc):
            alerts.append(
                {
                    "kind": "collector",
                    "platform": svc["slug"],
                    "error": "unlinked device",
                    "devices": [{"id": "dev-1", "masked": "dev-…", "url": device_url(svc)}],
                    "device_steps": "Add it.",
                }
            )
    return alerts


def api_answers(client, slugs: list[str]) -> dict:
    available = {s["slug"]: s for s in get(client, "/api/services/available")}
    return {
        "available": available,
        "detail": {slug: get(client, f"/api/services/{slug}") for slug in slugs},
        "rows": {r["slug"]: r for r in get(client, "/api/services/deployed")},
        "breakdown": get(client, "/api/earnings/breakdown"),
        "alerts": get(client, "/api/collector-alerts"),
    }


# ---------------------------------------------------------------------------
# Rendering.
# ---------------------------------------------------------------------------
def cases_for(answers: dict, slugs: list[str]) -> list[dict]:
    cases = []
    for slug in slugs:
        if slug in answers["available"]:
            svc = answers["available"][slug]
            cases.append({"name": f"{slug}|setup", "call": "renderServiceSetupForm", "args": [svc, []]})
            cases.append({"name": f"{slug}|catalog", "call": "renderCatalogCard", "args": [svc]})
        detail = answers["detail"][slug]
        cases.append({"name": f"{slug}|detail", "call": "renderServiceDetail", "args": [detail, []]})
        cases.append({"name": f"{slug}|reward", "call": "loadDailyRewardCard", "args": [detail]})
        cases.append({"name": f"{slug}|payout", "call": "openClaimModal", "args": [slug]})
        if slug in answers["rows"]:
            cases.append({"name": f"{slug}|row", "call": "renderServiceRow", "args": [answers["rows"][slug], {}]})
    # A disabled account hides the same provider's other alerts in the bell
    # (collectorAttention), and the two never come from one collection. So
    # the bell is drawn once with each.
    alerts = answers["alerts"]
    for name, keep in (
        ("bell", lambda a: a["kind"] != "account_disabled"),
        ("bell-disabled", lambda a: a["kind"] == "account_disabled"),
    ):
        payload = {**alerts, "alerts": [a for a in alerts["alerts"] if keep(a)]}
        cases.append(
            {"name": f"*|{name}", "call": "loadCollectorAlerts", "args": [], "api": {"/api/collector-alerts": payload}}
        )
    return cases


def render(answers: dict, slugs: list[str], app_js: Path = APP_JS) -> dict[str, str]:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    api = {
        "/api/earnings/breakdown": answers["breakdown"],
        "/api/collector-alerts": answers["alerts"],
        "/api/claims": {"items": []},
    }
    cases = cases_for(answers, slugs)
    with tempfile.TemporaryDirectory() as tmp:
        path, result = Path(tmp, "cases.json"), Path(tmp, "out.json")
        path.write_text(json.dumps({"api": api, "cases": cases}), encoding="utf-8")
        out = subprocess.run(
            [node, *NODE_T, str(HARNESS), str(app_js), str(path), str(result)],
            capture_output=True,
            text=True,
            timeout=300,
        )
        assert result.exists(), out.stderr[-3000:]
        data = json.loads(result.read_text(encoding="utf-8"))
    assert "error" not in data, data.get("error")
    broken = {name: r["error"] for name, r in data.items() if "error" in r}
    assert not broken, json.dumps(broken, indent=1)[:4000]
    return {name: r["html"] for name, r in data.items()}


class _Links(HTMLParser):
    def __init__(self, html: str) -> None:
        super().__init__(convert_charrefs=True)
        self.links: list[dict[str, str]] = []
        self.feed(html)

    def handle_starttag(self, tag, attrs):
        names = {k: v or "" for k, v in attrs}
        url = names.get("href") or names.get("data-url")
        if url:
            self.links.append({**names, "url": url})


def links(html: str) -> list[dict[str, str]]:
    return _Links(html).links


def citation_classes(app_js: Path = APP_JS) -> set[str]:
    """Every class set citationLink() can draw, read from the helper itself."""
    src = Path(app_js).read_text(encoding="utf-8")
    start = src.index("  function citationLink(")
    body = src[start : src.index("\n  }\n", start)]
    return {frozenset(text.split()) for text in re.findall(r"'([a-z][a-z -]*)'", body)}


def provider_links(svc: dict, html: str) -> list[dict[str, str]]:
    """Links in ``html`` to the provider's own hosts that are not citations."""
    domains = lint.provider_of(svc, RULES).domains | {
        lint.domain(u.host) for u in map(lint.canonical_url, account_urls(svc)) if u
    }
    found = []
    for link in links(html):
        if "data-citation" in link:
            continue
        url = lint.canonical_url(link["url"])
        if url and lint.domain(url.host) in domains:
            found.append(link)
    return found


def check(rendered: dict[str, str], used: set[str], app_js: Path = APP_JS) -> list[str]:
    """Every violation of the two states in the rendered HTML."""
    allowed = citation_classes(app_js)
    problems = []
    for svc in referral_services():
        slug = svc["slug"]
        provider = lint.provider_of(svc, RULES)
        signup = svc["referral"]["signup_url"]
        for name, html in rendered.items():
            owner, _, surface = name.partition("|")
            if owner not in (slug, "*"):
                continue
            mine = [link for link in provider_links(svc, html) if owner == slug or slug in html]
            if owner == "*":
                mine = [link for link in mine if lint.canonical_url(link["url"])]
            urls = [link["url"] for link in mine]
            if slug in used:
                for link in mine:
                    url = link["url"]
                    if url == signup:
                        problems.append(f"{name}: in use, but shows the referral signup {url}")
                    elif url not in account_urls(svc):
                        problems.append(f"{name}: in use, {url} is not one of {slug}'s account links")
                    else:
                        problems += lint.check_account_link(f"{name} {url}", url, provider)
            else:
                stray = sorted({u for u in urls if u != signup})
                if stray:
                    problems.append(f"{name}: not in use, links beside the referral signup: {stray}")
                if surface in ("setup", "detail") and signup not in urls:
                    problems.append(f"{name}: not in use, the referral signup is missing")
                if surface in ("setup", "detail") and signup in urls and "referral-note" not in html:
                    problems.append(f"{name}: the referral signup is drawn without the referral note")
                problems += [
                    f"{name}: the signup link has no data-signup, so a deploy cannot take it away"
                    for link in mine
                    if link["url"] == signup and link.get("data-signup") != slug
                ]
    for name, html in rendered.items():
        for link in links(html):
            if "data-citation" not in link:
                continue
            classes = frozenset(link.get("class", "").split())
            if classes not in allowed or classes & PRIMARY:
                problems.append(f"{name}: a citation drawn with class {sorted(classes)}")
    return problems


# ---------------------------------------------------------------------------
# The matrix.
# ---------------------------------------------------------------------------
@pytest.fixture(scope="module")
def providers():
    found = [s["slug"] for s in referral_services()]
    assert len(found) >= 30, found
    return found


@pytest.fixture(scope="module")
def matrix(providers):
    out = {}
    services = [catalog.get_service(slug) for slug in providers]
    for used in (False, True):
        in_use = set(providers) if used else set()
        balances = {slug: 0.0 for slug in providers}
        with state(in_use, balances, bell_alerts(services)) as client:
            answers = api_answers(client, providers)
        out[used] = (answers, render(answers, providers))
    return out


def test_the_api_decides_once(matrix, providers):
    for used, (answers, _) in matrix.items():
        flags = {answers["detail"][slug]["in_use"] for slug in providers}
        flags |= {answers["available"][slug]["in_use"] for slug in providers if slug in answers["available"]}
        assert flags == {used}


def test_not_in_use_shows_only_the_referral_signup(matrix):
    _, rendered = matrix[False]
    assert len(rendered) > 100
    problems = check(rendered, set())
    assert not problems, "\n".join(problems)


def test_in_use_shows_only_account_links(matrix, providers):
    _, rendered = matrix[True]
    assert any(name.endswith("|row") for name in rendered), "no deployed rows were drawn"
    problems = check(rendered, set(providers))
    assert not problems, "\n".join(problems)


def test_the_matrix_sees_account_links_once_in_use(matrix):
    """A positive control: the in-use HTML does hold account links, so the check above can fail."""
    _, rendered = matrix[True]
    hg = catalog.get_service("honeygain")
    assert "https://dashboard.honeygain.com/" in {link["url"] for link in links(rendered["honeygain|reward"])}
    assert any(link["url"] == hg["cashout"]["dashboard_url"] for link in links(rendered["honeygain|row"]))


# ---------------------------------------------------------------------------
# One provider through every state, with a bell alert cached from its use.
# ---------------------------------------------------------------------------
def walk(slug: str, app_js: Path = APP_JS, steps: list | None = None) -> list[dict[str, set[str]]]:
    svc = catalog.get_service(slug)
    alerts = bell_alerts([svc])
    steps = steps or [
        (set(), {}, None),  # not in use
        ({slug}, {slug: 0.0}, None),  # deployed
        (set(), {slug: 0.0}, None),  # removed: a zero balance and the cached alert stay
        (set(), {}, None),  # not in use
    ]
    seen = []
    for used, balances, account in steps:
        with state(used, balances, alerts, account) as client:
            answers = api_answers(client, [slug])
        rendered = render(answers, [slug], app_js)
        seen.append(
            {name.split("|")[1]: {link["url"] for link in provider_links(svc, html)} for name, html in rendered.items()}
        )
    return seen


def expected_walk(slug: str) -> list[dict[str, set[str]]]:
    svc = catalog.get_service(slug)
    signup = svc["referral"]["signup_url"]
    off = {
        "setup": {signup},
        "catalog": set(),
        "detail": {signup},
        "reward": set(),
        "payout": set(),
        "bell": set(),
        "bell-disabled": set(),
    }
    if not svc.get("docker", {}).get("image"):
        off["catalog"] = {signup}
    dashboard = (svc.get("cashout") or {}).get("dashboard_url")
    on = {
        "setup": set(),
        "catalog": set(),
        "detail": set(),
        "reward": {svc["daily_reward"]["url"]} if (svc.get("daily_reward") or {}).get("url") else set(),
        # An auto-settling payout always links its rewards page (openClaimModal).
        "payout": {dashboard} if dashboard and svc["cashout"].get("method") == "auto" else set(),
        "row": {dashboard} if dashboard else set(),
        "bell": {device_url(svc)} - {""},
        "bell-disabled": {svc.get("support_url")} - {None, ""},
    }
    return [off, on, off, off]


@pytest.mark.parametrize("slug", ["honeygain", "earnapp", "proxybase-xyz"])
def test_a_provider_moves_through_every_state(slug):
    assert walk(slug) == expected_walk(slug)


# A node that runs before it is on an account (catalog referral.account_fields):
# deployed with the account empty it keeps the referral signup, and only once the
# account sign-in is saved does it show account links.
NODE_STEPS = [
    (set(), {}, {}),  # not in use
    ({"mysterium"}, {}, {}),  # deployed, the account empty
    ({"mysterium"}, {"mysterium": 0.0}, None),  # the account saved
    (set(), {"mysterium": 0.0}, None),  # removed
    (set(), {}, {}),  # not in use
]


def expected_node_walk() -> list[dict[str, set[str]]]:
    off, on, _, _ = expected_walk("mysterium")
    return [off, {**off, "row": set()}, on, off, off]


def test_a_node_keeps_its_signup_until_its_account_is_saved():
    assert catalog.get_service("mysterium")["referral"]["account_fields"] == ["email", "password"]
    assert walk("mysterium", steps=NODE_STEPS) == expected_node_walk()


def test_the_node_step_goes_red_when_a_deploy_alone_counts_as_in_use():
    """Negative control: with the account condition off, the empty-account step changes."""
    with patch("app.main._off_account", new_callable=AsyncMock, return_value=set()):
        seen = walk("mysterium", steps=NODE_STEPS)
    assert seen[1] != expected_node_walk()[1]
    assert seen[1]["setup"] == set(), "deployed alone, the signup went"


def test_every_account_field_is_a_required_collector_credential():
    """A misspelt name could never be saved, and its card would keep the signup for ever."""
    from app.collectors import _COLLECTOR_ARGS

    marked = {
        s["slug"]: s["referral"]["account_fields"] for s in referral_services() if s["referral"].get("account_fields")
    }
    assert marked, "no service names account_fields"
    for slug, names in marked.items():
        assert set(names) <= set(_COLLECTOR_ARGS.get(slug, [])), (slug, names)


# ---------------------------------------------------------------------------
# Mutation controls: each break of app.js must turn the matrix red.
# ---------------------------------------------------------------------------
MUTATIONS = {
    # Account links rendered past accountLink() as a single-quoted attribute.
    "single-quoted account link": (
        "    if (signupUrl) html += `",
        "    html += `<a href='${svc.cashout && svc.cashout.dashboard_url}' class=\"btn\">Dashboard</a>`;\n"
        "    if (signupUrl) html += `",
    ),
    # A const alias of an account field, then an interpolated href.
    "aliased dashboard link": (
        "    if (signupUrl) html += `",
        "    const url = svc.cashout && svc.cashout.dashboard_url;\n"
        '    html += `<a href="${url}">Open</a>`;\n'
        "    if (signupUrl) html += `",
    ),
    # The signup button kept once the service is in use.
    "signup kept in use": (
        "    if (hasReferral(svc)) return svc.in_use ? '' : svc.referral.signup_url;",
        "    if (hasReferral(svc)) return svc.referral.signup_url;",
    ),
    # Account links shown before use (the pre-use reward link).
    "account link before use": (
        "    return hasReferral(svc) && !svc.in_use ? '' : String(url || '');",
        "    return String(url || '');",
    ),
    # The row falls back to the website for a referral provider with no dashboard.
    "website fallback": (
        "|| (hasReferral(svc) ? '' : svc.website || '');",
        "|| svc.website || '';",
    ),
    # The signup drawn without the note that says it is a referral link.
    "signup without its note": (
        "    if (!signupLink(svc) || !ref.code || !ref.signup_url) return '';",
        "    return '';",
    ),
    # A citation drawn as a primary button.
    "primary citation": (
        "|| 'citation-link';",
        "|| 'btn btn-primary';",
    ),
}


@pytest.mark.parametrize("mutation", sorted(MUTATIONS))
def test_each_mutation_turns_the_matrix_red(tmp_path, mutation):
    old, new = MUTATIONS[mutation]
    src = APP_JS.read_text(encoding="utf-8")
    assert src.count(old) == 1, f"the mutation for {mutation!r} no longer applies"
    broken = tmp_path / "app.js"
    broken.write_text(src.replace(old, new), encoding="utf-8")
    slugs = ["honeygain", "proxybase-xyz", "wipter", "earnapp"]
    problems = []
    for used in (set(), set(slugs)):
        with state(used, {slug: 0.0 for slug in slugs}, bell_alerts([catalog.get_service(s) for s in slugs])) as c:
            answers = api_answers(c, slugs)
        problems += check(render(answers, slugs, broken), used, broken)
    # The primary citation also changes what the helper can draw; read the real one.
    if mutation == "primary citation":
        problems += [p for p in check(render(answers, slugs, broken), set(slugs)) if "citation" in p]
    assert problems, f"{mutation}: the matrix stayed green"

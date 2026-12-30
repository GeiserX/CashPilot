"""Every surface, every referral provider, every state: the links the web app draws.

A provider with a referral link (referral.code and referral.signup_url) is in
one of three states that never mix, decided on the server from one snapshot
per read (app/main.py _eligibility):

* not in use: the only link to the provider is its referral signup, exactly,
  and no account address shows, as a link or as text;
* in use: no referral signup, as a link or as text, and every link to the
  provider is an account link from its catalog entry that passes
  scripts/referral_text_lint.py;
* unknown (an input could not be read): neither.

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

import asyncio
import contextlib
import html as htmllib
import json
import re
import shutil
import subprocess
import tempfile
from contextlib import contextmanager
from html.parser import HTMLParser
from pathlib import Path
from unittest.mock import AsyncMock, patch
from urllib.parse import urlsplit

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
    *,
    removed: set[str] | None = None,
    worker_only: set[str] | None = None,
    missing: set[str] | None = None,
    failing: set[str] | None = None,
    reminders: bool = False,
):
    """The app with ``used`` deployed and running, the given balances and cached bell alerts.

    ``account`` is what Settings holds for the catalog's account_fields; by default
    every one is saved, so a deployed node is on its account. ``removed``: the
    slugs removed from the whole fleet (database.removed_slugs). ``worker_only``:
    containers a box reports with no deployment row. ``missing``: rows a box
    lists as ``missing``. ``failing``: the inputs whose read raises, of
    "deployments", "containers", "balances", "removals" and "config".
    ``reminders``: the bell's reminders are worked out for real, not left empty.
    """
    from app import main

    saved = filled_accounts() if account is None else account
    real_config = main.database.get_config

    async def get_config(key=None):
        if key is None:
            return {**(await real_config() or {}), **saved}
        return saved[key] if key in saved else await real_config(key)

    failing = failing or set()

    def failed(name, value):
        if name in failing:
            return AsyncMock(side_effect=RuntimeError(f"{name} unreadable"))
        return AsyncMock(return_value=value)

    async def config_failed(key=None):
        raise RuntimeError("config unreadable")

    deployments = [{"slug": slug, "worker_id": 1} for slug in sorted(used)]
    containers = [
        {"slug": slug, "status": "running", "_node": "local", "_worker_id": 1, "name": f"cashpilot-{slug}"}
        for slug in sorted(used | (worker_only or set()))
    ] + [
        {"slug": slug, "status": "missing", "_node": "local", "_worker_id": 1, "name": f"cashpilot-{slug}"}
        for slug in sorted(missing or set())
    ]
    workers = [
        {
            "id": 1,
            "name": "local",
            "status": "online",
            "system_info": json.dumps({"docker_available": True, "containers_listed": True}),
            "containers": json.dumps(containers),
        }
    ]
    balances = balances or {}
    summary = [{"platform": p, "balance": b, "currency": "USD", "date": "2026-12-14"} for p, b in balances.items()]
    per_service = [{**row, "prev_balance": row["balance"], "largest_balance": row["balance"]} for row in summary]
    with (
        patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}),
        patch("app.main._signed_in_owner", return_value=True),
        patch("app.main.database.get_deployments", failed("deployments", deployments)),
        patch("app.main.database.list_workers", failed("containers", workers)),
        patch("app.main._get_all_worker_containers", failed("containers", containers)),
        patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_earnings_summary", failed("balances", summary)),
        patch("app.main.database.removed_slugs", failed("removals", set(removed or ()))),
        patch("app.main.database.get_earnings_per_service", new_callable=AsyncMock, return_value=per_service),
        contextlib.nullcontext()
        if reminders
        else patch("app.main._reminder_bell", new_callable=AsyncMock, return_value=[]),
        patch.object(main, "_collector_alerts", alerts or []),
        patch("app.main.database.get_config", side_effect=config_failed if "config" in failing else get_config),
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
        assert out.returncode == 0, f"node exited {out.returncode}: {out.stderr[-3000:]}"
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


def mentions(html: str, url: str) -> bool:
    """Whether ``url`` is anywhere in ``html``: a link, an attribute, or text a person reads."""
    if not url:
        return False
    text = htmllib.unescape(html)
    bare = re.sub(r"^https?://", "", url).rstrip("/")
    # The address itself, not the start of a longer one (a signup on the same host).
    return re.search(rf"(?<![\w.-]){re.escape(bare)}/?(?![\w/?#&=%.-])", text) is not None


def check(
    rendered: dict[str, str], used: set[str], app_js: Path = APP_JS, unknown: set[str] | None = None
) -> list[str]:
    """Every violation of the three states in the rendered HTML."""
    allowed = citation_classes(app_js)
    unknown = unknown or set()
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
            if owner == slug and slug in used and mentions(html, signup):
                problems.append(f"{name}: in use, but the referral signup {signup} is on the page")
            if owner == slug and slug not in used:
                problems += [
                    f"{name}: not in use, but its account address {url} is on the page"
                    for url in sorted(account_urls(svc) - {signup})
                    if mentions(html, url)
                ]
            if slug in unknown:
                if mine or (owner == slug and mentions(html, signup)):
                    problems.append(f"{name}: unknown, but links the provider: {urls or [signup]}")
                continue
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
    for used in (False, True, None):
        in_use = set(providers) if used else set()
        # Unknown: every provider holds a balance and the removals cannot be
        # read, so none is known to be in use or out of it. (Each other input
        # failing is checked on the snapshot itself, tests/test_in_use_snapshot.py.)
        balances = {slug: 1.0 if used is None else 0.0 for slug in providers}
        failing = {"removals"} if used is None else set()
        with state(in_use, balances, bell_alerts(services), failing=failing) as client:
            answers = api_answers(client, providers)
        out[used] = (answers, render(answers, providers))
    return out


def test_the_api_decides_once(matrix, providers):
    for used, (answers, _) in matrix.items():
        flags = {answers["detail"][slug]["in_use"] for slug in providers}
        flags |= {answers["available"][slug]["in_use"] for slug in providers if slug in answers["available"]}
        assert flags == {used}


def test_unknown_shows_no_provider_link(matrix, providers):
    """A read that fails is unknown: no signup and no account link anywhere."""
    _, rendered = matrix[None]
    problems = check(rendered, set(), unknown=set(providers))
    assert not problems, "\n".join(problems)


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
    reward_urls = [urlsplit(link["url"]) for link in links(rendered["honeygain|reward"])]
    assert any((u.scheme, u.hostname, u.path) == ("https", "dashboard.honeygain.com", "/") for u in reward_urls)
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
    with patch("app.main._off_account", new_callable=AsyncMock, return_value=(set(), set())):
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
        "    if (hasReferral(svc)) return svc.in_use === false ? webLink(svc.referral.signup_url) : '';",
        "    if (hasReferral(svc)) return svc.referral.signup_url;",
    ),
    # Account links shown before use (the pre-use reward link).
    "account link before use": (
        "    return hasReferral(svc) && svc.in_use !== true ? '' : webLink(url);",
        "    return String(url || '');",
    ),
    # The row falls back to the website for a referral provider with no dashboard.
    "website fallback": (
        "    return accountLink(svc, svc && svc.cashout && svc.cashout.dashboard_url);",
        "    return accountLink(svc, svc && svc.cashout && svc.cashout.dashboard_url) || svc.website || '';",
    ),
    # The signup drawn without the note that says it is a referral link.
    "signup without its note": (
        "    if (!signupLink(svc) || !ref.code || !ref.signup_url) return '';",
        "    return '';",
    ),
    # The signup URL as plain text in an in-use card (no href to find): the
    # visible text check must see it.
    "visible signup text in use": (
        "    const nameTitle = t('app.row.open_dashboard');",
        "    const nameTitle = t('app.row.open_dashboard') + (svc.referral ? ' ' + svc.referral.signup_url : '');",
    ),
    "visible signup text in a card body": (
        "    const name = escapeHtml(svc.name);\n    const nameLink",
        "    const name = escapeHtml(svc.name) + (svc.referral ? ' ' + escapeHtml(svc.referral.signup_url) : '');\n"
        "    const nameLink",
    ),
    # Unknown read as not in use: the signup shows when nothing is known.
    "unknown shows the signup": (
        "    if (hasReferral(svc)) return svc.in_use === false ? webLink(svc.referral.signup_url) : '';",
        "    if (hasReferral(svc)) return svc.in_use !== true ? svc.referral.signup_url : '';",
    ),
    # Unknown read as in use: the account links show when nothing is known.
    "unknown shows the account links": (
        "    return hasReferral(svc) && svc.in_use !== true ? '' : webLink(url);",
        "    return hasReferral(svc) && svc.in_use === false ? '' : webLink(url);",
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
    alerts = bell_alerts([catalog.get_service(s) for s in slugs])
    for used, unknown in ((set(), set()), (set(slugs), set()), (set(), set(slugs))):
        balances = {slug: 1.0 if unknown else 0.0 for slug in slugs}
        with state(used, balances, alerts, failing={"removals"} if unknown else set()) as c:
            answers = api_answers(c, slugs)
        problems += check(render(answers, slugs, broken), used, broken, unknown=unknown)
    # The primary citation also changes what the helper can draw; read the real one.
    if mutation == "primary citation":
        problems += [p for p in check(render(answers, slugs, broken), set(slugs)) if "citation" in p]
    assert problems, f"{mutation}: the matrix stayed green"


# ---------------------------------------------------------------------------
# Live page: one page through a change, keeping what it drew before.
#
# A browser does not reload after a deploy, a save, a removal, a new balance
# or a box that starts reporting a container: what the page drew before stays
# until something redraws it. Each case draws the page in the old state, makes
# the change, runs what app.js runs after it (the deploy answer, or the
# refresh every other change and the hourly read run), and checks the whole
# page, links and visible text, against the new state.
# ---------------------------------------------------------------------------
TODAY = "2026-12-14T12:00:00+00:00"


def page_answers(client) -> dict:
    return {
        "/api/services/available": get(client, "/api/services/available"),
        "/api/services/deployed": get(client, "/api/services/deployed"),
        "/api/earnings/breakdown": get(client, "/api/earnings/breakdown"),
        "/api/collector-alerts": get(client, "/api/collector-alerts"),
        "/api/obligations": get(client, "/api/obligations"),
        "/api/claims": get(client, "/api/claims"),
        "/api/workers": [],
    }


@contextmanager
def live_state(*args, **kwargs):
    from datetime import datetime

    from app import main

    now = datetime.fromisoformat(TODAY)
    with (
        state(*args, **kwargs) as client,
        patch.object(main, "_obligations_now", AsyncMock(return_value=now)),
        patch.object(main, "_credential_report", AsyncMock(return_value=[])),
        patch.object(main.database, "get_balance_history", AsyncMock(return_value=[])),
        patch.object(main.database, "get_payouts", AsyncMock(return_value=[])),
    ):
        yield client


def answers_in(*args, **kwargs) -> dict:
    with live_state(*args, **kwargs) as client:
        return page_answers(client)


def drawn_off(slug: str, before: dict) -> list[dict]:
    """The setup form and the detail page drawn while the service was not in use."""
    svc = next(s for s in before["/api/services/available"] if s["slug"] == slug)
    return [
        {"call": "renderServiceSetupForm", "args": [svc, []], "into": "setup", "api": before},
        {"call": "renderServiceDetail", "args": [svc, []], "into": "detail", "api": before},
    ]


def drawn_panels(before: dict) -> list[dict]:
    """The dashboard panels drawn in the old state: the table, the bell, Money waiting, the rewards.

    Each by its own loader, so a break of the refresh cannot also skip drawing them.
    """
    return [
        {"call": call, "args": [], "api": before}
        for call in ("loadServicesTable", "loadCollectorAlerts", "loadMoneyWaiting", "loadDailyRewards")
    ]


def live(steps: list[dict], app_js: Path = APP_JS) -> str:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    with tempfile.TemporaryDirectory() as tmp:
        path, result = Path(tmp, "cases.json"), Path(tmp, "out.json")
        path.write_text(json.dumps({"api": {}, "cases": [{"name": "page", "steps": steps}]}), encoding="utf-8")
        out = subprocess.run(
            [node, *NODE_T, str(HARNESS), str(app_js), str(path), str(result)],
            capture_output=True,
            text=True,
            timeout=300,
        )
        assert out.returncode == 0, f"node exited {out.returncode}: {out.stderr[-3000:]}"
        assert result.exists(), out.stderr[-3000:]
        data = json.loads(result.read_text(encoding="utf-8"))
    assert "error" not in data, data.get("error")
    assert "error" not in data["page"], data["page"]["error"][:3000]
    return data["page"]["html"]


def page_problems(slug: str, html: str, in_use: bool | None) -> list[str]:
    svc = catalog.get_service(slug)
    signup = svc["referral"]["signup_url"]
    accounts = sorted(account_urls(svc) - {signup})
    shown = [u for u in accounts if mentions(html, u)]
    if in_use is True:
        return [f"in use, but the page still shows the signup {signup}"] if mentions(html, signup) else []
    problems = [f"not in use, but the page still shows {u}" for u in shown]
    if in_use is None and mentions(html, signup):
        problems.append(f"unknown, but the page shows the signup {signup}")
    return problems


def deploy_answer(slug: str, **after) -> dict:
    """What POST /api/deploy answers about links, from the real server code (_stamp_in_use)."""
    from app import main

    svc = catalog.get_service(slug)
    link = {"id": "dev-1", "url": device_url(svc), "steps": "Add it.", "registered": False}
    response = {"status": "deployed", "device_link": link} if device_url(svc) else {"status": "deployed"}
    with live_state(**after):
        asyncio.run(main._stamp_in_use(response, slug))
    return response


def deploy_steps(slug: str) -> list[dict]:
    before = answers_in(set())
    after = answers_in({slug})
    res = deploy_answer(slug, used={slug})
    links = [res["device_link"]] if "device_link" in res else []
    return [
        *drawn_off(slug, before),
        {"call": "_applyDeployAnswer", "args": [slug, 1, res.get("in_use"), links], "api": after},
    ]


def save_steps() -> list[dict]:
    """MystNodes deployed off its account; then its sign-in is saved."""
    before = answers_in({"mysterium"}, account={})
    after = answers_in({"mysterium"})
    return [*drawn_off("mysterium", before), {"call": "refreshAccountLinks", "args": [], "api": after}]


def balance_steps(slug: str) -> list[dict]:
    before = answers_in(set())
    after = answers_in(set(), {slug: 5.0})
    return [*drawn_off(slug, before), {"call": "refreshAccountLinks", "args": [], "api": after}]


def worker_only_steps(slug: str) -> list[dict]:
    before = answers_in(set())
    after = answers_in(set(), worker_only={slug})
    return [*drawn_off(slug, before), {"call": "refreshAccountLinks", "args": [], "api": after}]


def remove_steps(slug: str, stale: bool = False) -> list[dict]:
    """In use with a balance and a reminder; then removed from the whole fleet, the balance left."""
    alerts = bell_alerts([catalog.get_service(slug)])
    before = answers_in({slug}, {slug: 50.0}, alerts, reminders=True)
    after = answers_in(set(), {slug: 50.0}, alerts, removed={slug}, reminders=True)
    if not stale:
        return [*drawn_panels(before), {"call": "refreshAccountLinks", "args": [], "api": after}]
    # A read sent before the removal lands after the one sent after it.
    late = {path: {"__delay": 80, "__body": body} for path, body in before.items()}
    return [
        *drawn_panels(before),
        {
            "together": [
                {"call": "refreshAccountLinks", "args": [], "api": late},
                {"call": "refreshAccountLinks", "args": [], "api": after},
            ]
        },
    ]


LIVE = {
    "deploy": (lambda: deploy_steps("earnapp"), "earnapp", True),
    "save": (save_steps, "mysterium", True),
    "balance": (lambda: balance_steps("honeygain"), "honeygain", True),
    "worker-only": (lambda: worker_only_steps("honeygain"), "honeygain", True),
    "remove": (lambda: remove_steps("grass"), "grass", False),
    "remove, an older read landing last": (lambda: remove_steps("grass", stale=True), "grass", False),
    "remove, a daily reward": (lambda: remove_steps("honeygain"), "honeygain", False),
}


@pytest.mark.parametrize("change", sorted(LIVE))
def test_a_live_page_follows_each_change(change):
    steps, slug, in_use = LIVE[change]
    problems = page_problems(slug, live(steps()), in_use)
    assert not problems, f"{change}: " + "; ".join(problems)


def test_the_live_pages_hold_what_they_test():
    """Positive controls: the old state's page holds the links the change must take away."""
    grass = catalog.get_service("grass")
    alerts = bell_alerts([grass])
    before = answers_in({"grass"}, {"grass": 50.0}, alerts, reminders=True)
    reminders = [a for a in before["/api/collector-alerts"]["alerts"] if a.get("kind") == "reminder"]
    assert any(r["url"] == "https://app.grass.io/dashboard" for r in reminders), "no populated reminder"
    assert any(i.get("url") for i in before["/api/obligations"]["items"]), "Money waiting holds no link"
    html = live(drawn_panels(before))
    assert mentions(html, grass["cashout"]["dashboard_url"])
    after = answers_in(set(), {"grass": 50.0}, alerts, removed={"grass"}, reminders=True)
    assert any(a.get("kind") == "reminder" for a in after["/api/collector-alerts"]["alerts"]), (
        "a removed service keeps its reminder text"
    )
    off = live(drawn_off("honeygain", answers_in(set())))
    assert mentions(off, catalog.get_service("honeygain")["referral"]["signup_url"])
    res = deploy_answer("earnapp", used={"earnapp"})
    assert res["in_use"] is True and res["device_link"]["url"]


# Each change has a break of app.js that leaves the old links on the page:
# {label: (change, old, new)}.
REFRESH = "    return Promise.all([loadServicesTable(), loadCollectorAlerts(), loadMoneyWaiting(), loadDailyRewards(), dropUsedSignups(), reopens ? null : refreshOpenServiceDetail()]);"
STALE = "remove, an older read landing last"
LIVE_MUTATIONS = {
    "deploy keeps the signup": ("deploy", "    if (ok > 0) dropSignupLinks(slug, inUse);\n", ""),
    "save leaves the signups on screen": ("save", "loadDailyRewards(), dropUsedSignups(),", "loadDailyRewards(),"),
    "a balance leaves the signups on screen": (
        "balance",
        "loadDailyRewards(), dropUsedSignups(),",
        "loadDailyRewards(),",
    ),
    "a box's own container leaves the signups on screen": (
        "worker-only",
        "loadDailyRewards(), dropUsedSignups(),",
        "loadDailyRewards(),",
    ),
    "remove skips the bell": ("remove", REFRESH, REFRESH.replace(" loadCollectorAlerts(),", "")),
    "remove skips Money waiting": ("remove", REFRESH, REFRESH.replace(" loadMoneyWaiting(),", "")),
    "remove skips the daily rewards": ("remove, a daily reward", REFRESH, REFRESH.replace(" loadDailyRewards(),", "")),
    "remove skips the table": ("remove", REFRESH, REFRESH.replace("loadServicesTable(), ", "")),
    "an older table read draws last": (STALE, "      if (!_isLatest('services', read)) return;\n", ""),
    "an older Money waiting read draws last": (
        STALE,
        "    if (!_isLatest('money', read)) return;\n    const items",
        "    const items",
    ),
}


@pytest.mark.parametrize("label", sorted(LIVE_MUTATIONS))
def test_each_live_change_goes_red_when_its_refresh_breaks(tmp_path, label):
    change, old, new = LIVE_MUTATIONS[label]
    src = APP_JS.read_text(encoding="utf-8")
    assert src.count(old) == 1, f"the mutation {label!r} no longer applies"
    broken = tmp_path / "app.js"
    broken.write_text(src.replace(old, new), encoding="utf-8")
    steps, slug, in_use = LIVE[change]
    assert page_problems(slug, live(steps(), broken), in_use), f"{label}: the page stayed green"


# ---------------------------------------------------------------------------
# Spots the matrix does not draw: a deployed service that is not (or not
# surely) in use, and a referral code shown as a Copy button, not a link.
# ---------------------------------------------------------------------------
def draw(cases: list[dict], app_js: Path = APP_JS) -> dict[str, str]:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    with tempfile.TemporaryDirectory() as tmp:
        path, result = Path(tmp, "cases.json"), Path(tmp, "out.json")
        path.write_text(json.dumps({"api": {}, "cases": cases}), encoding="utf-8")
        out = subprocess.run(
            [node, *NODE_T, str(HARNESS), str(app_js), str(path), str(result)],
            capture_output=True,
            text=True,
            timeout=120,
        )
        assert out.returncode == 0, f"node exited {out.returncode}: {out.stderr[-3000:]}"
        assert result.exists(), out.stderr[-3000:]
        data = json.loads(result.read_text(encoding="utf-8"))
    broken = {name: r["error"] for name, r in data.items() if "error" in r}
    assert not broken, broken
    return {name: r["html"] for name, r in data.items()}


def _code_entry_service() -> dict:
    found = [
        s for s in referral_services() if s["referral"].get("code_entry") and not (s.get("docker") or {}).get("image")
    ]
    assert found, "no manual-only provider has referral.code_entry"
    return found[0]


@pytest.mark.parametrize("used", [False, True, None])
def test_the_catalog_row_shows_the_typed_code_only_with_its_signup(used):
    svc = _code_entry_service()
    code = svc["referral"]["code_entry"]
    entry = {**svc, "deployed": False, "in_use": used}
    html = draw([{"name": "card", "call": "renderCatalogCard", "args": [entry]}])["card"]
    if used is False:
        assert code in html
        # A deploy takes the code away with the signup it belongs to.
        assert re.search(rf'class="cat-act-code" data-signup="{re.escape(svc["slug"])}"', html), html
    else:
        assert code not in html, f"in_use={used}: the referral code shows: {html}"


def _support_service() -> dict:
    found = [s for s in referral_services() if (s.get("support_url") or "").startswith("https://")]
    assert found, "no referral provider has a support_url"
    return found[0]


@pytest.mark.parametrize("used", [False, True, None])
def test_the_disabled_account_contact_shows_only_in_use(used):
    """The bell's Contact link reads the deployed entry: its in_use gates it, not the alert."""
    svc = _support_service()
    entry = {**svc, "in_use": used, "unmanaged": True}
    html = draw([{"name": "item", "call": "accountDisabledItem", "args": [entry]}])["item"]
    assert (svc["support_url"] in html) is (used is True), f"in_use={used}: {html}"


@pytest.mark.parametrize(
    "in_use",
    [
        pytest.param(lambda m, slug: m.Eligibility(in_use=frozenset({slug})), id="in-use"),
        pytest.param(lambda m, slug: m.Eligibility(), id="not-in-use"),
        pytest.param(lambda m, slug: m.Eligibility(all_unknown=True), id="unknown"),
    ],
)
def test_the_service_api_sends_support_url_only_in_use(in_use):
    from app import main

    svc = _support_service()
    snapshot = in_use(main, svc["slug"])
    entry = {"slug": svc["slug"]}
    main._apply_service_meta(entry, svc, snapshot)
    expected = svc["support_url"] if snapshot.state(svc["slug"]) is True else ""
    assert entry["support_url"] == expected


@pytest.mark.parametrize("action", ["submitRestore", "redeployOnWorker", "redeployWithImage"])
def test_each_action_that_can_put_a_service_in_use_redraws_the_links(action):
    """A restore (started or waiting for the fence) and a redeploy each redraw every panel."""
    src = APP_JS.read_text(encoding="utf-8")
    start = src.index(f"  async function {action}(")
    body = src[start : src.index("\n  }\n", start)]
    assert "refreshAccountLinks(" in body, f"{action} leaves the panels on the old in-use state"


def test_a_restore_waiting_for_the_fence_redraws_the_links_too():
    """The restore saves the deployment even when the copy has not started, so the redraw is not gated on started."""
    src = APP_JS.read_text(encoding="utf-8")
    start = src.index("  async function submitRestore(")
    body = src[start : src.index("\n  }\n", start)]
    calls = [line.strip() for line in body.splitlines() if "refreshAccountLinks()" in line]
    assert calls == ["refreshAccountLinks();"], calls


def test_nonreferral_signup_link_survives_deploy_and_refresh():
    """Bitping has signup_url without a referral code: deploy and dropUsedSignups must keep its link."""
    bitping = {**catalog.get_service("bitping"), "deployed": False, "in_use": False}
    bitping_used = {**bitping, "deployed": True, "in_use": True}
    signup_url = bitping["referral"]["signup_url"]
    assert signup_url and not bitping["referral"].get("code")
    html = draw(
        [
            {
                "name": "bitping",
                "steps": [
                    {"call": "renderServiceSetupForm", "args": [bitping, []], "into": "setup"},
                    {"call": "renderServiceDetail", "args": [bitping, []], "into": "detail"},
                    {
                        "call": "_applyDeployAnswer",
                        "args": ["bitping", 1, True, []],
                        "api": {"/api/services/available": [bitping_used]},
                    },
                    {"call": "dropUsedSignups", "args": [], "api": {"/api/services/available": [bitping_used]}},
                ],
            }
        ]
    )["bitping"]
    assert html.count(f'href="{signup_url}"') == 2, f"Bitping link was pruned after deploy/refresh: {html}"


def test_shared_account_catalog_cache_updates_before_filter_rerender():
    """Deploying kryptex-xmr updates cached catalogServices so filterCatalog does not recreate kryptex-conflux's signup."""
    xmr_off = {**catalog.get_service("kryptex-xmr"), "deployed": False, "in_use": False}
    cfx_off = {**catalog.get_service("kryptex-conflux"), "deployed": False, "in_use": False}
    xmr_on = {**xmr_off, "deployed": True, "in_use": True}
    cfx_on = {**cfx_off, "deployed": False, "in_use": True}
    signup_url = cfx_off["referral"]["signup_url"]
    initial_api = {
        "/api/services/available": [xmr_off, cfx_off],
        "/api/workers": [],
        "/api/custom-services": [],
    }
    drawn = draw(
        [
            {
                "name": "before",
                "steps": [{"call": "loadCatalog", "args": [], "api": initial_api}],
            },
            {
                "name": "after",
                "steps": [
                    {"call": "loadCatalog", "args": [], "api": initial_api},
                    {
                        "call": "dropUsedSignups",
                        "args": [],
                        "api": {"/api/services/available": [xmr_on, cfx_on]},
                    },
                    {"call": "filterCatalog", "args": []},
                ],
            },
        ]
    )
    assert signup_url in drawn["before"], f"Kryptex signup was not rendered initially: {drawn['before']}"
    assert signup_url not in drawn["after"], (
        f"filterCatalog recreated Kryptex signup from stale catalogServices: {drawn['after']}"
    )


def test_refresh_account_links_updates_open_service_detail_links_and_reward():
    """Clearing MystNodes credentials while its detail modal is open updates .sd-links and #daily-reward-body."""
    myst = catalog.get_service("mysterium")
    myst_on = {**myst, "deployed": True, "in_use": True}
    myst_off = {**myst, "deployed": True, "in_use": False}
    signup_url = myst["referral"]["signup_url"]
    reward_url = myst["daily_reward"]["url"]
    assert signup_url and reward_url
    html = draw(
        [
            {
                "name": "detail-refresh",
                "steps": [
                    {
                        "call": "openServiceDetail",
                        "args": ["mysterium"],
                        "api": {
                            "/api/services/mysterium": myst_on,
                            "/api/workers": [],
                            "/api/claims": {"items": []},
                            "/api/claims/mysterium/log": {"entries": []},
                        },
                    },
                    {
                        "call": "refreshAccountLinks",
                        "args": [],
                        "api": {
                            "/api/services/mysterium": myst_off,
                            "/api/services/available": [myst_off],
                            "/api/services/deployed": [],
                            "/api/alerts": [],
                            "/api/obligations": {"items": [], "muted": []},
                            "/api/claims": {"items": []},
                            "/api/claims/mysterium/log": {"entries": []},
                        },
                    },
                ],
            }
        ]
    )["detail-refresh"]
    assert signup_url in html, f"newly eligible MystNodes signup did not appear in open detail: {html}"
    assert reward_url not in html, f"stale MystNodes reward link remained in open detail: {html}"


def test_open_service_detail_racing_refresh_keeps_fresh_eligibility():
    """A delayed openServiceDetail(false) racing a newer refreshOpenServiceDetail(true) must not draw a stale signup."""
    myst = catalog.get_service("mysterium")
    myst_off = {**myst, "deployed": True, "in_use": False}
    myst_on = {**myst, "deployed": True, "in_use": True}
    signup_url = myst["referral"]["signup_url"]
    html = draw(
        [
            {
                "name": "detail-race",
                "steps": [
                    {
                        "together": [
                            {
                                "call": "openServiceDetail",
                                "args": ["mysterium"],
                                "api": {
                                    "/api/services/mysterium": myst_off,
                                    "/api/workers": {"__delay": 60, "__body": []},
                                    "/api/claims": {"items": []},
                                    "/api/claims/mysterium/log": {"entries": []},
                                },
                            },
                            {
                                "call": "refreshOpenServiceDetail",
                                "args": [],
                                "api": {
                                    "/api/services/mysterium": {"__delay": 10, "__body": myst_on},
                                    "/api/claims": {"items": []},
                                    "/api/claims/mysterium/log": {"entries": []},
                                },
                            },
                        ]
                    }
                ],
            }
        ]
    )["detail-race"]
    assert signup_url not in html, f"delayed openServiceDetail drew stale signup after refresh: {html}"


def test_load_catalog_racing_drop_used_signups_keeps_fresh_eligibility():
    """A delayed loadCatalog(false) racing a newer dropUsedSignups(true) must not draw a stale signup."""
    cfx_off = {**catalog.get_service("kryptex-conflux"), "deployed": False, "in_use": False}
    cfx_on = {**cfx_off, "in_use": True}
    signup_url = cfx_off["referral"]["signup_url"]
    html = draw(
        [
            {
                "name": "catalog-race",
                "steps": [
                    {
                        "together": [
                            {
                                "call": "loadCatalog",
                                "args": [],
                                "api": {
                                    "/api/services/available": [cfx_off],
                                    "/api/workers": {"__delay": 60, "__body": []},
                                    "/api/custom-services": [],
                                },
                            },
                            {
                                "call": "dropUsedSignups",
                                "args": [],
                                "api": {
                                    "/api/services/available": {"__delay": 10, "__body": [cfx_on]},
                                },
                            },
                        ]
                    }
                ],
            }
        ]
    )["catalog-race"]
    assert signup_url not in html, f"delayed loadCatalog drew stale signup after dropUsedSignups: {html}"


def test_drop_used_signups_restores_newly_eligible_catalog_signup():
    """When a manual catalog service flips from in_use=True to in_use=False, dropUsedSignups restores its signup."""
    cfx_on = {**catalog.get_service("kryptex-conflux"), "deployed": False, "in_use": True}
    cfx_off = {**cfx_on, "in_use": False}
    signup_url = cfx_off["referral"]["signup_url"]
    drawn = draw(
        [
            {
                "name": "before",
                "steps": [
                    {
                        "call": "loadCatalog",
                        "args": [],
                        "api": {
                            "/api/services/available": [cfx_on],
                            "/api/workers": [],
                            "/api/custom-services": [],
                        },
                    }
                ],
            },
            {
                "name": "after",
                "steps": [
                    {
                        "call": "loadCatalog",
                        "args": [],
                        "api": {
                            "/api/services/available": [cfx_on],
                            "/api/workers": [],
                            "/api/custom-services": [],
                        },
                    },
                    {
                        "call": "dropUsedSignups",
                        "args": [],
                        "api": {"/api/services/available": [cfx_off]},
                    },
                ],
            },
        ]
    )
    assert signup_url not in drawn["before"], f"signup should be absent while in_use=True: {drawn['before']}"
    assert signup_url in drawn["after"], f"dropUsedSignups did not restore newly eligible signup: {drawn['after']}"


def test_failed_detail_refresh_drops_deployed_device_link_url_and_keeps_id():
    """If refreshOpenServiceDetail fails after an EarnApp deploy, the device-link account URL is removed while keeping the device ID."""
    earnapp = catalog.get_service("earnapp")
    earnapp_on = {**earnapp, "deployed": True, "in_use": True}
    device_url = "https://earnapp.com/r/sdk-node-abc123"
    device_link = {"id": "sdk-node-abc123", "url": device_url, "steps": "Open EarnApp", "registered": False}
    drawn = draw(
        [
            {
                "name": "failed-refresh",
                "steps": [
                    {
                        "call": "openServiceDetail",
                        "args": ["earnapp"],
                        "api": {
                            "/api/services/earnapp": earnapp_on,
                            "/api/workers": [],
                            "/api/claims": {"items": []},
                            "/api/claims/earnapp/log": {"entries": []},
                        },
                    },
                    {
                        "call": "_applyDeployAnswer",
                        "args": ["earnapp", 1, True, [device_link]],
                        "api": {
                            "/api/services/earnapp": earnapp_on,
                            "/api/services/available": [earnapp_on],
                            "/api/services/deployed": [],
                            "/api/alerts": [],
                            "/api/obligations": {"items": [], "muted": []},
                            "/api/claims": {"items": []},
                            "/api/claims/earnapp/log": {"entries": []},
                        },
                    },
                    {
                        "call": "refreshOpenServiceDetail",
                        "args": [],
                        "api": {
                            "/api/services/earnapp": {"__status": 500},
                            "/api/claims": {"items": []},
                            "/api/claims/earnapp/log": {"entries": []},
                        },
                    },
                ],
            },
            {
                "name": "recovered-refresh",
                "steps": [
                    {
                        "call": "openServiceDetail",
                        "args": ["earnapp"],
                        "api": {
                            "/api/services/earnapp": earnapp_on,
                            "/api/workers": [],
                            "/api/claims": {"items": []},
                            "/api/claims/earnapp/log": {"entries": []},
                        },
                    },
                    {
                        "call": "_applyDeployAnswer",
                        "args": ["earnapp", 1, True, [device_link]],
                        "api": {
                            "/api/services/earnapp": earnapp_on,
                            "/api/services/available": [earnapp_on],
                            "/api/services/deployed": [],
                            "/api/alerts": [],
                            "/api/obligations": {"items": [], "muted": []},
                            "/api/claims": {"items": []},
                            "/api/claims/earnapp/log": {"entries": []},
                        },
                    },
                    {
                        "call": "refreshOpenServiceDetail",
                        "args": [],
                        "api": {
                            "/api/services/earnapp": {"__status": 500},
                            "/api/claims": {"items": []},
                            "/api/claims/earnapp/log": {"entries": []},
                        },
                    },
                    {
                        "call": "refreshOpenServiceDetail",
                        "args": [],
                        "api": {
                            "/api/services/earnapp": earnapp_on,
                            "/api/claims": {"items": []},
                            "/api/claims/earnapp/log": {"entries": []},
                        },
                    },
                ],
            },
        ]
    )
    assert device_url not in drawn["failed-refresh"], (
        f"stale device link URL stayed clickable after failed refresh: {drawn['failed-refresh']}"
    )
    assert "sdk-node-abc123" in drawn["failed-refresh"], (
        f"device ID should stay visible after failed refresh: {drawn['failed-refresh']}"
    )
    assert device_url in drawn["recovered-refresh"], (
        f"device link URL did not restore after recovery: {drawn['recovered-refresh']}"
    )


def test_setup_signup_recovers_after_failed_refresh_without_rebuilding_form():
    """On /setup, a failed dropUsedSignups removes referral signups, and a later successful refresh restores them."""
    earnapp = catalog.get_service("earnapp")
    earnapp_off = {**earnapp, "deployed": False, "in_use": False}
    signup_url = earnapp["referral"]["signup_url"]
    assert signup_url
    drawn = draw(
        [
            {
                "name": "after-failure",
                "steps": [
                    {
                        "call": "renderServiceSetupForm",
                        "args": [earnapp_off, []],
                        "into": "wizard-setup-forms",
                    },
                    {
                        "call": "dropUsedSignups",
                        "args": [],
                        "api": {"/api/services/available": {"__status": 500}},
                    },
                ],
            },
            {
                "name": "after-recovery",
                "steps": [
                    {
                        "call": "renderServiceSetupForm",
                        "args": [earnapp_off, []],
                        "into": "wizard-setup-forms",
                    },
                    {
                        "call": "dropUsedSignups",
                        "args": [],
                        "api": {"/api/services/available": {"__status": 500}},
                    },
                    {
                        "call": "dropUsedSignups",
                        "args": [],
                        "api": {"/api/services/available": [earnapp_off]},
                    },
                ],
            },
        ]
    )
    assert signup_url not in drawn["after-failure"], (
        f"signup should be hidden after failed refresh: {drawn['after-failure']}"
    )
    assert signup_url in drawn["after-recovery"], (
        f"setup signup did not recover after transient failure: {drawn['after-recovery']}"
    )

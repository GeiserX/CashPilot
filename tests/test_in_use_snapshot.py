"""The in-use snapshot (app/main.py _eligibility) and what reads it.

One snapshot per read decides, for every referral provider, one of three
states: in use (account links), not in use (the referral signup), or unknown
(an input could not be read: neither). These tests pin each input and each
way it can fail, the removal that beats a balance, the rows a box lists as
missing, the providers that share one account, and the reminder links.
"""

from __future__ import annotations

import asyncio
from unittest.mock import AsyncMock, patch

import pytest

from app import catalog, obligations

KRYPTEX_GROUP = {
    "kryptex-conflux",
    "kryptex-ergo",
    "kryptex-etc",
    "kryptex-nexa",
    "kryptex-pearl",
    "kryptex-quantus",
    "kryptex-ravencoin",
    "kryptex-tari-cuckaroo29",
    "kryptex-tari-randomx",
    "kryptex-xelis",
    "kryptex-xmr",
}


def snapshot(
    deployments=(),
    containers=(),
    balances=None,
    removed=(),
    config=None,
    failing=(),
):
    from app import main

    def read(name, value):
        if name in failing:
            return AsyncMock(side_effect=RuntimeError(name))
        return AsyncMock(return_value=value)

    summary = [{"platform": p, "balance": b, "currency": "USD"} for p, b in (balances or {}).items()]
    with (
        patch.object(main.database, "get_deployments", read("deployments", [{"slug": s} for s in deployments])),
        patch.object(main, "_get_all_worker_containers", read("containers", list(containers))),
        patch.object(main.database, "get_earnings_summary", read("balances", summary)),
        patch.object(main.database, "removed_slugs", read("removals", set(removed))),
        patch.object(main.database, "get_config", read("config", config or {})),
    ):
        return asyncio.run(main._eligibility())


def running(*slugs):
    return [{"slug": s, "status": "running"} for s in slugs]


# ---------------------------------------------------------------------------
# Each way in.
# ---------------------------------------------------------------------------
def test_each_way_in():
    snap = snapshot(
        deployments=["honeygain"],
        containers=running("salad"),
        balances={"repocket": 3.0, "bitping": 0.0},
    )
    assert {"honeygain", "salad", "repocket"} <= snap.in_use
    assert "bitping" not in snap.in_use
    assert snap.state("bitping") is False
    assert snap.state("honeygain") is True


def test_a_box_that_reports_the_container_alone_puts_it_in_use():
    """A worker-only deploy: no deployment row, the container on a box."""
    assert snapshot(containers=running("earnapp")).state("earnapp") is True


def test_a_missing_row_is_not_in_use():
    """#11: a row a box lists as missing is a container it no longer runs."""
    snap = snapshot(containers=[{"slug": "earnapp", "status": "missing"}])
    assert snap.state("earnapp") is False


# ---------------------------------------------------------------------------
# #1: a removal beats a balance; the reminders keep it.
# ---------------------------------------------------------------------------
def test_a_removal_from_the_whole_fleet_beats_a_balance():
    snap = snapshot(balances={"honeygain": 5.0}, removed={"honeygain"})
    assert snap.state("honeygain") is False
    assert not snap.link_shown("honeygain")
    # The balance still drives Money waiting and the inactivity clocks.
    assert "honeygain" in snap.money


def test_a_balance_alone_is_in_use_until_removed():
    assert snapshot(balances={"honeygain": 5.0}).state("honeygain") is True


def test_a_redeploy_after_a_removal_is_in_use():
    """save_deployment clears the removal; a box running it is in use whatever the marker says."""
    snap = snapshot(containers=running("honeygain"), balances={"honeygain": 5.0}, removed={"honeygain"})
    assert snap.state("honeygain") is True


# ---------------------------------------------------------------------------
# Unknown: a read that fails never means "not in use".
# ---------------------------------------------------------------------------
@pytest.mark.parametrize("failing", ["deployments", "containers", "balances"])
def test_an_unread_input_makes_every_other_slug_unknown(failing):
    snap = snapshot(deployments=["salad"] if failing != "deployments" else [], failing={failing})
    assert snap.state("honeygain") is None
    assert not snap.link_shown("honeygain")
    if failing != "deployments":
        assert snap.state("salad") is True, "what was read still counts"


def test_unread_removals_make_a_balance_unknown():
    snap = snapshot(deployments=["salad"], balances={"honeygain": 5.0}, failing={"removals"})
    assert snap.state("honeygain") is None
    assert snap.state("salad") is True
    assert snap.state("earnapp") is False, "no balance, no deployment: surely not in use"


def test_unread_account_fields_make_the_node_unknown():
    snap = snapshot(deployments=["mysterium"], failing={"config"})
    assert snap.state("mysterium") is None


def test_an_email_alone_does_not_put_the_node_on_its_account():
    """Only every account_fields value saved puts MystNodes in use."""
    assert catalog.get_service("mysterium")["referral"]["account_fields"] == ["email", "password"]
    half = snapshot(deployments=["mysterium"], config={"mysterium_email": "me@example.com"})
    assert half.state("mysterium") is False
    full = snapshot(deployments=["mysterium"], config={"mysterium_email": "me@example.com", "mysterium_password": "x"})
    assert full.state("mysterium") is True


# ---------------------------------------------------------------------------
# #8: one Kryptex account for every coin it pays into.
# ---------------------------------------------------------------------------
def test_the_kryptex_group_is_the_coins_on_one_account():
    group = {s["slug"] for s in catalog.get_services() if (s.get("referral") or {}).get("account_group") == "kryptex"}
    assert group == KRYPTEX_GROUP
    for slug in group:
        svc = catalog.get_service(slug)
        assert svc["referral"]["signup_url"] == "https://pool.kryptex.com/?ref=2444cca8", slug
        assert svc["cashout"]["dashboard_url"] == "https://www.kryptex.com/login", slug
    # Quai pays the user's own wallet: no Kryptex account, no group.
    assert "account_group" not in catalog.get_service("kryptex-quai")["referral"]


def test_one_kryptex_coin_in_use_puts_the_account_in_use():
    snap = snapshot(containers=running("kryptex-xmr"))
    assert {slug for slug in KRYPTEX_GROUP if snap.state(slug) is True} == KRYPTEX_GROUP
    assert snap.state("kryptex-quai") is False
    assert "kryptex-etc" not in snap.money, "no reminders for a coin that is not mined"


def test_an_unknown_kryptex_coin_makes_the_group_unknown():
    snap = snapshot(balances={"kryptex-xmr": 1.0}, failing={"removals"})
    assert {snap.state(slug) for slug in KRYPTEX_GROUP} == {None}


# ---------------------------------------------------------------------------
# #13 and the reminder links.
# ---------------------------------------------------------------------------
def test_a_referral_provider_without_a_dashboard_gets_no_reminder_link():
    quai = catalog.get_service("kryptex-quai")
    assert not (quai.get("cashout") or {}).get("dashboard_url")
    assert obligations.account_url(quai) == "", "its website would sign a user up without the referral"
    plain = {"slug": "x", "website": "https://example.com"}
    assert obligations.account_url(plain) == "", "a reminder opens the dashboard or nothing, never the website"
    assert obligations.account_url(catalog.get_service("honeygain")) == "https://dashboard.honeygain.com/payout/request"


def test_a_removed_providers_reminder_keeps_its_text_and_loses_its_link():
    from app import main

    snap = snapshot(balances={"honeygain": 50.0}, removed={"honeygain"})
    item = obligations.Item(
        slug="honeygain",
        name="Honeygain",
        rule="cash-out",
        kind="cash-out",
        action="withdraw",
        title="Cash out",
        loss="",
        occurrence="2026-12-01",
        stage="ready",
        url="https://dashboard.honeygain.com/payout/request",
    )
    # bitping has no referral link: its links never depend on use.
    assert not main._is_referral("bitping")
    kept = obligations.Item(**{**item.__dict__, "slug": "bitping", "url": "https://app.bitping.com/"})
    main._drop_account_links([item, kept], snap)
    assert item.url == ""
    assert item.title == "Cash out"
    assert kept.url == "https://app.bitping.com/"


# ---------------------------------------------------------------------------
# #6: the deploy answer carries the decision, read after the deploy.
# ---------------------------------------------------------------------------
def _stamped(slug, **state):
    from app import main

    link = {"id": "dev-1", "url": "https://earnapp.com/r/dev-1", "steps": "Add it."}
    response = {"status": "deployed", "device_link": dict(link)}
    with (
        patch.object(
            main.database, "get_deployments", AsyncMock(return_value=[{"slug": s} for s in state.get("deployed", [])])
        ),
        patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(
            main.database,
            "removed_slugs",
            AsyncMock(side_effect=RuntimeError("x")) if state.get("fail") else AsyncMock(return_value=set()),
        ),
        patch.object(main.database, "get_config", AsyncMock(return_value=state.get("config", {}))),
    ):
        asyncio.run(main._stamp_in_use(response, slug))
    return response


def test_the_deploy_answer_says_in_use_and_keeps_the_device_link():
    response = _stamped("earnapp", deployed=["earnapp"])
    assert response["in_use"] is True
    assert response["device_link"]["url"] == "https://earnapp.com/r/dev-1"


def test_a_node_off_its_account_gets_no_device_link_url():
    response = _stamped("mysterium", deployed=["mysterium"])
    assert response["in_use"] is False
    assert response["device_link"]["url"] == ""
    assert response["device_link"]["id"] == "dev-1", "the id and its step still show"

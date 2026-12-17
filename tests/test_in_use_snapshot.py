"""The in-use snapshot (app/main.py _eligibility) and what reads it.

One snapshot per read decides, for every referral provider, one of three
states: in use (account links), not in use (the referral signup), or unknown
(an input could not be read: neither). These tests pin each input and each
way it can fail, the removal that beats a balance, the rows a box lists as
missing, the providers that share one account, and the reminder links.
"""

from __future__ import annotations

import asyncio
import json
import secrets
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
    containers=None,
    balances=None,
    removed=(),
    config=None,
    workers=(),
    failing=(),
):
    from app import main

    def read(name, value):
        if name in failing:
            return AsyncMock(side_effect=RuntimeError(name))
        return AsyncMock(return_value=value)

    summary = [{"platform": p, "balance": b, "currency": "USD"} for p, b in (balances or {}).items()]
    workers_mock = (
        AsyncMock(side_effect=RuntimeError("workers"))
        if ("workers" in failing or "containers" in failing)
        else AsyncMock(return_value=list(workers))
    )
    with (
        patch.object(main.database, "get_deployments", read("deployments", [{"slug": s} for s in deployments])),
        patch.object(main.database, "list_workers", workers_mock),
        patch.object(main.database, "get_earnings_summary", read("balances", summary)),
        patch.object(main.database, "removed_slugs", read("removals", set(removed))),
        patch.object(main.database, "get_config", read("config", config or {})),
    ):
        if containers is not None:
            return asyncio.run(main._eligibility(containers=list(containers)))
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
@pytest.mark.parametrize("failing", ["deployments", "workers", "balances"])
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
        patch.object(main.database, "list_workers", AsyncMock(return_value=[])),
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


# ---------------------------------------------------------------------------
# CodeRabbit review regressions: money on removed+cleared, claims consent on
# unknown, and offline workers.
# ---------------------------------------------------------------------------
def test_removed_account_gated_service_with_balance_keeps_money_when_login_cleared():
    """A removed service with account_fields (MystNodes) keeps its balance reminders after its login is cleared."""
    snap = snapshot(balances={"mysterium": 12.5}, removed={"mysterium"}, config={})
    assert snap.state("mysterium") is False
    assert not snap.link_shown("mysterium")
    assert "mysterium" in snap.money


def test_failed_account_read_does_not_lapse_auto_claim_consent():
    """A transient config-read failure makes MystNodes unknown, never not_listed: auto-claim consent stays."""
    from app import main
    from app.collectors import login_fingerprint
    from app.routers import claims as claims_router

    # The consented login is still saved; only the eligibility read of it failed.
    cfg = {"mysterium_email": "owner@example.com", "mysterium_password": secrets.token_hex(8)}
    stored = {"mysterium": {"auto_enabled": 1, "login_fp": login_fingerprint("mysterium", cfg)}}
    lapsed = AsyncMock(return_value=True)
    snap = snapshot(deployments=["mysterium"], failing={"config"})
    assert snap.state("mysterium") is None

    with (
        patch.object(claims_router, "in_use", AsyncMock(return_value=snap)),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value=cfg)),
        patch.object(claims_router, "_marks", AsyncMock(return_value={})),
        patch.object(claims_router, "_consent_lapsed", lapsed),
    ):
        listed = asyncio.run(claims_router.items())

    assert [i.slug for i in listed] == []
    lapsed.assert_not_called()

    # Negative control: when truly absent (not unknown), not_listed still lapses consent.
    absent = main.Eligibility()
    with (
        patch.object(claims_router, "in_use", AsyncMock(return_value=absent)),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value=cfg)),
        patch.object(claims_router, "_marks", AsyncMock(return_value={})),
        patch.object(claims_router, "_consent_lapsed", lapsed),
    ):
        asyncio.run(claims_router.items())
    lapsed.assert_called_once_with("mysterium", "not_listed", stored["mysterium"])


def test_offline_worker_container_resolves_to_unknown_until_proven_in_use():
    """An external container on an offline worker is unknown (neither link), not unused."""
    import json

    from app import main

    offline = {
        "id": 9,
        "name": "box-off",
        "status": "offline",
        "system_info": json.dumps({"docker_available": True}),
        "containers": json.dumps([{"slug": "earnapp", "status": "running"}]),
    }
    snap = snapshot(workers=[offline])
    assert snap.state("earnapp") is None
    assert not snap.link_shown("earnapp")
    assert snap.state("honeygain") is False, "unrelated services stay unused"

    # Another input proving it is in use wins over the offline worker.
    proven = snapshot(deployments=["earnapp"], workers=[offline])
    assert proven.state("earnapp") is True

    # A caller that passes containers explicitly still marks the offline worker's slug unknown.
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        direct = asyncio.run(main._eligibility(deployments=[], containers=[], workers=[offline]))
    assert direct.state("earnapp") is None

    # A missing entry on an offline worker is not unknown.
    missing_off = {
        **offline,
        "containers": json.dumps([{"slug": "earnapp", "status": "missing"}]),
    }
    assert snapshot(workers=[missing_off]).state("earnapp") is False

    # An offline worker holding a Kryptex coin makes the whole account group unknown.
    kryptex_off = {
        **offline,
        "containers": json.dumps([{"slug": "kryptex-xmr", "status": "running"}]),
    }
    kryptex_snap = snapshot(workers=[kryptex_off])
    assert {kryptex_snap.state(slug) for slug in KRYPTEX_GROUP} == {None}

    # An offline Android phone reporting an app also resolves to unknown.
    phone_off = {
        "id": 10,
        "name": "phone-off",
        "status": "offline",
        "system_info": json.dumps({"device_type": "android"}),
        "apps": json.dumps([{"slug": "honeygain", "running": True}]),
    }
    assert snapshot(workers=[phone_off]).state("honeygain") is None


# ---------------------------------------------------------------------------
# Astra 19 P1 #1: incomplete online worker inventory must give unknown, never False.
# ---------------------------------------------------------------------------
@pytest.mark.parametrize(
    "sys_info",
    [
        pytest.param({"docker_available": True, "containers_listed": False}, id="containers-not-listed"),
        pytest.param({"docker_available": True, "proxied_listed": False}, id="proxied-not-listed"),
        pytest.param({"docker_available": False}, id="blind-docker-host"),
    ],
)
def test_incomplete_online_worker_inventory_gives_unknown_and_keeps_consent(sys_info):
    """An online Docker worker with a partial or blind listing cannot prove absence."""
    import json

    from app import main
    from app.routers import claims as claims_router

    worker = {
        "id": 21,
        "name": "box-partial",
        "status": "online",
        "system_info": json.dumps(sys_info),
        "containers": json.dumps([]),
    }
    # Internally parsed containers (containers=None) and pre-supplied containers=[].
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "salad"}])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        internal = asyncio.run(main._eligibility(workers=[worker]))
        presupplied = asyncio.run(main._eligibility(deployments=[{"slug": "salad"}], containers=[], workers=[worker]))

    for snap in (internal, presupplied):
        assert snap.state("earnapp") is None
        assert not snap.link_shown("earnapp")
        assert snap.state("salad") is True, "positive evidence must be preserved"

    # Consent must not lapse as not_listed when inventory is incomplete (for an allowed, adapted service)
    # while the consented login is still saved.
    from app.collectors import login_fingerprint

    cfg = {"mysterium_email": "owner@example.com", "mysterium_password": secrets.token_hex(8)}
    stored = {"mysterium": {"auto_enabled": 1, "login_fp": login_fingerprint("mysterium", cfg)}}
    lapsed = AsyncMock(return_value=True)
    with (
        patch.object(claims_router, "in_use", AsyncMock(return_value=internal)),
        patch.object(claims_router.claim_adapters, "has_adapter", return_value=True),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value=cfg)),
        patch.object(claims_router, "_marks", AsyncMock(return_value={})),
        patch.object(claims_router, "_consent_lapsed", lapsed),
    ):
        asyncio.run(claims_router.items())
    lapsed.assert_not_called()


def test_phones_desktops_and_empty_fleet_are_not_blind_docker_hosts():
    """Phones, report-only Desktops and an empty fleet do not trigger unknown."""
    import json

    phone = {
        "id": 22,
        "name": "pixel",
        "status": "online",
        "system_info": json.dumps({"device_type": "android", "docker_available": False}),
        "apps": json.dumps([]),
    }
    desktop = {
        "id": 23,
        "name": "macbook",
        "status": "online",
        "url": "",
        "system_info": json.dumps({"device_type": "desktop", "docker_available": False}),
        "containers": json.dumps([]),
    }
    assert snapshot(workers=[]).state("earnapp") is False
    assert snapshot(workers=[phone]).state("earnapp") is False
    assert snapshot(workers=[desktop]).state("earnapp") is False


# ---------------------------------------------------------------------------
# Astra 19 P1 #2 + Round 3: malformed worker rows degrade to unknown, never raise;
# heartbeat validator drops bad rows and keeps valid ones; stored slug="" is skipped.
# ---------------------------------------------------------------------------
def test_worker_heartbeat_drops_malformed_entries_and_keeps_valid():
    """WorkerHeartbeat drops non-dict rows and blank/non-string slugs instead of 422-ing the whole heartbeat."""
    from app import main

    hb = main.WorkerHeartbeat(
        name="mixed",
        containers=[
            {"slug": "earnapp", "status": "running"},
            {"slug": "", "status": "running"},
            {"slug": "   ", "status": "running"},
            {"slug": ["x"], "status": "running"},
            "not-a-dict",
        ],
        apps=[
            {"slug": "honeygain", "running": True},
            {"slug": ""},
            {"slug": 123},
            None,
        ],
    )
    assert hb.containers == [{"slug": "earnapp", "status": "running"}]
    assert hb.apps == [{"slug": "honeygain", "running": True}]


def test_stored_blank_slug_row_is_skipped_and_does_not_mark_unknown():
    """Pre-upgrade worker rows with slug='' are skipped, never treated as malformed or blind."""
    import json

    from app import main

    online_blank = {
        "id": 35,
        "name": "box-blank",
        "status": "online",
        "system_info": json.dumps({"docker_available": True, "containers_listed": True}),
        "containers": json.dumps([{"slug": "", "status": "running"}]),
    }
    offline_blank = {
        "id": 36,
        "name": "box-off-blank",
        "status": "offline",
        "system_info": json.dumps({"docker_available": True}),
        "containers": json.dumps([{"slug": "", "status": "running"}]),
    }
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap_on = asyncio.run(main._eligibility(workers=[online_blank]))
        snap_off = asyncio.run(main._eligibility(workers=[offline_blank]))

    assert snap_on.state("earnapp") is False
    assert snap_off.state("earnapp") is False


@pytest.mark.parametrize(
    ("workers", "expected_untrusted", "expected_earnapp", "expected_honeygain", "expected_grass"),
    [
        pytest.param(
            [
                {
                    "id": 41,
                    "name": "older-empty",
                    "status": "online",
                    "system_info": '{"docker_available": true}',
                    "containers": "[]",
                }
            ],
            True,
            None,
            None,
            False,
            id="older-empty",
        ),
        pytest.param(
            [
                {
                    "id": 42,
                    "name": "no-flag-non-empty",
                    "status": "online",
                    "system_info": '{"docker_available": true}',
                    "containers": '[{"slug": "salad", "status": "running"}]',
                }
            ],
            False,
            False,
            False,
            False,
            id="no-flag-non-empty",
        ),
        pytest.param(
            [
                {
                    "id": 43,
                    "name": "all-flags-empty",
                    "status": "online",
                    "system_info": '{"docker_available": true, "containers_listed": true}',
                    "containers": "[]",
                }
            ],
            False,
            False,
            False,
            False,
            id="all-flags-empty",
        ),
        pytest.param(
            [
                {
                    "id": 44,
                    "name": "empty-sysinfo",
                    "status": "online",
                    "system_info": "{}",
                    "containers": "[]",
                }
            ],
            True,
            None,
            None,
            False,
            id="system-info-empty",
        ),
        pytest.param(
            [
                {
                    "id": 45,
                    "name": "desktop-partial",
                    "status": "online",
                    "system_info": '{"device_type": "desktop", "containers_listed": false, "proxied": null, "routes_read": false}',
                    "containers": "[]",
                }
            ],
            False,
            None,
            None,
            False,
            id="desktop-partial",
        ),
        pytest.param(
            [
                {
                    "id": 46,
                    "name": "phone",
                    "status": "online",
                    "system_info": '{"device_type": "android", "docker_available": false, "containers_listed": false, "proxied": null}',
                    "apps": "[]",
                }
            ],
            False,
            False,
            False,
            False,
            id="phone",
        ),
        pytest.param(
            [
                {
                    "id": 47,
                    "name": "offline-blank-slug",
                    "status": "offline",
                    "system_info": '{"docker_available": true}',
                    "containers": '[{"slug": ""}]',
                }
            ],
            False,
            False,
            False,
            False,
            id="offline-blank-slug",
        ),
        pytest.param(
            [
                {
                    "id": 48,
                    "name": "docker-false",
                    "status": "online",
                    "system_info": '{"docker_available": false}',
                    "containers": "[]",
                }
            ],
            True,
            None,
            None,
            False,
            id="docker-available-false",
        ),
        pytest.param(
            [
                {
                    "id": 49,
                    "name": "blind-host",
                    "status": "online",
                    "system_info": '{"docker_available": false}',
                    "containers": "[]",
                },
                {
                    "id": 50,
                    "name": "good-host",
                    "status": "online",
                    "system_info": '{"docker_available": true, "containers_listed": true}',
                    "containers": '[{"slug": "earnapp", "status": "running"}]',
                },
            ],
            True,
            True,
            None,
            False,
            id="blind-plus-running-earnapp",
        ),
    ],
)
def test_fleet_inventory_and_eligibility_agree_on_worker_trust(
    workers, expected_untrusted, expected_earnapp, expected_honeygain, expected_grass
):
    """fleet_inventory and _eligibility share one trust rule; Docker untrusted narrows unknown to Docker slugs."""
    from app import main, placement

    _, blind, partial = placement.fleet_inventory(workers)
    assert bool(blind or partial) is expected_untrusted

    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        internal = asyncio.run(main._eligibility(workers=workers))
        parsed = main._parse_worker_containers(workers)
        presupplied = asyncio.run(main._eligibility(deployments=[], containers=parsed, workers=workers))

    for snap in (internal, presupplied):
        assert snap.state("earnapp") is expected_earnapp
        assert snap.state("honeygain") is expected_honeygain
        assert snap.state("grass") is expected_grass
        if expected_honeygain is None:
            # Shared-account propagation: kryptex-xmr is Docker, so kryptex-conflux becomes unknown too.
            assert snap.state("kryptex-conflux") is None


def test_malformed_desktop_row_narrows_unknown_to_docker_slugs():
    """A malformed Desktop row makes Docker slugs unknown without turning browser extensions like Grass unknown."""
    from app import main

    bad_desktop = {
        "id": 51,
        "name": "desktop-bad",
        "status": "online",
        "system_info": '{"device_type": "desktop"}',
        "containers": "{not-json",
    }
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap = asyncio.run(main._eligibility(workers=[bad_desktop]))

    assert snap.state("earnapp") is None
    assert snap.state("kryptex-conflux") is None
    assert snap.state("grass") is False


def test_empty_system_info_does_not_block_removal_but_makes_docker_eligibility_unknown():
    """Intended split: '{}' is not docker_lost (does not block removal), but is_blind makes Docker slugs unknown."""
    from app import database, placement

    assert database._worker_is_blind("{}") is False
    assert placement.docker_lost({"system_info": "{}"}) is False
    assert database._worker_is_blind('{"docker_available": false}') is True
    assert placement.docker_lost({"system_info": '{"docker_available": false}'}) is True
    assert database._worker_is_blind('{"docker_available": true}') is False
    assert database._worker_is_blind('{"device_type": "android", "docker_available": false}') is False
    assert database._worker_is_blind('{"device_type": "desktop", "docker_available": false}') is False

    empty_worker = {"id": 53, "name": "enrolled", "status": "online", "system_info": "{}", "containers": "[]"}
    snap = snapshot(workers=[empty_worker])
    assert snap.state("earnapp") is None
    assert snap.state("grass") is False


def test_missing_docker_flag_is_blind_even_with_a_complete_looking_listing():
    """A worker that omits docker_available stays blind for eligibility even when
    its listing looks complete, so it never proves a Docker earner is absent."""
    from app import placement

    worker = {
        "id": 54,
        "name": "old-agent",
        "status": "online",
        "system_info": '{"containers_listed": true}',
        "containers": '[{"slug": "honeygain", "status": "running"}]',
    }
    assert placement.inventory_state(worker) == "blind"
    assert placement.docker_lost(worker) is False
    snap = snapshot(workers=[worker])
    assert snap.state("earnapp") is None


def test_removed_docker_slug_becomes_unknown_when_docker_worker_is_blind():
    """By design: any removed Docker slug (with or without a balance) becomes unknown while a Docker worker is blind."""
    blind = {
        "id": 52,
        "name": "box-blind",
        "status": "online",
        "system_info": '{"docker_available": false}',
        "containers": "[]",
    }
    with_bal = snapshot(balances={"honeygain": 5.0}, removed={"honeygain"}, workers=[blind])
    assert with_bal.state("honeygain") is None
    assert not with_bal.link_shown("honeygain")
    assert "honeygain" in with_bal.money

    no_bal = snapshot(balances={}, removed={"honeygain"}, workers=[blind])
    assert no_bal.state("honeygain") is None
    assert not no_bal.link_shown("honeygain")
    assert "honeygain" not in no_bal.money


@pytest.mark.parametrize(
    "worker",
    [
        pytest.param(
            {
                "id": 31,
                "name": "off-list-slug",
                "status": "offline",
                "system_info": '{"docker_available": true}',
                "containers": '[{"slug": ["x"]}]',
            },
            id="offline-unhashable-slug",
        ),
        pytest.param(
            {
                "id": 32,
                "name": "on-list-slug",
                "status": "online",
                "system_info": '{"docker_available": true}',
                "containers": '[{"slug": ["x"]}]',
            },
            id="online-unhashable-slug",
        ),
        pytest.param(
            {
                "id": 33,
                "name": "null-sysinfo",
                "status": "offline",
                "system_info": "null",
                "containers": "[]",
            },
            id="null-system-info",
        ),
        pytest.param(
            {
                "id": 34,
                "name": "bad-json",
                "status": "online",
                "system_info": '{"docker_available": true}',
                "containers": "{not-json",
            },
            id="malformed-containers-json",
        ),
    ],
)
def test_malformed_worker_row_degrades_to_unknown_without_raising(worker):
    """Malformed worker data never raises and degrades unproven slugs to unknown while keeping good facts."""
    from app import main

    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "salad"}])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap = asyncio.run(main._eligibility(workers=[worker]))

    assert snap.state("earnapp") is None
    assert not snap.link_shown("earnapp")
    assert snap.state("salad") is True, "known good deployment must still be in use"


def test_presupplied_malformed_container_row_degrades_to_unknown():
    """Pre-supplied containers with an unhashable slug degrade to unknown instead of raising TypeError."""
    snap = snapshot(deployments=["salad"], containers=[{"slug": ["x"], "status": "running"}])
    assert snap.state("earnapp") is None
    assert snap.state("salad") is True


# ---------------------------------------------------------------------------
# PR #1431 Round 6 regression tests
# ---------------------------------------------------------------------------
def test_auto_claim_disable_succeeds_when_eligibility_is_unknown():
    """PUT /api/claims/{slug}/auto with enabled=false disables consent even when eligibility is unknown."""
    from fastapi.testclient import TestClient

    from app import main
    from app.routers import claims as claims_router

    stored = {"mysterium": {"auto_enabled": 1, "enabled_at": "2026-01-01T00:00:00+00:00", "login_fp": "fp"}}
    set_state = AsyncMock()
    audit = AsyncMock()
    unknown_snap = main.Eligibility(
        in_use=frozenset(),
        unknown=frozenset({"mysterium"}),
        all_unknown=False,
        money=frozenset({"mysterium"}),
    )

    with (
        patch.object(claims_router.deps, "_require_owner", return_value={"uid": 1, "u": "admin", "r": "owner"}),
        patch.object(claims_router, "_in_use", AsyncMock(return_value=unknown_snap)),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "set_claim_state", set_state),
        patch.object(claims_router.database, "add_audit_event", audit),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router.database, "get_claim_marks", AsyncMock(return_value={})),
    ):
        client = TestClient(main.app)
        resp = client.put("/api/claims/mysterium/auto", json={"enabled": False})

    assert resp.status_code == 200, resp.text
    assert resp.json()["auto"]["enabled"] is False
    set_state.assert_awaited_once_with("mysterium", auto_enabled=0, next_attempt_at=None, notify_pending=None)
    audit.assert_awaited_once()


def test_offline_worker_malformed_fence_does_not_crash_eligibility():
    """Malformed display-only fields (like nested fence) on an offline worker must not raise in _eligibility."""
    import json

    from app import layers_ui, main

    bad_fence_offline = {
        "id": 41,
        "name": "box-bad-fence",
        "status": "offline",
        "system_info": json.dumps(
            {
                "docker_available": True,
                "containers_listed": True,
                "isolation": {"mode": "on", "fence": "not-a-dict"},
            }
        ),
        "containers": json.dumps([{"slug": "earnapp", "status": "running", "network": layers_ui.FENCE_NETWORK}]),
    }
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "salad"}])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap = asyncio.run(main._eligibility(workers=[bad_fence_offline]))

    assert snap.state("earnapp") is None
    assert snap.state("salad") is True


def test_failed_account_read_keeps_deployed_service_in_money_for_reminders():
    """When _off_account fails, deployed account-gated services stay in money (with unknown link eligibility)."""
    snap = snapshot(deployments=["mysterium"], failing=("config",))
    assert snap.state("mysterium") is None
    assert "mysterium" in snap.money


def test_offline_worker_with_incomplete_inventory_keeps_docker_slugs_unknown():
    """An offline worker whose last report had docker_available=False or partial inventory keeps Docker slugs unknown."""
    import json

    offline_blind = {
        "id": 42,
        "name": "box-blind-offline",
        "status": "offline",
        "system_info": json.dumps({"docker_available": False}),
        "containers": "[]",
    }
    offline_partial = {
        "id": 43,
        "name": "box-partial-offline",
        "status": "offline",
        "system_info": json.dumps({"docker_available": True, "containers_listed": False}),
        "containers": json.dumps([{"slug": "salad", "status": "running"}]),
    }
    for worker in (offline_blind, offline_partial):
        snap = snapshot(workers=[worker])
        assert snap.state("earnapp") is None, f"incomplete offline worker must keep earnapp unknown: {worker}"
        assert not snap.link_shown("earnapp")


def test_filtered_heartbeat_marks_persisted_inventory_partial_not_blank_slugs():
    """Discarding a malformed entry marks persisted system_info partial; blank slugs stay complete."""
    import json

    from app import main

    bad_hb = main.WorkerHeartbeat(
        name="mixed-partial",
        system_info={"docker_available": True, "containers_listed": True},
        containers=[
            {"slug": "salad", "status": "running"},
            {"slug": ["bad"], "status": "running"},
        ],
    )
    assert bad_hb.containers == [{"slug": "salad", "status": "running"}]
    assert bad_hb.system_info.get("containers_listed") is False
    persisted_bad = {
        "id": 44,
        "name": bad_hb.name,
        "status": "online",
        "system_info": json.dumps(bad_hb.system_info),
        "containers": json.dumps(bad_hb.containers),
    }
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap_bad = asyncio.run(main._eligibility(workers=[persisted_bad]))
    assert snap_bad.state("salad") is True
    assert snap_bad.state("earnapp") is None

    blank_hb = main.WorkerHeartbeat(
        name="blank-complete",
        system_info={"docker_available": True, "containers_listed": True},
        containers=[
            {"slug": "salad", "status": "running"},
            {"slug": "", "status": "running"},
        ],
    )
    assert blank_hb.containers == [{"slug": "salad", "status": "running"}]
    assert blank_hb.system_info.get("containers_listed") is True
    persisted_blank = {
        "id": 45,
        "name": blank_hb.name,
        "status": "online",
        "system_info": json.dumps(blank_hb.system_info),
        "containers": json.dumps(blank_hb.containers),
    }
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap_blank = asyncio.run(main._eligibility(workers=[persisted_blank]))
    assert snap_blank.state("salad") is True
    assert snap_blank.state("earnapp") is False


def test_available_services_snapshot_sees_deployment_saved_during_worker_read():
    """/api/services/available must not return in_use=False when a tracking deployment is saved before workers are read."""
    import json

    from fastapi.testclient import TestClient

    from app import main

    state = {"saved": False}

    async def get_deployments():
        return [{"slug": "earnapp"}] if state["saved"] else []

    async def list_workers():
        # Simulate Settings saving a tracking deployment + a complete heartbeat omitting the container.
        state["saved"] = True
        return [
            {
                "id": 46,
                "name": "box-1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True, "containers_listed": True}),
                "containers": "[]",
            }
        ]

    with (
        patch.object(main.auth, "get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}),
        patch.object(main.database, "get_deployments", side_effect=get_deployments),
        patch.object(main.database, "list_workers", side_effect=list_workers),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "list_worker_specs", AsyncMock(return_value=[])),
        patch.object(main, "_recorded_routes", AsyncMock(return_value={})),
    ):
        client = TestClient(main.app)
        resp = client.get("/api/services/available")

    assert resp.status_code == 200, resp.text
    earnapp = next(s for s in resp.json() if s["slug"] == "earnapp")
    assert earnapp["in_use"] is True


def test_service_detail_snapshot_sees_deployment_saved_during_worker_read():
    """/api/services/{slug} must not return in_use=False when a tracking deployment is saved before workers are read."""
    import json

    from fastapi.testclient import TestClient

    from app import main

    state = {"saved": False}

    async def get_deployments():
        return [{"slug": "earnapp"}] if state["saved"] else []

    async def list_workers():
        # Simulate Settings saving a tracking deployment + a complete heartbeat omitting the container.
        state["saved"] = True
        return [
            {
                "id": 47,
                "name": "box-1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True, "containers_listed": True}),
                "containers": "[]",
            }
        ]

    with (
        patch.object(main.auth, "get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}),
        patch.object(main.database, "get_deployments", side_effect=get_deployments),
        patch.object(main.database, "list_workers", side_effect=list_workers),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(main.database, "get_custom_images", AsyncMock(return_value={})),
        patch.object(main.database, "list_worker_specs", AsyncMock(return_value=[])),
        patch.object(main, "_recorded_routes", AsyncMock(return_value={})),
    ):
        client = TestClient(main.app)
        resp = client.get("/api/services/earnapp")

    assert resp.status_code == 200, resp.text
    assert resp.json()["in_use"] is True


def test_eligibility_default_reads_workers_before_deployments():
    """_eligibility() with no args must not return False when a tracking deployment is saved during worker read."""
    import json

    from app import main

    state = {"saved": False}

    async def get_deployments():
        return [{"slug": "earnapp"}] if state["saved"] else []

    async def list_workers():
        state["saved"] = True
        return [
            {
                "id": 48,
                "name": "box-1",
                "status": "online",
                "system_info": json.dumps({"docker_available": True, "containers_listed": True}),
                "containers": "[]",
            }
        ]

    with (
        patch.object(main.database, "get_deployments", side_effect=get_deployments),
        patch.object(main.database, "list_workers", side_effect=list_workers),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap = asyncio.run(main._eligibility())

    assert snap.state("earnapp") is True


def test_android_worker_apps_listed_false_marks_android_slugs_unknown():
    """An Android worker with apps_listed=False marks Android slugs unknown while leaving Docker-only slugs known."""
    import json

    from app import main

    android_slugs = main._android_slugs()
    docker_only_slugs = main._docker_slugs() - android_slugs
    assert android_slugs and docker_only_slugs
    android_slug = next(iter(sorted(android_slugs)))
    docker_only_slug = next(iter(sorted(docker_only_slugs)))

    phone = {
        "id": 49,
        "name": "phone-partial",
        "status": "online",
        "system_info": json.dumps({"device_type": "android", "apps_listed": False}),
        "apps": "[]",
    }
    snap = snapshot(workers=[phone])
    assert snap.state(android_slug) is None
    assert not snap.link_shown(android_slug)
    assert snap.state(docker_only_slug) is False


def test_offline_worker_slugs_malformed_apps_returns_android_slugs():
    """_offline_worker_slugs returns all Android slugs when an offline Android worker's apps JSON is invalid."""
    import json

    from app import main

    offline_phone = {
        "id": 50,
        "name": "phone-offline-bad-apps",
        "status": "offline",
        "system_info": json.dumps({"device_type": "android"}),
        "apps": "{not-json",
    }
    slugs, all_unknown = main._offline_worker_slugs(offline_phone)
    assert all_unknown is False
    assert slugs == main._android_slugs()
    assert len(slugs) > 0


def test_heartbeat_non_dict_system_info_still_rejected_with_422():
    """_mark_filtered_partial must not coerce a non-dict system_info into a dict; invalid system_info stays 422."""
    from fastapi.testclient import TestClient

    from app import main

    client = TestClient(main.app)
    resp = client.post(
        "/api/workers/heartbeat",
        json={
            "name": "bad-sysinfo",
            "system_info": "not-a-dict",
            "containers": [{"slug": ["bad"], "status": "running"}],
        },
    )
    assert resp.status_code == 422, resp.text

    # Omitted system_info still gets the partial flag when malformed entries are filtered.
    omitted = main.WorkerHeartbeat(
        name="omitted-sysinfo",
        containers=[{"slug": ["bad"], "status": "running"}],
    )
    assert omitted.system_info.get("containers_listed") is False


def test_catalog_disqualification_revokes_consent_even_when_inventory_unknown():
    """Broken/removed-reward services revoke auto-claim consent even when eligibility is unknown."""
    from app import main
    from app.routers import claims as claims_router

    stored = {"mysterium": {"auto_enabled": 1, "enabled_at": "2026-01-01T00:00:00+00:00", "login_fp": "fp"}}
    unknown_snap = main.Eligibility(
        in_use=frozenset(),
        unknown=frozenset({"mysterium"}),
        all_unknown=False,
        money=frozenset({"mysterium"}),
    )
    broken_catalog = [
        {**svc, "status": "broken"} if svc.get("slug") == "mysterium" else svc
        for svc in claims_router.catalog.get_services()
    ]
    lapsed = AsyncMock(return_value=True)
    with (
        patch.object(claims_router, "_in_use", AsyncMock(return_value=unknown_snap)),
        patch.object(claims_router.catalog, "get_services", return_value=broken_catalog),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router.database, "get_claim_marks", AsyncMock(return_value={})),
        patch.object(claims_router, "_consent_lapsed", lapsed),
    ):
        asyncio.run(claims_router.items())

    lapsed.assert_awaited_once_with("mysterium", "not_listed", stored["mysterium"])


@pytest.mark.parametrize(
    ("case", "expected"),
    [
        ("same_login", None),
        ("login_removed", "no_credentials"),
        ("login_changed", "login_changed"),
        ("password_undecryptable", None),
    ],
)
def test_unknown_usage_keeps_consent_only_while_the_consented_login_is_saved(case, expected):
    """Unknown usage keeps an unlisted consent, but a login confirmed gone or changed still revokes it."""
    from app import main
    from app.collectors import login_fingerprint
    from app.database import _ConfigDict
    from app.routers import claims as claims_router

    login = {"mysterium_email": "owner@example.com", "mysterium_password": secrets.token_hex(8)}
    stored = {"mysterium": {"auto_enabled": 1, "login_fp": login_fingerprint("mysterium", login)}}
    config = _ConfigDict()
    if case == "same_login":
        config.update(login)
    elif case == "login_changed":
        config.update({**login, "mysterium_email": "someone-else@example.com"})
    elif case == "password_undecryptable":
        config.update({"mysterium_email": login["mysterium_email"], "mysterium_password": ""})
        config.unreadable_keys = frozenset({"mysterium_password"})
    unknown_snap = main.Eligibility(
        in_use=frozenset(),
        unknown=frozenset({"mysterium"}),
        all_unknown=False,
        money=frozenset({"mysterium"}),
    )
    lapsed = AsyncMock(return_value=True)
    with (
        patch.object(claims_router, "_in_use", AsyncMock(return_value=unknown_snap)),
        patch.object(claims_router.claim_adapters, "has_adapter", return_value=True),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value=config)),
        patch.object(claims_router, "_marks", AsyncMock(return_value={})),
        patch.object(claims_router, "_consent_lapsed", lapsed),
    ):
        asyncio.run(claims_router.items())

    if expected is None:
        lapsed.assert_not_called()
    else:
        lapsed.assert_awaited_once_with("mysterium", expected, stored["mysterium"])


def test_malformed_proxied_inventory_does_not_prove_absence():
    """Malformed system_info.proxied shape or rows mark Docker inventory incomplete while keeping valid rows."""
    import json

    from app import main

    bad_shape_worker = {
        "id": 60,
        "name": "box-bad-proxied-shape",
        "status": "online",
        "system_info": json.dumps({"docker_available": True, "containers_listed": True, "proxied": {}}),
        "containers": "[]",
    }
    snap_shape = snapshot(workers=[bad_shape_worker])
    assert snap_shape.state("earnapp") is None

    mixed_rows_worker = {
        "id": 61,
        "name": "box-mixed-proxied",
        "status": "online",
        "system_info": json.dumps(
            {
                "docker_available": True,
                "containers_listed": True,
                "proxied": [{"slug": "earnapp", "routed": True, "status": "running"}, "bad-row"],
            }
        ),
        "containers": "[]",
    }
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
    ):
        snap_mixed = asyncio.run(main._eligibility(workers=[mixed_rows_worker]))
    assert snap_mixed.state("earnapp") is True
    assert snap_mixed.state("honeygain") is None

    # Valid empty list and legacy report without proxied still prove absence.
    for extra in ({"proxied": []}, {}):
        clean_worker = {
            "id": 62,
            "name": "box-clean",
            "status": "online",
            "system_info": json.dumps({"docker_available": True, "containers_listed": True, **extra}),
            "containers": "[]",
        }
        assert snapshot(workers=[clean_worker]).state("earnapp") is False


def test_online_worker_malformed_fence_keeps_valid_presence_evidence():
    """Online eligibility must use presence-only parsing so display errors on one box do not drop valid rows."""
    import json

    from app import layers_ui, main

    bad_fence_online = {
        "id": 63,
        "name": "box-bad-fence-online",
        "status": "online",
        "system_info": json.dumps(
            {
                "docker_available": True,
                "containers_listed": True,
                "isolation": {"mode": "on", "fence": "not-a-dict"},
            }
        ),
        "containers": json.dumps([{"slug": "salad", "status": "running", "network": layers_ui.FENCE_NETWORK}]),
    }
    good_online = {
        "id": 64,
        "name": "box-good-online",
        "status": "online",
        "system_info": json.dumps({"docker_available": True, "containers_listed": True}),
        "containers": json.dumps([{"slug": "earnapp", "status": "running"}]),
    }
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
        patch.object(main.database, "get_config", AsyncMock(return_value={})),
        patch.object(layers_ui, "fence", side_effect=RuntimeError("display parser should not run")),
    ):
        snap = asyncio.run(main._eligibility(workers=[bad_fence_online, good_online]))

    assert snap.state("earnapp") is True
    assert snap.state("salad") is True


def test_confirmed_removed_route_is_not_counted_as_current_use(tmp_path, monkeypatch):
    """Confirming removal of a routed copy invalidates its cached system_info.proxied entry with CAS protection."""
    import json

    from app import database, main

    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    asyncio.run(database.init_db())

    w1_info = json.dumps(
        {
            "docker_available": True,
            "containers_listed": True,
            "proxied": [
                {"slug": "earnapp", "proxy_id": 7, "routed": True, "status": "running"},
                {"slug": "honeygain", "proxy_id": 8, "routed": True, "status": "running"},
            ],
        }
    )
    w2_info = json.dumps(
        {
            "docker_available": True,
            "containers_listed": True,
            "proxied": [{"slug": "salad", "proxy_id": 7, "routed": True, "status": "running"}],
        }
    )
    w1_id = asyncio.run(
        database.upsert_worker(
            client_id="w1",
            name="box-1",
            url="http://box-1:8080",
            containers="[]",
            apps="[]",
            system_info=w1_info,
        )
    )
    w2_id = asyncio.run(
        database.upsert_worker(
            client_id="w2",
            name="box-2",
            url="http://box-2:8080",
            containers="[]",
            apps="[]",
            system_info=w2_info,
        )
    )
    asyncio.run(
        database.save_deployment(
            slug="earnapp",
            container_id="remote",
            spec={"route": {"proxy_id": 7}},
            worker_id=w1_id,
        )
    )
    asyncio.run(main._finish_copy_removal(7, w1_id, "earnapp"))

    snap = asyncio.run(main._eligibility())
    assert snap.state("earnapp") is False
    assert snap.state("honeygain") is True
    assert snap.state("salad") is True

    # Newer heartbeat observation is preserved when CAS reported_info is stale.
    newer_info = json.dumps(
        {
            "docker_available": True,
            "containers_listed": True,
            "proxied": [{"slug": "earnapp", "proxy_id": 7, "routed": True, "status": "running"}],
        }
    )
    asyncio.run(
        database.upsert_worker(
            client_id="w1",
            name="box-1",
            url="http://box-1:8080",
            containers="[]",
            apps="[]",
            system_info=newer_info,
        )
    )
    asyncio.run(database.forget_reported_proxied_copy(w1_id, 7, "earnapp", w1_info))
    assert asyncio.run(main._eligibility()).state("earnapp") is True
    assert w2_id is not None


def test_two_cleanups_from_one_snapshot_both_land_and_a_heartbeat_still_wins(tmp_path, monkeypatch):
    """Two confirmed removals that read the same system_info both prune it; a newer heartbeat is never pruned."""
    from app import database

    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    monkeypatch.setattr(database, "_proxied_cleanup_rewrites", {})
    monkeypatch.setattr(database, "_proxied_cleanup_locks", {})
    asyncio.run(database.init_db())
    info = json.dumps(
        {
            "proxied": [
                {"slug": "earnapp", "proxy_id": 7, "routed": True, "status": "running"},
                {"slug": "honeygain", "proxy_id": 7, "routed": True, "status": "running"},
                {"slug": "salad", "proxy_id": 7, "routed": True, "status": "running"},
            ]
        }
    )
    wid = asyncio.run(
        database.upsert_worker(
            client_id="w1", name="box-1", url="http://box-1:8080", containers="[]", apps="[]", system_info=info
        )
    )

    def proxied():
        row = asyncio.run(database.get_worker(wid))
        return sorted(e["slug"] for e in json.loads(row["system_info"])["proxied"])

    asyncio.run(database.forget_reported_proxied_copy(wid, 7, "earnapp", info))
    asyncio.run(database.forget_reported_proxied_copy(wid, 7, "honeygain", info))
    assert proxied() == ["salad"]

    # A heartbeat replaces system_info: a cleanup holding an older snapshot leaves it alone.
    newer = json.dumps({"proxied": [{"slug": "salad", "proxy_id": 7, "routed": True, "status": "running"}]})
    asyncio.run(
        database.upsert_worker(
            client_id="w1", name="box-1", url="http://box-1:8080", containers="[]", apps="[]", system_info=newer
        )
    )
    asyncio.run(database.forget_reported_proxied_copy(wid, 7, "salad", info))
    assert proxied() == ["salad"]


def _proxied_worker(tmp_path, monkeypatch, info):
    from app import database

    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    monkeypatch.setattr(database, "_proxied_cleanup_rewrites", {})
    monkeypatch.setattr(database, "_proxied_cleanup_locks", {})
    asyncio.run(database.init_db())
    return asyncio.run(
        database.upsert_worker(
            client_id="w1", name="box-1", url="http://box-1:8080", containers="[]", apps="[]", system_info=info
        )
    )


def _proxied_slugs(wid):
    from app import database

    row = asyncio.run(database.get_worker(wid))
    return sorted(e["slug"] for e in json.loads(row["system_info"])["proxied"])


def _proxied_info(*slugs):
    return json.dumps({"proxied": [{"slug": s, "proxy_id": 7, "routed": True, "status": "running"} for s in slugs]})


def test_concurrent_cleanups_from_one_snapshot_both_land(tmp_path, monkeypatch):
    """Two cleanups started together from the same snapshot both prune it (they take turns on the worker's lock)."""
    from app import database

    info = _proxied_info("earnapp", "honeygain", "salad")
    wid = _proxied_worker(tmp_path, monkeypatch, info)

    async def both():
        await asyncio.gather(
            database.forget_reported_proxied_copy(wid, 7, "earnapp", info),
            database.forget_reported_proxied_copy(wid, 7, "honeygain", info),
        )

    asyncio.run(both())
    assert _proxied_slugs(wid) == ["salad"]


def test_a_heartbeat_landing_during_a_cleanup_is_never_pruned(tmp_path, monkeypatch):
    """A heartbeat whose text equals an earlier cleanup's output, racing a later cleanup, keeps what it reports."""
    from app import database

    info = _proxied_info("earnapp", "honeygain", "salad")
    wid = _proxied_worker(tmp_path, monkeypatch, info)
    asyncio.run(database.forget_reported_proxied_copy(wid, 7, "earnapp", info))
    after_first = asyncio.run(database.get_worker(wid))["system_info"]

    async def race():
        await asyncio.gather(
            database.upsert_worker(
                client_id="w1",
                name="box-1",
                url="http://box-1:8080",
                containers="[]",
                apps="[]",
                system_info=after_first,
                only_row=wid,
            ),
            database.forget_reported_proxied_copy(wid, 7, "honeygain", info),
        )

    asyncio.run(race())
    assert _proxied_slugs(wid) == ["honeygain", "salad"]


def test_unreadable_account_credential_is_unknown_not_missing(tmp_path, monkeypatch):
    """An undecryptable encrypted account field makes eligibility unknown, while a cleared field permits signup."""
    from app import database, main

    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    asyncio.run(database.init_db())
    asyncio.run(database.set_config("mysterium_email", "owner@example.com"))

    # Write a ciphertext encrypted with another key (cannot be decrypted).
    async def _write_bad_cipher():
        db = await database._get_db()
        try:
            await db.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES (?, ?)",
                ("mysterium_password", "enc:not-a-valid-fernet-token"),
            )
            await db.commit()
        finally:
            await db.close()

    asyncio.run(_write_bad_cipher())

    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "mysterium"}])),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
    ):
        snap_unreadable = asyncio.run(main._eligibility())
    assert snap_unreadable.state("mysterium") is None
    assert "mysterium" in snap_unreadable.money

    # Genuinely cleared password still permits referral signup.
    asyncio.run(database.set_config("mysterium_password", ""))
    with (
        patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "mysterium"}])),
        patch.object(main.database, "list_workers", AsyncMock(return_value=[])),
        patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        patch.object(main.database, "removed_slugs", AsyncMock(return_value=set())),
    ):
        snap_cleared = asyncio.run(main._eligibility())
    assert snap_cleared.state("mysterium") is False


def test_owner_bell_uses_one_eligibility_snapshot_for_deadlines_and_claims():
    """GET /api/collector-alerts passes its single eligibility snapshot into claims_router.bell()."""
    from fastapi.testclient import TestClient

    from app import main
    from app.routers import claims as claims_router

    unknown_snap = main.Eligibility(
        in_use=frozenset(),
        unknown=frozenset({"mysterium"}),
        all_unknown=False,
        money=frozenset({"mysterium"}),
    )
    elig_mock = AsyncMock(return_value=unknown_snap)
    with (
        patch.object(main, "_require_auth_api", return_value={"uid": 1, "u": "admin", "r": "owner"}),
        patch.object(main, "_eligibility", elig_mock),
        patch.object(main.database, "get_obligation_state", AsyncMock(return_value={})),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value={})),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router.database, "get_claim_marks", AsyncMock(return_value={})),
        patch.object(main, "_tax_reminder", AsyncMock(return_value=None)),
    ):
        client = TestClient(main.app)
        resp = client.get("/api/collector-alerts")

    assert resp.status_code == 200, resp.text
    assert elig_mock.await_count == 1


def test_forbidden_verdict_and_missing_adapter_lapse_consent_even_when_unknown():
    """Known forbidden terms or missing adapter must lapse auto-claim consent even while in-use state is unknown."""
    from app import main
    from app.routers import claims as claims_router

    stored = {"mysterium": {"auto_enabled": 1, "enabled_at": "2026-01-01T00:00:00+00:00", "login_fp": "fp"}}
    unknown_snap = main.Eligibility(
        in_use=frozenset(),
        unknown=frozenset({"mysterium"}),
        all_unknown=False,
        money=frozenset({"mysterium"}),
    )

    def _catalog_with_verdict(verdict: str):
        out = []
        for svc in claims_router.catalog.get_services():
            if svc.get("slug") == "mysterium":
                reward = dict(svc.get("daily_reward") or {})
                reward["auto_claim"] = {**(reward.get("auto_claim") or {}), "verdict": verdict}
                out.append({**svc, "daily_reward": reward})
            else:
                out.append(svc)
        return out

    # 1. Forbidden verdict lapses consent immediately even while unknown.
    lapsed_forbidden = AsyncMock(return_value=True)
    with (
        patch.object(claims_router, "_in_use", AsyncMock(return_value=unknown_snap)),
        patch.object(claims_router.catalog, "get_services", return_value=_catalog_with_verdict("forbidden")),
        patch.object(claims_router.claim_adapters, "has_adapter", return_value=True),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router.database, "get_claim_marks", AsyncMock(return_value={})),
        patch.object(claims_router, "_consent_lapsed", lapsed_forbidden),
    ):
        asyncio.run(claims_router.items())
    lapsed_forbidden.assert_awaited_once_with("mysterium", "forbidden", stored["mysterium"])

    # 2. Missing adapter lapses consent immediately even while unknown.
    lapsed_adapter = AsyncMock(return_value=True)
    with (
        patch.object(claims_router, "_in_use", AsyncMock(return_value=unknown_snap)),
        patch.object(claims_router.catalog, "get_services", return_value=_catalog_with_verdict("allowed")),
        patch.object(claims_router.claim_adapters, "has_adapter", return_value=False),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value=stored)),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router.database, "get_claim_marks", AsyncMock(return_value={})),
        patch.object(claims_router, "_consent_lapsed", lapsed_adapter),
    ):
        asyncio.run(claims_router.items())
    lapsed_adapter.assert_awaited_once_with("mysterium", "no_adapter", stored["mysterium"])


def test_disable_nonexistent_claim_returns_404():
    """PUT /api/claims/missing/auto with enabled=false must return 404 when no reward or consent exists."""
    from fastapi.testclient import TestClient

    from app import main
    from app.routers import claims as claims_router

    with (
        patch.object(claims_router.deps, "_require_owner", return_value={"uid": 1, "role": "owner"}),
        patch.object(claims_router.database, "get_claim_state", AsyncMock(return_value={})),
    ):
        client = TestClient(main.app)
        resp = client.put("/api/claims/missing/auto", json={"enabled": False})
    assert resp.status_code == 404, resp.text


def test_claim_enable_and_resume_do_not_return_404_when_post_write_lookup_fails():
    """A failed post-write _item(slug) lookup must not turn a committed enable or resume into a 404."""
    from fastapi import HTTPException
    from fastapi.testclient import TestClient

    from app import claims as claims_mod
    from app import main
    from app.routers import claims as claims_router

    sample_item = claims_mod.Item(
        slug="mysterium",
        name="MystNodes",
        what="Daily reward",
        how="Click claim",
        window="daily",
        hours=24,
        claim="manual",
        url="https://mystnodes.com",
        manual="call",
        due=True,
        state="due",
        auto={"offered": True, "enabled": False, "paused": None, "reason": ""},
    )
    paused_item = claims_mod.Item(
        slug="mysterium",
        name="MystNodes",
        what="Daily reward",
        how="Click claim",
        window="daily",
        hours=24,
        claim="manual",
        url="https://mystnodes.com",
        manual="call",
        due=True,
        state="needs_you",
        auto={
            "offered": True,
            "enabled": True,
            "paused": "captcha",
            "reason": "",
            "next_attempt_at": "2026-01-01T00:00:00+00:00",
        },
    )
    client = TestClient(main.app)

    # Enable succeeds even when post-write _item raises 404.
    with (
        patch.object(claims_router.deps, "_require_owner", return_value={"uid": 1, "role": "owner"}),
        patch.object(claims_router, "_item", AsyncMock(side_effect=[sample_item, HTTPException(status_code=404)])),
        patch.object(
            claims_router.database,
            "get_claim_state",
            AsyncMock(side_effect=[{}, {"mysterium": {"auto_enabled": 1, "paused": None}}]),
        ),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router.database, "set_claim_state", AsyncMock()),
        patch.object(claims_router.database, "add_audit_event", AsyncMock()),
    ):
        r_enable = client.put("/api/claims/mysterium/auto", json={"enabled": True})
    assert r_enable.status_code == 200, r_enable.text
    assert r_enable.json()["auto"]["enabled"] is True
    assert r_enable.json()["url"] == "", "no account link once eligibility could not be read again"

    # If the post-write _item refresh lapsed consent before raising 404, fallback reflects auto_enabled=0.
    with (
        patch.object(claims_router.deps, "_require_owner", return_value={"uid": 1, "role": "owner"}),
        patch.object(claims_router, "_item", AsyncMock(side_effect=[sample_item, HTTPException(status_code=404)])),
        patch.object(
            claims_router.database,
            "get_claim_state",
            AsyncMock(side_effect=[{}, {"mysterium": {"auto_enabled": 0, "paused": None}}]),
        ),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router.database, "set_claim_state", AsyncMock()),
        patch.object(claims_router.database, "add_audit_event", AsyncMock()),
    ):
        r_lapsed = client.put("/api/claims/mysterium/auto", json={"enabled": True})
    assert r_lapsed.status_code == 200, r_lapsed.text
    assert r_lapsed.json()["auto"]["enabled"] is False

    # Resume succeeds even when post-write _item raises 404.
    with (
        patch.object(claims_router.deps, "_require_owner", return_value={"uid": 1, "role": "owner"}),
        patch.object(claims_router, "_item", AsyncMock(side_effect=[paused_item, HTTPException(status_code=404)])),
        patch.object(
            claims_router.database,
            "get_claim_state",
            AsyncMock(return_value={"mysterium": {"auto_enabled": 1, "paused": None}}),
        ),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router, "_marks", AsyncMock(return_value={})),
        patch.object(claims_router.database, "set_claim_state", AsyncMock()),
        patch.object(claims_router.database, "add_audit_event", AsyncMock()),
    ):
        r_resume = client.post("/api/claims/mysterium/resume")
    assert r_resume.status_code == 200, r_resume.text
    assert r_resume.json()["auto"]["paused"] is None
    assert r_resume.json()["auto"]["enabled"] is True
    assert r_resume.json()["url"] == "", "no account link once eligibility could not be read again"

    # If the post-write _item refresh lapsed consent before raising 404, the resume fallback reflects auto_enabled=0.
    with (
        patch.object(claims_router.deps, "_require_owner", return_value={"uid": 1, "role": "owner"}),
        patch.object(claims_router, "_item", AsyncMock(side_effect=[paused_item, HTTPException(status_code=404)])),
        patch.object(
            claims_router.database,
            "get_claim_state",
            AsyncMock(return_value={"mysterium": {"auto_enabled": 0, "paused": None}}),
        ),
        patch.object(claims_router.database, "get_config", AsyncMock(return_value={})),
        patch.object(claims_router, "_marks", AsyncMock(return_value={})),
        patch.object(claims_router.database, "set_claim_state", AsyncMock()),
        patch.object(claims_router.database, "add_audit_event", AsyncMock()),
    ):
        r_resume_lapsed = client.post("/api/claims/mysterium/resume")
    assert r_resume_lapsed.status_code == 200, r_resume_lapsed.text
    assert r_resume_lapsed.json()["auto"]["enabled"] is False
    assert r_resume_lapsed.json()["auto"]["next_attempt_at"] is None, "no next try is shown once consent lapsed"


def test_off_account_checks_blank_field_before_unreadable_field():
    """A slug with one blank required field and one undecryptable field is off, not unknown."""
    from app import database, main

    cfg_blank_and_unreadable = database._ConfigDict({"mysterium_email": "", "mysterium_password": ""})
    cfg_blank_and_unreadable.unreadable_keys = frozenset({"mysterium_password"})
    with patch.object(main.database, "get_config", AsyncMock(return_value=cfg_blank_and_unreadable)):
        off, unreadable = asyncio.run(main._off_account({"mysterium"}))
    assert off == {"mysterium"}
    assert unreadable == set()

    # Eligibility classifies it as off (False), not unknown (None).
    snap = snapshot(deployments=["mysterium"], config=cfg_blank_and_unreadable)
    assert snap.state("mysterium") is False

    # Contrast: when the readable field is set and the other is undecryptable, it is unknown (None).
    cfg_set_and_unreadable = database._ConfigDict({"mysterium_email": "me@example.com", "mysterium_password": ""})
    cfg_set_and_unreadable.unreadable_keys = frozenset({"mysterium_password"})
    with patch.object(main.database, "get_config", AsyncMock(return_value=cfg_set_and_unreadable)):
        off2, unreadable2 = asyncio.run(main._off_account({"mysterium"}))
    assert off2 == set()
    assert unreadable2 == {"mysterium"}
    snap2 = snapshot(deployments=["mysterium"], config=cfg_set_and_unreadable)
    assert snap2.state("mysterium") is None

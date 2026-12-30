"""A provider that disables the account shows as exactly that: one card, one alert.

On 2026-10-31 IPRoyal Pawns deactivated the account. On three boxes
pawns-cli printed "user is disabled" (no newline) and exited 1, about 600
restarts each. The dashboard showed three "Degraded, container is restarting"
cards with Start buttons and a "No reading, Fix credentials" card, all for one
cause none of those buttons can fix. The collector's own login by then came
back 429, so its message no longer named the cause either.

The catalog declares the provider's refusal as an account_disabled health
signal, the worker reports the match, and the UI turns it into one
account-disabled state per service that clears by itself when the container
stays up or a balance is read.
"""

from __future__ import annotations

import asyncio
import json
import shutil
import subprocess
import time
from contextlib import asynccontextmanager
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, MagicMock, patch

import pytest
import yaml

from app import catalog, main, orchestrator
from app.collectors.base import EarningsResult
from tests.i18n_source import NODE_T, english_source

ROOT = Path(__file__).resolve().parent.parent
PAWNS_LOG = b"user is disabled" * 40  # what `docker logs` returns: no newline anywhere
SIGNALS = [
    {"pattern": "user is disabled", "means": "IPRoyal Pawns has disabled this account.", "state": "account_disabled"}
]


@pytest.fixture(autouse=True)
def _treat_account_disabled_fixture_as_active(monkeypatch):
    """These tests exercise account_disabled alerts using iproyal as a catalog fixture."""
    monkeypatch.setattr(main, "_is_dead_service", lambda _slug: False)


# --------------------------------------------------------------------------
# Catalog
# --------------------------------------------------------------------------


class TestCatalog:
    def test_pawns_declares_its_disabled_text_and_support_page(self):
        svc = catalog.get_service("iproyal")
        assert svc is not None, "iproyal.yml failed validation and was dropped"
        disabled = [s for s in svc["docker"]["health_signals"] if s.get("state") == "account_disabled"]
        assert disabled == SIGNALS
        assert svc["support_url"].startswith("https://")

    @pytest.mark.parametrize(
        "signal",
        [
            {"pattern": "(", "state": "account_disabled"},
            {"pattern": "", "state": "account_disabled"},
            {"pattern": "user is disabled", "state": "account_disabled", "window_hours": 2},
        ],
    )
    def test_a_malformed_entry_is_rejected(self, signal):
        errors = catalog._validate({"docker": {"health_signals": [signal]}}, Path("x.yml"))
        assert any("health_signals" in e for e in errors), errors

    def test_a_good_entry_passes(self):
        errors = catalog._validate({"docker": {"health_signals": SIGNALS}}, Path("x.yml"))
        assert not any("health_signals" in e for e in errors)

    def test_the_running_container_check_ignores_it(self):
        """An old refusal still in a running container's log says nothing about now."""
        from app import producer_state

        assert producer_state.match_log_signals("user is disabled", SIGNALS) == []

    def test_other_states_are_not_judged_by_the_worker(self):
        failing = [{"pattern": "user is disabled", "state": "failing"}]
        assert orchestrator.match_fatal("user is disabled", failing) is None

    @pytest.mark.parametrize("state", ["Account_Disabled", "IDLE", " failing "])
    def test_the_state_is_lowercased_once_at_load(self, state):
        entry = {"pattern": "x", "state": state}
        errors = catalog._validate({"docker": {"health_signals": [entry]}}, Path("x.yml"))
        assert not any("health_signals" in e for e in errors), errors
        assert entry["state"] == state.strip().lower()

    def test_a_mixed_case_account_disabled_is_judged_by_the_worker(self):
        entry = {"pattern": "user is disabled", "state": "Account_Disabled"}
        catalog._validate({"docker": {"health_signals": [entry]}}, Path("x.yml"))
        assert orchestrator.match_fatal("user is disabled", [entry]) == "account_disabled"

    @pytest.mark.parametrize("state", ["broken", "disabled", 3, ""])
    def test_an_unknown_state_is_rejected(self, state):
        errors = catalog._validate({"docker": {"health_signals": [{"pattern": "x", "state": state}]}}, Path("x.yml"))
        assert any("state must be one of" in e for e in errors), errors

    def test_support_url_must_be_https(self):
        assert any("support_url" in e for e in catalog._validate({"support_url": "http://x"}, Path("x.yml")))

    def test_iproyal_has_no_repeated_key(self):
        """Desktop's yaml.v3 rejects a repeated key that PyYAML silently accepts."""

        class Strict(yaml.SafeLoader):
            pass

        def mapping(loader, node, deep=False):
            keys = [loader.construct_object(k, deep=deep) for k, _ in node.value]
            assert len(keys) == len(set(keys)), keys
            return yaml.SafeLoader.construct_mapping(loader, node, deep)

        Strict.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, mapping)
        yaml.load((ROOT / "services/bandwidth/iproyal.yml").read_text(), Loader=Strict)  # noqa: S506


# --------------------------------------------------------------------------
# Worker: read the log of a crash-looping container
# --------------------------------------------------------------------------


class TestWorkerMatch:
    def test_repeated_text_with_no_newline_matches(self):
        assert orchestrator.match_fatal(PAWNS_LOG.decode(), SIGNALS) == "account_disabled"

    def test_case_is_ignored(self):
        assert orchestrator.match_fatal("ERROR: User Is Disabled", SIGNALS) == "account_disabled"

    def test_other_text_does_not_match(self):
        assert orchestrator.match_fatal("connection refused\n" * 20, SIGNALS) is None

    def test_only_the_tail_counts(self):
        """An old refusal far back in the log is not what the client says now."""
        logs = "user is disabled" + "x" * (orchestrator._FATAL_LOG_CHARS + 10)
        assert orchestrator.match_fatal(logs, SIGNALS) is None

    def test_a_bad_entry_is_skipped(self):
        bad = [{"pattern": "(", "state": "account_disabled"}, *SIGNALS]
        assert orchestrator.match_fatal("user is disabled", bad) == "account_disabled"

    def _container(self, status, logs=PAWNS_LOG, up_for=1.0, finished="2026-10-31T09:59:00.5Z"):
        started = datetime.fromtimestamp(time.time() - up_for, UTC).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
        return SimpleNamespace(
            status=status,
            name="cashpilot-iproyal",
            logs=MagicMock(return_value=logs),
            attrs={"State": {"StartedAt": started, "FinishedAt": finished}},
        )

    def _with_catalog(self):
        svc = {"slug": "iproyal", "docker": {"health_signals": SIGNALS}}
        return patch.object(orchestrator, "get_service", lambda slug: svc if slug == "iproyal" else None)

    @pytest.mark.parametrize("status", ["restarting", "exited", "dead"])
    def test_a_stopped_or_looping_container_reports_the_kind(self, status):
        with self._with_catalog():
            assert orchestrator._fatal_entry(self._container(status), "iproyal") == {
                "fatal": "account_disabled",
                "fatal_at": "2026-10-31T09:59:00.5Z",
            }

    def test_only_the_last_run_is_read(self):
        """docker logs spans every earlier run; since=StartedAt keeps the one that just ended."""
        c = self._container("restarting", up_for=30)
        with self._with_catalog():
            orchestrator._fatal_entry(c, "iproyal")
        kwargs = c.logs.call_args.kwargs
        assert kwargs["tail"] == orchestrator._FATAL_LOG_LINES
        started = orchestrator._docker_epoch(c.attrs["State"]["StartedAt"])
        assert kwargs["since"] == pytest.approx(started) and "until" not in kwargs
        assert abs(kwargs["since"] - (time.time() - 30)) < 1

    def test_a_container_that_never_finished_a_run_says_nothing(self):
        c = self._container("running", finished="0001-01-01T00:00:00Z")
        with self._with_catalog():
            assert orchestrator._fatal_entry(c, "iproyal") == {}
        c.logs.assert_not_called()

    def test_a_crash_loop_caught_while_running_is_still_refused(self):
        """A refused pawns-cli is "running" for about a second a minute; that second is not a recovery."""
        c = self._container("running", up_for=1.0)
        with self._with_catalog():
            assert orchestrator._fatal_entry(c, "iproyal")["fatal"] == "account_disabled"
        # The run before this start, not this one, is what is judged.
        kwargs = c.logs.call_args.kwargs
        assert kwargs["until"] == pytest.approx(orchestrator._docker_epoch(c.attrs["State"]["StartedAt"]))
        assert "since" not in kwargs

    def test_a_container_up_for_minutes_costs_no_log_read(self):
        c = self._container("running", up_for=orchestrator._FATAL_PROVEN_AFTER_S + 5)
        with self._with_catalog():
            assert orchestrator._fatal_entry(c, "iproyal") == {}
        c.logs.assert_not_called()

    def test_a_service_without_patterns_costs_no_log_read(self):
        c = self._container("restarting")
        with self._with_catalog():
            assert orchestrator._fatal_entry(c, "honeygain") == {}
        c.logs.assert_not_called()

    def test_an_unreadable_log_says_nothing(self):
        c = self._container("restarting")
        c.logs.side_effect = RuntimeError("daemon gone")
        with self._with_catalog():
            assert orchestrator._fatal_entry(c, "iproyal") == {}

    def test_the_ui_keeps_the_field_from_the_heartbeat(self):
        worker = {
            "id": 1,
            "name": "charlie",
            "status": "online",
            "system_info": json.dumps({"docker_available": True}),
            "containers": json.dumps(
                [
                    {
                        "slug": "iproyal",
                        "status": "restarting",
                        "fatal": "account_disabled",
                        "fatal_at": "2026-10-31T10:00:00Z",
                    }
                ]
            ),
        }
        rows = asyncio.run(main._get_all_worker_containers([worker]))
        assert rows[0]["fatal"] == "account_disabled"
        assert rows[0]["fatal_at"] == "2026-10-31T10:00:00Z"


# --------------------------------------------------------------------------
# UI server: one alert, the bell, and the way out
# --------------------------------------------------------------------------


def _status(node, wid, status="restarting", fatal="account_disabled", fatal_at="2026-10-31T10:00:00.25Z"):
    entry = {"slug": "iproyal", "name": "cashpilot-iproyal", "status": status, "_node": node, "_worker_id": wid}
    if fatal:
        entry["fatal"] = fatal
        entry["fatal_at"] = fatal_at
    return entry


THREE_BOXES = [_status("charlie", 1), _status("alpha", 2), _status("bravo", 3)]


class _Alerts:
    """The alerts table's dedupe and the config table, in memory. Both outlive a UI restart."""

    def __init__(self):
        self.rows: dict[tuple[str, str], str] = {}
        self.categories: dict[tuple[str, str], str | None] = {}
        self.pushed: list[str] = []
        self.cleared: list[tuple[str, str]] = []
        self.config: dict[str, str] = {}
        self.refusals: dict[tuple[str, str], str | None] = {}
        self.created_at: dict[tuple[str, str], str] = {}
        self.evidence: dict[tuple[str, str], str] = {}

    async def get_config(self, key=None):
        return self.config.get(key) if key else dict(self.config)

    async def set_config(self, key, value):
        self.config[key] = value

    async def record(self, kind, subject, message, *, category=None, refused_at=None, account_evidence=None, **_):
        key = (kind, subject)
        self.categories[key] = category
        self.refusals[key] = refused_at.isoformat() if refused_at else None
        self.evidence[key] = json.dumps(account_evidence)
        if key in self.rows:
            return None
        self.rows[key] = message
        self.created_at[key] = main._now_utc().isoformat()
        return len(self.rows)

    async def clear(self, kind=None, subject=None):
        self.rows.pop((kind, subject), None)
        self.refusals.pop((kind, subject), None)
        self.created_at.pop((kind, subject), None)
        self.evidence.pop((kind, subject), None)
        self.cleared.append((kind, subject))

    def run(self, statuses, *, health_check=False, clear=None):
        def spawn(coro):
            local = coro.cr_frame.f_locals  # an @i18n.owner_text wrapper holds the call in args
            self.pushed.append(local["kind"] if "kind" in local else local["args"][0])
            coro.close()

        with (
            patch.object(main.database, "record_alert", self.record),
            patch.object(main.database, "clear_alerts", clear or self.clear),
            patch.object(main.database, "get_config", self.get_config),
            patch.object(main.database, "set_config", self.set_config),
            patch.object(main, "_spawn", spawn),
        ):
            if health_check:
                with (
                    patch.object(main.database, "list_workers", AsyncMock(return_value=[])),
                    patch.object(main.database, "record_health_events", AsyncMock()),
                    patch.object(main.database, "get_alert_subjects", side_effect=self.subjects),
                    patch.object(main.database, "get_last_lifecycle_event", AsyncMock(return_value=None)),
                    patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=statuses)),
                    patch.object(main, "_missing_deployment_check", AsyncMock()),
                    patch.object(main, "_proxied_copy_check", AsyncMock()),
                    patch.object(main, "_traffic_stall_check", AsyncMock()),
                    patch.object(main, "_worker_docker_check", AsyncMock()),
                ):
                    asyncio.run(main._run_health_check())
            else:
                asyncio.run(main._account_disabled_check(statuses))

    async def subjects(self, kind):
        return {subject for alert_kind, subject in self.rows if alert_kind == kind}

    def restore(self):
        self.restart_ui()
        rows = [
            {
                "kind": kind,
                "subject": slug,
                "message": message,
                "category": self.categories[kind, slug],
                "refused_at": self.refusals.get((kind, slug)),
                "account_evidence": self.evidence.get((kind, slug)),
                "created_at": self.created_at.get((kind, slug)),
            }
            for (kind, slug), message in self.rows.items()
        ]
        with (
            patch.object(main.database, "list_alerts", AsyncMock(return_value=rows)),
            patch.object(main.database, "get_config", self.get_config),
            patch.object(main, "_proxy_cap_alerts", AsyncMock(return_value=[])),
        ):
            asyncio.run(main._warm_collector_alerts())

    def balance_read(self, at):
        """The collector read a balance at ``at``."""
        with patch.object(main.database, "set_config", self.set_config):
            asyncio.run(main._record_balance_reads({"iproyal": at, "honeygain": at}))

    def restart_ui(self):
        """What a UI restart forgets: everything in memory. The tables stay."""
        main._account_disabled.clear()
        main._balance_reads.clear()
        main._account_disabled_clear_failed.clear()
        main._collector_says_disabled.clear()
        main._disabled_by_logs.clear()
        main._account_disabled_push_sent.clear()
        main._restored_account_disabled.clear()
        main._collected_ok_last_run = set()


@pytest.fixture(autouse=True)
def _clean_state(monkeypatch):
    monkeypatch.setattr(main, "_account_disabled", {})
    monkeypatch.setattr(main, "_balance_reads", {})
    monkeypatch.setattr(main, "_account_disabled_clear_failed", set())
    monkeypatch.setattr(main, "_collector_says_disabled", {})
    monkeypatch.setattr(main, "_disabled_by_logs", {})
    monkeypatch.setattr(main, "_account_disabled_push_sent", {})
    monkeypatch.setattr(main, "_restored_account_disabled", set())
    monkeypatch.setattr(main, "_collected_ok_last_run", set())
    monkeypatch.setattr(main, "_container_first_seen_down", {})
    monkeypatch.setattr(main, "_container_down_bell", {})
    monkeypatch.setattr(
        main,
        "_collector_alerts",
        [
            {
                "kind": "collector",
                "platform": "iproyal",
                "error": "Pawns rate-limited the login — it will retry on the next run",
            },
            {"kind": "collector", "platform": "honeygain", "error": "Login failed"},
        ],
    )


class TestOneAlert:
    def test_three_looping_boxes_raise_one_alert_once(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        alerts.run(THREE_BOXES)
        assert list(alerts.rows) == [("account_disabled", "iproyal")]
        assert alerts.pushed == ["account_disabled"]
        assert "IPRoyal Pawns has disabled this account" in alerts.rows[("account_disabled", "iproyal")]

    def test_the_bell_names_the_cause_instead_of_the_symptoms(self):
        _Alerts().run(THREE_BOXES)
        mine = [a for a in main._collector_alerts if a["platform"] == "iproyal"]
        assert [a["kind"] for a in mine] == ["account_disabled"]
        # Another service's failure is untouched.
        assert any(a["platform"] == "honeygain" and a["kind"] == "collector" for a in main._collector_alerts)

    def test_the_alert_is_never_repeated_while_it_lasts(self):
        assert main._ACCOUNT_DISABLED_COOLDOWN_HOURS >= 24 * 30

    def test_the_collector_alone_can_say_it(self):
        main._collector_says_disabled = {"iproyal": None}
        alerts = _Alerts()
        alerts.run([_status("charlie", 1, status="running", fatal=None)])
        assert ("account_disabled", "iproyal") in alerts.rows

    def test_nothing_is_stopped_or_removed(self):
        stop = AsyncMock()
        with patch.object(main, "_proxy_worker_command", stop):
            _Alerts().run(THREE_BOXES)
        stop.assert_not_called()

    def test_an_explained_exit_raises_no_container_down_alert(self, monkeypatch):
        monkeypatch.setattr(main, "_container_first_seen_down", {})
        monkeypatch.setattr(main, "_container_down_bell", {})
        exited = {**_status("charlie", 1, status="exited"), "finished_at": "2026-10-01T00:00:00Z"}
        record = AsyncMock(return_value=1)
        with (
            patch.object(main.database, "record_alert", record),
            patch.object(main.database, "get_alert_subjects", AsyncMock(return_value=set())),
            patch.object(main.database, "get_last_lifecycle_event", AsyncMock(return_value=None)),
            patch.object(main, "_spawn", lambda c: c.close()),
        ):
            asyncio.run(main._container_down_check([exited]))
        record.assert_not_called()

    @pytest.mark.parametrize("source", ["log", "collector", "external", "stale_log"])
    def test_health_check_uses_the_service_level_decision(self, source):
        alerts = _Alerts()
        down = {**_status("alpha", 1, status="exited", fatal=None), "finished_at": "2026-10-01T00:00:00Z"}
        alerts.run([down], health_check=True)
        assert set(alerts.rows) == {("container", "iproyal")}
        statuses = [down]
        if source == "collector":
            main._collector_says_disabled = {"iproyal": None}
        else:
            fatal = _status("bravo", 2)
            if source == "external":
                fatal["deployed_by"] = "external"
            if source == "stale_log":
                alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
            statuses.append(fatal)

        alerts.run(statuses, health_check=True)
        if source in ("log", "collector"):
            assert set(alerts.rows) == {("account_disabled", "iproyal")}
            assert alerts.pushed == ["container", "account_disabled"]
        else:
            assert set(alerts.rows) == {("container", "iproyal")}
            assert alerts.pushed == ["container"]

    def test_a_fatal_copy_and_a_down_copy_send_only_one_push(self):
        alerts = _Alerts()
        down = {**_status("alpha", 1, status="exited", fatal=None), "finished_at": "2026-10-01T00:00:00Z"}
        alerts.run([down, _status("bravo", 2)], health_check=True)
        assert set(alerts.rows) == {("account_disabled", "iproyal")}
        assert alerts.pushed == ["account_disabled"]


class TestTheWayOut:
    def test_the_container_staying_up_clears_it(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        alerts.run(_ALL_UP)
        assert main._account_disabled == {}
        assert ("account_disabled", "iproyal") in alerts.cleared
        assert not any(a["kind"] == "account_disabled" for a in main._collector_alerts)

    def test_a_balance_read_clears_it_even_with_an_old_log(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        main._collected_ok_last_run = {"iproyal"}
        alerts.run(THREE_BOXES)  # the stopped containers still end on the old refusal
        assert main._account_disabled == {}

    def test_no_heartbeat_data_keeps_what_was_known(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        alerts.run([])
        assert "iproyal" in main._account_disabled
        assert alerts.pushed == ["account_disabled"]

    def test_a_partial_heartbeat_keeps_only_missing_managed_evidence(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        alerts.run([{"slug": "honeygain", "status": "running"}])
        assert "iproyal" in main._account_disabled
        alerts.run([{**_status("alpha", 1, status="running", fatal=None), "deployed_by": "external"}])
        assert "iproyal" in main._account_disabled
        alerts.run(_ALL_UP)
        assert "iproyal" not in main._account_disabled
        assert alerts.pushed == ["account_disabled"]

    def test_a_crash_loop_seen_mid_run_is_not_a_recovery(self):
        """Finding: a heartbeat in the second pawns-cli runs looked like recovery, cleared, and pushed again.

        The statuses come from the worker's own _fatal_entry, so this pins the
        two halves together: running looping running looping, one push, no clear.
        """
        svc = {"slug": "iproyal", "docker": {"health_signals": SIGNALS}}

        def heartbeat(status, up_for):
            started = datetime.fromtimestamp(time.time() - up_for, UTC).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
            c = SimpleNamespace(
                status=status,
                name="cashpilot-iproyal",
                logs=MagicMock(return_value=PAWNS_LOG),
                attrs={"State": {"StartedAt": started, "FinishedAt": "2026-10-31T10:00:00Z"}},
            )
            with patch.object(orchestrator, "get_service", lambda slug: svc if slug == "iproyal" else None):
                fatal = orchestrator._fatal_entry(c, "iproyal")
            return [{"slug": "iproyal", "name": "cashpilot-iproyal", "status": status, **fatal}]

        alerts = _Alerts()
        for status, up_for in [("restarting", 30), ("running", 0.8), ("restarting", 5), ("running", 1.5)]:
            alerts.run(heartbeat(status, up_for))
        assert alerts.pushed == ["account_disabled"]
        assert ("account_disabled", "iproyal") not in alerts.cleared
        assert "iproyal" in main._account_disabled
        # The real way out still works: up for minutes, no log read, cleared.
        alerts.run(heartbeat("running", orchestrator._FATAL_PROVEN_AFTER_S + 60))
        assert "iproyal" not in main._account_disabled

    def test_a_restored_account_stays_cleared_across_a_restart_and_a_429(self):
        """Finding: stopped copies keep the old refusal; a later 429 or restart raised it and pushed again."""
        alerts = _Alerts()
        stopped = [_status(n, w, status="exited", fatal_at="2026-10-31T10:00:00Z") for n, w in (("a", 1), ("b", 2))]
        alerts.run(stopped)
        assert alerts.pushed == ["account_disabled"]
        # The account is restored; the next collection reads a balance.
        alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
        main._collected_ok_last_run = {"iproyal"}
        alerts.run(stopped)
        assert "iproyal" not in main._account_disabled
        # An hour later Pawns answers 429: no balance this run.
        main._collected_ok_last_run = set()
        alerts.run(stopped)
        # And the UI restarts.
        alerts.restart_ui()
        alerts.run(stopped)
        assert "iproyal" not in main._account_disabled
        assert alerts.pushed == ["account_disabled"]
        assert ("account_disabled", "iproyal") not in alerts.rows

    @pytest.mark.parametrize("restart", [False, True])
    def test_a_refusal_after_the_last_balance_read_still_counts(self, restart):
        """Control: the stamp only hides refusals older than it."""
        alerts = _Alerts()
        alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
        main._collected_ok_last_run = {"iproyal"}
        if restart:
            alerts.restart_ui()
        alerts.run([_status("a", 1, status="exited", fatal_at="2026-11-03T00:00:00Z")])
        assert "iproyal" in main._account_disabled
        assert alerts.pushed == ["account_disabled"]

    def test_an_older_worker_refusal_does_not_replace_a_newer_cached_one(self):
        alerts = _Alerts()
        alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
        main._collected_ok_last_run = {"iproyal"}
        alerts.run([_status("alpha", 1, status="exited", fatal_at="2026-11-02T10:00:00Z")])
        alerts.run([_status("bravo", 2, status="exited", fatal_at="2026-11-02T08:00:00Z")])
        assert ("account_disabled", "iproyal") in alerts.rows
        alerts.run(_UP)
        assert ("account_disabled", "iproyal") not in alerts.rows

    def test_a_healthy_worker_cannot_clear_a_missing_workers_refusal(self):
        alerts = _Alerts()
        alerts.balance_read(datetime(2026, 11, 2, 9, tzinfo=UTC))
        alerts.run([_status("alpha", 1, status="exited", fatal_at="2026-11-02T10:00:00Z")])
        alerts.run([_status("bravo", 2, status="running", fatal=None)])
        assert ("account_disabled", "iproyal") in alerts.rows
        alerts.run(_UP)  # the worker that reported the refusal recovered
        assert ("account_disabled", "iproyal") not in alerts.rows
        assert alerts.pushed == ["account_disabled"]

    @pytest.mark.parametrize("other_copies", [[], [_status("bravo", 2, status="exited")]])
    @pytest.mark.parametrize("restart", [False, True])
    def test_a_missed_heartbeat_keeps_a_renewing_refusal_after_a_balance_read(self, other_copies, restart):
        """A box that misses heartbeats mid-loop is not a recovery; its return must not push again."""

        def looping(at):
            return [_status("alpha", 1, fatal_at=at.strftime("%Y-%m-%dT%H:%M:%S.%fZ"))]

        now = datetime.now(UTC)
        alerts = _Alerts()
        alerts.run(looping(now - timedelta(seconds=10)))
        alerts.balance_read(now)
        main._collected_ok_last_run = {"iproyal"}
        alerts.run(looping(now - timedelta(seconds=5)))
        assert "iproyal" in main._account_disabled
        if restart:
            alerts.restore()
        alerts.run(other_copies)
        assert ("account_disabled", "iproyal") not in alerts.cleared
        alerts.run(looping(now + timedelta(seconds=5)))
        assert alerts.pushed == ["account_disabled"]
        # The box comes back up for good: that is the recovery.
        alerts.run([_status("alpha", 1, status="running", fatal=None)])
        assert "iproyal" not in main._account_disabled

    def test_a_restart_keeps_the_latest_known_refusal_time(self):
        alerts = _Alerts()
        alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
        main._collected_ok_last_run = {"iproyal"}
        alerts.run([_status("alpha", 1, status="exited", fatal_at="2026-11-02T10:00:00Z")])
        assert ("account_disabled", "iproyal") in alerts.rows
        alerts.restore()
        alerts.run([_status("bravo", 2, status="exited", fatal_at="2026-11-02T08:00:00Z")])
        assert ("account_disabled", "iproyal") in alerts.rows
        assert alerts.pushed == ["account_disabled"]
        alerts.run(_UP)
        assert ("account_disabled", "iproyal") not in alerts.rows
        # Recovery forgets the time, so a later untimed episode cannot inherit it.
        alerts.run([_status("alpha", 1, status="exited", fatal_at=None)])
        assert alerts.refusals["account_disabled", "iproyal"] is None

    def test_a_failed_refusal_time_write_is_retried_for_the_same_refusal(self):
        alerts = _Alerts()
        alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
        alerts.run([_status("bravo", 2, status="exited", fatal_at=None)])
        known_refusal = [_status("alpha", 1, status="exited", fatal_at="2026-11-02T10:00:00Z")]
        record = alerts.record
        alerts.record = AsyncMock(side_effect=RuntimeError("database locked"))
        alerts.run(known_refusal)
        alerts.record = record
        alerts.run(known_refusal)
        alerts.restore()
        alerts.run([_status("bravo", 2, status="exited", fatal_at="2026-11-02T08:00:00Z")])
        assert ("account_disabled", "iproyal") in alerts.rows

    def test_a_restored_untimed_refusal_does_not_override_a_known_old_refusal(self):
        alerts = _Alerts()
        alerts.run([_status("alpha", 1, status="exited", fatal_at=None)])
        alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
        alerts.restore()
        alerts.run([_status("alpha", 1, status="exited", fatal_at="2026-11-02T08:00:00Z")])
        assert ("account_disabled", "iproyal") not in alerts.rows

    def test_a_failed_balance_stamp_write_does_not_hide_a_newer_refusal(self):
        alerts = _Alerts()
        read_at = datetime(2026, 11, 2, 9, 0, tzinfo=UTC)
        with patch.object(main.database, "set_config", AsyncMock(side_effect=RuntimeError("database locked"))):
            asyncio.run(main._record_balance_reads({"iproyal": read_at}))
        main._collected_ok_last_run = {"iproyal"}
        alerts.run([_status("alpha", 1, status="exited", fatal_at="2026-11-02T08:00:00Z")])
        assert ("account_disabled", "iproyal") not in alerts.rows
        alerts.run([_status("alpha", 1, status="exited", fatal_at="2026-11-02T10:00:00Z")])
        assert ("account_disabled", "iproyal") in alerts.rows

    def test_a_failed_account_alert_write_keeps_the_existing_container_alert(self):
        alerts = _Alerts()
        down = {**_status("alpha", 1, status="exited", fatal=None), "finished_at": "2026-10-01T00:00:00Z"}
        alerts.run([down], health_check=True)
        record = alerts.record

        async def refuse_account_only(kind, subject, message, **kwargs):
            if kind == "account_disabled":
                raise RuntimeError("database locked")
            return await record(kind, subject, message, **kwargs)

        alerts.record = refuse_account_only
        alerts.run([down, _status("bravo", 2)], health_check=True)
        assert ("container", "iproyal") in alerts.rows
        assert "iproyal" not in main._account_disabled

    def test_restart_does_not_restore_a_collector_refusal_older_than_a_saved_read(self):
        alerts = _Alerts()
        key = ("account_disabled", "iproyal")
        alerts.rows[key] = "Account disabled."
        alerts.categories[key] = "collector"
        alerts.created_at[key] = "2026-10-31 10:00:00"
        alerts.balance_read(datetime(2026, 10, 31, 11, tzinfo=UTC))
        alerts.restore()
        assert "iproyal" not in main._account_disabled
        assert "iproyal" in main._account_disabled_clear_failed
        alerts.run(_UP, clear=AsyncMock(side_effect=RuntimeError("database locked")))
        assert key in alerts.rows
        assert "iproyal" in main._account_disabled_clear_failed
        alerts.run(_UP)
        assert key not in alerts.rows
        assert "iproyal" not in main._account_disabled_clear_failed

    @pytest.mark.parametrize("refusal_after_read", [False, True])
    def test_restart_compares_the_collector_observation_to_the_saved_read(self, refusal_after_read):
        alerts = _Alerts()
        key = ("account_disabled", "iproyal")
        read_at = datetime(2026, 11, 2, 10, tzinfo=UTC)
        refusal = read_at + timedelta(minutes=1 if refusal_after_read else -60)
        record = alerts.record
        alerts.record = AsyncMock(side_effect=RuntimeError("database locked"))
        _collect("IPRoyal Pawns: account disabled", alerts, _UP, observed_at=refusal)
        alerts.record = record
        with patch.object(main, "_now_utc", return_value=read_at + timedelta(minutes=2)):
            alerts.run(_UP)  # a retry inserts the row after the actual refusal
        assert key in alerts.rows
        alerts.balance_read(read_at)
        alerts.restore()
        alerts.run(_UP)
        assert (key in alerts.rows) is refusal_after_read

    def test_restart_keeps_newer_worker_evidence_alongside_a_stale_collector_refusal(self):
        alerts = _Alerts()
        key = ("account_disabled", "iproyal")
        _collect(
            "IPRoyal Pawns: account disabled",
            alerts,
            [_status("alpha", 1, status="exited", fatal_at="2026-11-02T09:31:00Z")],
            observed_at=datetime(2026, 11, 2, 9, tzinfo=UTC),
        )
        assert alerts.categories[key] == "collector"
        alerts.balance_read(datetime(2026, 11, 2, 9, 30, tzinfo=UTC))
        alerts.restore()
        alerts.run([_status("bravo", 2, status="running", fatal=None)])
        assert alerts.categories[key] == "log"
        assert alerts.pushed == ["account_disabled"]
        alerts.run(_UP)
        assert key not in alerts.rows

    @pytest.mark.asyncio
    async def test_an_accepted_push_retries_only_acknowledgement(self):
        sent = AsyncMock(return_value=True)
        ack = AsyncMock(side_effect=[RuntimeError("database locked"), None])
        with (
            patch.object(main, "_push_alert", sent),
            patch.object(main.database, "alert_push_pending", AsyncMock(return_value=True)),
            patch.object(main.database, "acknowledge_alert_push", ack),
        ):
            with pytest.raises(RuntimeError, match="database locked"):
                await main._push_account_disabled_alert("account_disabled", "iproyal", "title", "body", 1)
            await main._push_account_disabled_alert("account_disabled", "iproyal", "title", "body", 1)
        sent.assert_awaited_once()
        assert ack.await_count == 2

    @pytest.mark.asyncio
    async def test_an_unaccepted_push_is_sent_again(self):
        sent = AsyncMock(side_effect=[False, True])
        ack = AsyncMock()
        with (
            patch.object(main, "_push_alert", sent),
            patch.object(main.database, "alert_push_pending", AsyncMock(return_value=True)),
            patch.object(main.database, "acknowledge_alert_push", ack),
        ):
            await main._push_account_disabled_alert("account_disabled", "iproyal", "title", "body", 1)
            await main._push_account_disabled_alert("account_disabled", "iproyal", "title", "body", 1)
        assert sent.await_count == 2
        ack.assert_awaited_once_with(1)

    def test_only_services_that_declare_the_signal_get_a_stamp(self):
        alerts = _Alerts()
        alerts.balance_read(datetime(2026, 11, 2, 9, 0, tzinfo=UTC))
        assert list(alerts.config) == [main._BALANCE_READ_KEY + "iproyal"]

    def test_a_restored_alert_survives_a_check_without_heartbeat_data(self):
        """After a UI restart the stored alert comes back, and a check with no data keeps it."""
        row = {
            "id": 1,
            "kind": "account_disabled",
            "subject": "iproyal",
            "message": "IPRoyal Pawns has disabled this account.",
            "category": None,
            "created_at": "2026-10-31 10:00:00",
        }
        with patch.object(main.database, "list_alerts", AsyncMock(return_value=[row])):
            asyncio.run(main._warm_collector_alerts())
        assert "iproyal" in main._account_disabled
        alerts = _Alerts()
        alerts.run([])
        assert "iproyal" in main._account_disabled
        assert ("account_disabled", "iproyal") not in alerts.cleared

    def test_it_alerts_again_after_a_recovery(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        alerts.run(_ALL_UP)
        alerts.run(THREE_BOXES)
        assert alerts.pushed == ["account_disabled", "account_disabled"]

    def test_a_failed_clear_retries_before_the_next_episode(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        alerts.run(_ALL_UP, clear=AsyncMock(side_effect=RuntimeError("database locked")))
        assert "iproyal" in main._account_disabled
        assert ("account_disabled", "iproyal") in alerts.rows
        alerts.run(_ALL_UP)
        assert ("account_disabled", "iproyal") not in alerts.rows
        alerts.run(THREE_BOXES)
        assert alerts.pushed == ["account_disabled", "account_disabled"]

    def test_a_failed_clear_keeps_the_bell_in_sync_until_the_retry(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        down = {**_status("alpha", 1, status="exited", fatal=None), "finished_at": "2026-10-01T00:00:00Z"}
        fleet = [down, *_ALL_UP[1:]]
        alerts.run(fleet, health_check=True, clear=AsyncMock(side_effect=RuntimeError("database locked")))
        assert {alert["kind"] for alert in main._collector_alerts if alert["platform"] == "iproyal"} == {
            "account_disabled"
        }
        assert alerts.pushed == ["account_disabled"]
        row = _deployed(main._collector_alerts, main._account_disabled, [down])
        assert row["account_disabled"] is True
        alerts.run(fleet, health_check=True)
        assert set(alerts.rows) == {("container", "iproyal")}


def _deployed(collector_alerts, account_disabled, containers, read_at=None):
    worker = {
        "id": 1,
        "name": "charlie",
        "status": "online",
        "system_info": json.dumps({"docker_available": True}),
        "containers": json.dumps(containers),
        "apps": "[]",
    }
    owner = {"uid": 1, "u": "owner", "r": "owner"}

    @asynccontextmanager
    async def _noop_lifespan(app):
        yield

    from fastapi.testclient import TestClient

    with (
        patch.object(main.app.router, "lifespan_context", _noop_lifespan),
        patch.object(main, "_collector_alerts", collector_alerts),
        patch.object(main, "_account_disabled", account_disabled),
        patch("app.main.auth.get_current_user", return_value=owner),
        patch("app.main.database.list_workers", new_callable=AsyncMock, return_value=[worker]),
        patch("app.main.database.get_earnings_summary", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_health_scores", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_custom_images", new_callable=AsyncMock, return_value={}),
        patch("app.main.database.get_config", AsyncMock(side_effect=lambda key=None: read_at if key else {})),
        TestClient(main.app, raise_server_exceptions=False) as client,
    ):
        resp = client.get("/api/services/deployed")
    assert resp.status_code == 200, resp.text
    return resp.json()[0]


class TestDashboardRow:
    def test_a_disabled_account_is_not_a_credentials_problem(self):
        row = _deployed(
            [{"kind": "collector", "platform": "iproyal", "error": "rate-limited"}],
            {"iproyal": "disabled"},
            [_status("alpha", 1)],
        )
        assert row["account_disabled"] is True
        assert row["collector_disconnected"] is False
        assert row["support_url"].startswith("https://")
        assert row["instance_details"][0]["fatal"] == "account_disabled"

    def test_the_control_a_plain_collector_failure_still_asks_for_credentials(self):
        row = _deployed([{"kind": "collector", "platform": "iproyal", "error": "Login failed"}], {}, _UP)
        assert row["account_disabled"] is False
        assert row["collector_disconnected"] is True

    @pytest.mark.parametrize("fatal_at, disabled", [("2026-11-02T09:00:00.5Z", True), ("2026-11-02T08:00:00Z", False)])
    def test_a_fresh_managed_refusal_uses_the_balance_timestamp(self, fatal_at, disabled):
        main._collected_ok_last_run = {"iproyal"}
        row = _deployed(
            [{"kind": "collector", "platform": "iproyal", "error": "rate-limited"}],
            {},
            [_status("alpha", 1, fatal_at=fatal_at)],
            read_at="2026-11-02T09:00:00.100000+00:00",
        )
        assert row["account_disabled"] is disabled
        assert row["collector_disconnected"] is (not disabled)
        assert main._account_disabled == {}


# --------------------------------------------------------------------------
# Dashboard: the attention list, run in node against the real app.js
# --------------------------------------------------------------------------

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
const polling = src.slice(src.indexOf('  const _pollMarkup'), src.indexOf('  function sanitizeHint('));
const account = src.slice(src.indexOf('  function hasReferral('), src.indexOf('\n  }\n', src.indexOf('  function accountLink(')) + 4);
const from = src.indexOf('  function instanceState(status) {');
const to = src.indexOf('  // Action-button icons');
if (from < 0 || to <= from) { console.log(JSON.stringify({error: 'block moved'})); process.exit(0); }
const escapeHtml = s => String(s).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'})[c]);
const els = {};
const document = { getElementById: id => (els[id] = els[id] || { innerHTML: '', classList: { toggle() {} } }) };
const api = async (url) => url === '/api/credentials/health'
  ? [{ service: 'iproyal', name: 'IPRoyal Pawns', status: 'likely_expired' }]
  : { alerts: [] };
const fmtTimestamp = () => ({ text: '' });
const _isOwner = true, _canWrite = true;
let _attentionSeq = 0;
const run = new Function('escapeHtml', 'document', 'api', 'fmtTimestamp', '_isOwner', '_canWrite', '_attentionSeq',
  `${account}${polling}${src.slice(from, to)}; return renderAttention;`)(escapeHtml, document, api, fmtTimestamp, _isOwner, _canWrite, _attentionSeq);
const svc = JSON.parse(process.argv[process.argv.length - 1]);
run([svc], [{ id: 1, name: 'charlie', status: 'online' }]).then(() => {
  const html = els['attention-list'].innerHTML;
  const tags = [...html.matchAll(/class="attn-tag">([^<]*)</g)].map(m => m[1]);
  console.log(JSON.stringify({ tags, html }));
});
"""


def _attention(svc: dict) -> dict:
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(ROOT / "app/static/js/app.js"), json.dumps(svc)],
        capture_output=True,
        text=True,
        check=True,
    )
    result = json.loads(out.stdout)
    assert "error" not in result, result
    return result


def _pawns(account_disabled: bool) -> dict:
    return {
        "slug": "iproyal",
        "name": "IPRoyal Pawns",
        "account_disabled": account_disabled,
        "collector_disconnected": True,
        "support_url": "https://pawns.app/contact-us/",
        "unstable": True,
        "crashes_7d": 600,
        "instance_details": [
            {
                "node": n,
                "worker_id": w,
                "status": "restarting",
                "has_docker": True,
                "can_command": True,
                "container_name": "cashpilot-iproyal",
                "fatal": "account_disabled",
            }
            for n, w in (("charlie", 1), ("alpha", 2), ("bravo", 3))
        ],
    }


class TestAttentionList:
    def test_one_card_says_the_account_is_disabled(self):
        result = _attention(_pawns(account_disabled=True))
        assert result["tags"] == ["Account disabled"]
        html = result["html"]
        assert "Restarting will not help" in html
        assert 'data-action="stopEverywhere"' in html
        assert "https://pawns.app/contact-us/" in html
        for wrong in ("Fix credentials", "startService", "Degraded", "Renew"):
            assert wrong not in html, wrong

    def test_the_control_without_the_flag_shows_the_old_cards(self):
        """Proves the harness can see the cards it says are gone."""
        tags = _attention(_pawns(account_disabled=False))["tags"]
        assert tags.count("Degraded") == 3
        assert "No reading" in tags

    def test_no_last_figure_is_promised_when_none_was_ever_read(self):
        svc = _pawns(account_disabled=False)
        shown = _attention({**svc, "balance_known": True})["html"]
        assert "The figure shown is the last one it read" in shown
        never = _attention({**svc, "balance_known": False})["html"]
        assert "the last one it read" not in never
        assert "read this balance — check the earnings-tracking credentials" in never

    def test_stopped_everywhere_offers_no_stop(self):
        svc = _pawns(account_disabled=True)
        for inst in svc["instance_details"]:
            inst["status"] = "exited"
        html = _attention(svc)["html"]
        assert "stopEverywhere" not in html
        assert "Account disabled" in html

    def test_stop_everywhere_is_wired(self):
        src = english_source("app/static/js/app.js")
        assert "    stopEverywhere,\n" in src


# --------------------------------------------------------------------------
# The collection loop: the collector's own "account disabled"
# --------------------------------------------------------------------------


def _collect(
    error: str | None, alerts: _Alerts, fleet: list[dict], deployed=("iproyal",), *, observed_at=None
) -> list[tuple]:
    """Run _run_collection once with one Pawns result; return every record_alert call."""
    result = (
        EarningsResult(platform="iproyal", balance=0.0, error=error)
        if error
        else EarningsResult(platform="iproyal", balance=1.5)
    )
    if observed_at is not None:
        result.observed_at = observed_at
    calls: list[tuple] = []

    async def record(kind, subject, message, **kw):
        calls.append((kind, subject))
        return await alerts.record(kind, subject, message, **kw)

    def spawn(coro):
        local = coro.cr_frame.f_locals if coro.cr_frame else {}
        alerts.pushed.append(local.get("kind") or (local.get("args") or ["push"])[0])
        coro.close()

    async def run():
        with (
            patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": s} for s in deployed])),
            patch.object(main.database, "get_config", alerts.get_config),
            patch.object(main.database, "set_config", alerts.set_config),
            patch.object(main.database, "upsert_earnings", AsyncMock()),
            # A simulated login failure must not persist as the suite's last collection.
            patch.object(main.database, "record_collection_attempt", AsyncMock()),
            patch.object(main.database, "record_alert", record),
            patch.object(main.database, "clear_alerts", alerts.clear),
            patch.object(main.database, "list_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
            patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
            patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_offline_worker_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=fleet)),
            patch.object(main, "_collect_bounded", AsyncMock(return_value=result)),
            # A removed service has no deployment, so no collector runs for it.
            patch(
                "app.collectors.make_collectors",
                lambda deployments, config: [SimpleNamespace(platform="iproyal")] if deployments else [],
            ),
            patch("app.collectors._close_stale", AsyncMock()),
            patch.object(main, "_spawn", spawn),
        ):
            await main._run_collection()

    asyncio.run(run())
    return calls


# A box whose container is up and says nothing: only the collector can speak.
_UP = [_status("charlie", 1, status="running", fatal=None)]
_ALL_UP = [_status(n, w, status="running", fatal=None) for n, w in (("charlie", 1), ("alpha", 2), ("bravo", 3))]


class TestKeyedReadingSkip:
    """A reading dropped because its account setting is missing or changed leaves a log line."""

    def _run(self, caplog, keyed):
        key = (lambda slug: "iproyal_email" if slug == "iproyal" else None) if keyed else (lambda slug: None)
        with (
            patch.object(catalog, "payout_account_key", key),
            patch.object(main.database, "payout_account", AsyncMock(return_value=None)),
            caplog.at_level("INFO", logger=main.logger.name),
        ):
            _collect(None, _Alerts(), _UP)
        return [r for r in caplog.records if "Skipped the iproyal reading" in r.getMessage()]

    def test_the_skip_is_logged_without_the_account(self, caplog):
        records = self._run(caplog, keyed=True)
        assert len(records) == 1
        assert "@" not in records[0].getMessage()

    def test_an_unkeyed_reading_is_not_skipped(self, caplog):
        assert self._run(caplog, keyed=False) == []


class TestCollectorSaysDisabled:
    def test_a_balance_read_does_not_rearm_an_active_crash_loop(self, monkeypatch):
        alerts = _Alerts()
        first = datetime(2026, 11, 2, 9, 0, tzinfo=UTC)
        alerts.run([_status("alpha", 1, fatal_at=first.isoformat())])
        for hour in (1, 2):
            balance_at = first + timedelta(hours=hour)
            monkeypatch.setattr(main, "_now_utc", lambda at=balance_at: at)
            before = _status("alpha", 1, fatal_at=(balance_at - timedelta(seconds=30)).isoformat())
            _collect(None, alerts, [before], observed_at=balance_at)
            after = _status("alpha", 1, fatal_at=(balance_at + timedelta(seconds=30)).isoformat())
            alerts.run([after])
        assert alerts.pushed == ["account_disabled"]
        alerts.run(_UP)
        assert ("account_disabled", "iproyal") not in alerts.rows

    def test_a_restored_log_refusal_can_recover_with_a_broken_collector(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        alerts.restore()
        alerts.run(_ALL_UP)
        assert ("account_disabled", "iproyal") not in alerts.rows
        _collect("Login failed: wrong password", alerts, _UP)
        assert alerts.pushed == ["account_disabled", "collector"]

    def test_a_refusal_after_the_balance_but_before_collection_ends_still_counts(self):
        alerts = _Alerts()
        _collect(
            None,
            alerts,
            [_status("alpha", 1, fatal_at="2026-11-02T09:10:00Z")],
            observed_at=datetime(2026, 11, 2, 9, 0, tzinfo=UTC),
        )
        assert set(alerts.rows) == {("account_disabled", "iproyal")}
        assert alerts.pushed == ["account_disabled"]

    def test_a_restored_collector_refusal_survives_until_the_collector_can_confirm(self):
        alerts = _Alerts()
        _collect("IPRoyal Pawns: account disabled", alerts, _UP)
        alerts.restore()
        alerts.run(_UP)
        assert ("account_disabled", "iproyal") in alerts.rows
        _collect("Pawns rate-limited the login (429 Too Many Requests)", alerts, _UP)
        _collect("IPRoyal Pawns: account disabled", alerts, _UP)
        assert alerts.pushed == ["account_disabled"]
        _collect(None, alerts, _UP)
        assert ("account_disabled", "iproyal") not in alerts.rows

    def test_a_balance_retires_cached_log_evidence_while_workers_are_offline(self):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        _collect(None, alerts, [])
        assert ("account_disabled", "iproyal") not in alerts.rows
        _collect("Pawns rate-limited the login (429 Too Many Requests)", alerts, [])
        assert ("account_disabled", "iproyal") not in alerts.rows
        assert alerts.pushed.count("account_disabled") == 1

    @pytest.mark.parametrize("restart", [False, True])
    def test_removing_the_deployment_also_prunes_retained_heartbeat_evidence(self, restart):
        alerts = _Alerts()
        alerts.run(THREE_BOXES)
        if restart:
            alerts.restore()
        _collect(None, alerts, [], deployed=())
        assert ("account_disabled", "iproyal") not in alerts.rows
        assert "iproyal" not in main._account_disabled

    def test_a_later_rate_limit_keeps_it_disabled(self):
        """Pawns answers 429 after the first refusal; that says nothing new."""
        alerts = _Alerts()
        _collect("IPRoyal Pawns: account disabled", alerts, _UP)
        assert "iproyal" in main._account_disabled
        _collect("Pawns rate-limited the login (429 Too Many Requests)", alerts, _UP)
        assert "iproyal" in main._collector_says_disabled
        assert "iproyal" in main._account_disabled
        assert ("account_disabled", "iproyal") not in alerts.cleared

    def test_a_balance_read_ends_it(self):
        alerts = _Alerts()
        _collect("IPRoyal Pawns: account disabled", alerts, _UP)
        _collect(None, alerts, _UP)
        assert "iproyal" not in main._collector_says_disabled
        assert "iproyal" not in main._account_disabled

    def test_a_removed_service_leaves_the_bell(self):
        """Nothing reads a removed service's balance, so the deployments end its disabled state."""
        alerts = _Alerts()
        _collect("IPRoyal Pawns: account disabled", alerts, _UP)
        assert any(a["kind"] == "account_disabled" for a in main._collector_alerts)
        # The user removed Pawns; the next rebuild sees no deployment and no container.
        _collect(None, alerts, [], deployed=())
        assert "iproyal" not in main._collector_says_disabled
        assert "iproyal" not in main._account_disabled
        assert not any(a["kind"] == "account_disabled" for a in main._collector_alerts)
        assert ("account_disabled", "iproyal") in alerts.cleared

    def test_no_collector_failed_push_beside_the_disabled_alert(self):
        """The credentials are fine; a "collector failed" push would point at them."""
        alerts = _Alerts()
        calls = _collect("IPRoyal Pawns: account disabled", alerts, _UP)
        calls += _collect("Pawns rate-limited the login (429 Too Many Requests)", alerts, _UP)
        assert ("collector", "iproyal") not in calls
        assert alerts.pushed == ["account_disabled"]

    def test_the_control_a_plain_failure_still_pushes(self):
        """Proves the harness sees a collector push when one is made."""
        alerts = _Alerts()
        calls = _collect("Login failed: 401", alerts, _UP)
        assert ("collector", "iproyal") in calls
        assert alerts.pushed == ["collector"]

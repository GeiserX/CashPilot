"""CashPilot-qul: a correct balance was thrown away and reported as a failure.

``EarningsResult.error`` was doing two jobs — "this collection failed" and "this
succeeded, with a caveat" — and ``_run_collection`` stores a balance only in the
``else`` branch of ``if result.error:``.

Bytelixir's API fallback returns a real, valid withdrawable balance together
with an informational note ("Withdrawable balance only (HTML scrape failed,
using API fallback)"). Because that note went in ``error``, the balance was
discarded, no earnings row was written, and the user was told the collector had
failed — with an "Update credentials" button whose credentials were fine.

A caveat now has its own field. The reading is stored like any other, and the
note is surfaced as a `notice`, which the bell renders as a note rather than a
fault: the same reasoning already written for payouts, where the warning
triangle and the Update button "would tell the user something is broken at the
exact moment they got paid".
"""

from __future__ import annotations

import re
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest

ROOT = Path(__file__).resolve().parents[1]
APP_JS = ROOT / "app" / "static" / "js" / "app.js"


def without_comments(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return "\n".join(re.sub(r"(^|\s)//.*$", "", line) for line in text.splitlines())


class TestACaveatIsNotAFailure:
    def test_the_result_type_can_hold_one(self):
        from app.collectors.base import EarningsResult

        result = EarningsResult(platform="bytelixir", balance=1.5, warning="partial")
        assert result.warning == "partial"
        assert result.error is None, "a caveat must not present as a failure"

    def test_a_plain_result_carries_neither(self):
        """The control: the new field must not appear on ordinary readings."""
        from app.collectors.base import EarningsResult

        result = EarningsResult(platform="honeygain", balance=3.0)
        assert result.warning is None
        assert result.error is None

    def test_bytelixirs_fallback_no_longer_reports_an_error(self):
        source = (ROOT / "app" / "collectors" / "bytelixir.py").read_text(encoding="utf-8")
        assert 'error="Withdrawable balance only' not in source, "the fallback still reports a failure"
        assert 'warning="Withdrawable balance only' in source

    def test_a_real_bytelixir_failure_is_still_an_error(self):
        """The control: this must not turn genuine failures into notes.

        An expired session is the common Bytelixir failure and needs the exact
        "Update credentials" affordance a notice deliberately withholds.
        """
        source = (ROOT / "app" / "collectors" / "bytelixir.py").read_text(encoding="utf-8")
        assert 'error="Session expired' in source


class TestTheBalanceIsStoredAndTheNoteIsShown:
    async def _collect(self, result):
        """Drive the part of _run_collection that decides store-or-alert."""
        from app import main
        from app.collectors.base import EarningsResult

        assert isinstance(result, EarningsResult)
        stored: list[dict] = []
        alerts: list[dict] = []

        async def fake_upsert(**kwargs):
            stored.append(kwargs)

        with (
            patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "bytelixir"}])),
            patch.object(main.database, "get_config", AsyncMock(return_value={})),
            patch.object(main.database, "upsert_earnings", AsyncMock(side_effect=fake_upsert)),
            patch.object(main.database, "record_alert", AsyncMock(return_value=False)),
            patch.object(main.database, "list_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
            patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
            patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_collect_bounded", AsyncMock(return_value=result)),
            patch("app.collectors.make_collectors", lambda deployments, config: [object()]),
            patch("app.collectors._close_stale", AsyncMock()),
            patch.object(main, "_spawn", lambda coro: coro.close()),
        ):
            await main._run_collection()
            alerts = list(main._collector_alerts)
        return stored, alerts

    @pytest.mark.asyncio
    async def test_a_reading_with_a_caveat_is_stored(self):
        from app.collectors.base import EarningsResult

        stored, _ = await self._collect(
            EarningsResult(platform="bytelixir", balance=1.2345, currency="USD", warning="partial figure")
        )
        assert stored, "the balance was discarded again"
        assert stored[0]["balance"] == pytest.approx(1.2345)

    @pytest.mark.asyncio
    async def test_the_caveat_is_surfaced_as_a_notice(self):
        from app.collectors.base import EarningsResult

        _, alerts = await self._collect(EarningsResult(platform="bytelixir", balance=1.2345, warning="partial figure"))
        notices = [a for a in alerts if a.get("kind") == "notice"]
        assert len(notices) == 1
        assert notices[0]["platform"] == "bytelixir"
        assert "partial figure" in notices[0]["error"]

    @pytest.mark.asyncio
    async def test_it_is_not_reported_as_a_collector_failure(self):
        from app.collectors.base import EarningsResult

        _, alerts = await self._collect(EarningsResult(platform="bytelixir", balance=1.2345, warning="partial figure"))
        assert not [a for a in alerts if a.get("kind") == "collector"], (
            "a successful reading is still being reported as a broken collector"
        )

    @pytest.mark.asyncio
    async def test_a_genuine_error_still_stores_nothing(self):
        """The control. Without it this could pass by storing everything."""
        from app.collectors.base import EarningsResult

        stored, alerts = await self._collect(EarningsResult(platform="bytelixir", balance=0.0, error="Session expired"))
        assert not stored, "a failed collection wrote an earnings row"
        assert [a for a in alerts if a.get("kind") == "collector"]

    @pytest.mark.asyncio
    async def test_an_ordinary_reading_produces_no_notice(self):
        """The control: the bell must not gain an entry per successful collection."""
        from app.collectors.base import EarningsResult

        stored, alerts = await self._collect(EarningsResult(platform="honeygain", balance=5.0))
        assert stored
        assert not [a for a in alerts if a.get("kind") == "notice"]


class TestTheBellRendersANoteRatherThanAFault:
    def _js(self):
        return without_comments(APP_JS.read_text(encoding="utf-8"))

    def test_a_notice_is_recognised(self):
        assert "a.kind === 'notice'" in self._js()

    def test_a_notice_does_not_offer_update_credentials(self):
        """The button points at the one action that cannot help here.

        Since CashPilot-5bdm the exclusion also covers transient and shape
        failures: a network blip self-heals and a scrape break is our bug, so
        pointing the user at their credential for either teaches them the one
        alert that DOES need them is ignorable.
        """
        assert "!isPayout && !isNotice && !isTransient && !isShape && _isOwner" in self._js()

    def test_a_notice_does_not_use_the_warning_triangle(self):
        js = self._js()
        assert "NOTICE_ICON" in js
        assert "(isNotice || isTransient) ? NOTICE_ICON : WARNING_ICON" in js

    def test_a_collector_failure_still_gets_the_triangle_and_the_button(self):
        """The control: the fault path must survive intact."""
        js = self._js()
        assert "WARNING_ICON" in js
        assert "openCredentialModal" in js


class TestANoticeReachesTheOutOfBandChannel:
    """CashPilot-vb78: a notice only ever reached the bell.

    The bell is read by whoever happens to open the UI, and "nobody looked for
    days" is the incident the reachability notice comes from. A notice now gets
    the same once-per-window dedupe and push that errors get, and a warning-free
    success clears the stored row so the NEXT warning pushes again.
    """

    async def _collect(self, result, record_returns=True, prior_alerts=None):
        from unittest.mock import MagicMock

        from app import main
        from app.collectors.base import EarningsResult

        assert isinstance(result, EarningsResult)
        record_alert = AsyncMock(return_value=record_returns)
        clear_alerts = AsyncMock()
        send = MagicMock(side_effect=lambda *a, **k: AsyncMock()())

        with (
            patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "storj"}])),
            patch.object(main.database, "get_config", AsyncMock(return_value={})),
            patch.object(main.database, "upsert_earnings", AsyncMock()),
            patch.object(main.database, "record_alert", record_alert),
            patch.object(main.database, "clear_alerts", clear_alerts),
            patch.object(main.database, "list_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
            patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
            patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_collect_bounded", AsyncMock(return_value=result)),
            patch.object(main, "_collector_alerts", list(prior_alerts or [])),
            patch.object(main.notify, "send", send),
            patch("app.collectors.make_collectors", lambda deployments, config: [object()]),
            patch("app.collectors._close_stale", AsyncMock()),
            # The push now goes through the _push_alert wrapper, so the spawned
            # coroutine must actually RUN for notify.send to be reached —
            # collect and await instead of closing unexecuted.
            patch.object(main, "_spawn", lambda coro: spawned.append(coro)),
        ):
            spawned: list = []
            await main._run_collection()
            for coro in spawned:
                await coro
        return record_alert, clear_alerts, send

    @pytest.mark.asyncio
    async def test_a_single_bad_reading_does_not_push_a_notice(self):
        """One bad reading (e.g. a stale QUIC check or one missed worker reply) must not page."""
        from app.collectors.base import EarningsResult

        record_alert, _, send = await self._collect(
            EarningsResult(platform="storj", balance=1.0, warning="QUIC is misconfigured")
        )
        record_alert.assert_not_awaited()
        assert not send.called

    @pytest.mark.asyncio
    async def test_a_single_bad_reading_that_clears_on_next_run_never_pushes(self):
        from app import main
        from app.collectors.base import EarningsResult

        record_alert = AsyncMock(return_value=1)
        clear_alerts = AsyncMock()
        send = AsyncMock(return_value=1)
        results = iter(
            [
                EarningsResult(platform="mysterium", balance=1.0, warning="no worker reported node 0x0000..."),
                EarningsResult(platform="mysterium", balance=1.0),
            ]
        )

        with (
            patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "mysterium"}])),
            patch.object(main.database, "get_config", AsyncMock(return_value={})),
            patch.object(main.database, "upsert_earnings", AsyncMock()),
            patch.object(main.database, "record_alert", record_alert),
            patch.object(main.database, "clear_alerts", clear_alerts),
            patch.object(main.database, "list_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
            patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
            patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_collect_bounded", AsyncMock(side_effect=lambda _c: next(results))),
            patch.object(main, "_collector_alerts", []),
            patch.object(main.notify, "send", send),
            patch("app.collectors.make_collectors", lambda deployments, config: [object()]),
            patch("app.collectors._close_stale", AsyncMock()),
            patch.object(main, "_spawn", lambda coro: spawned.append(coro)),
        ):
            spawned: list = []
            await main._run_collection()
            await main._run_collection()
            for coro in spawned:
                await coro

        record_alert.assert_not_awaited()
        assert not send.called

    @pytest.mark.asyncio
    async def test_a_lasting_notice_pushes_on_the_second_consecutive_run(self):
        from app import main
        from app.collectors.base import EarningsResult

        record_alert = AsyncMock(return_value=1)
        clear_alerts = AsyncMock()
        send = AsyncMock(return_value=1)
        warning = "satellites cannot reach this node"

        with (
            patch.object(main.database, "get_deployments", AsyncMock(return_value=[{"slug": "storj"}])),
            patch.object(main.database, "get_config", AsyncMock(return_value={})),
            patch.object(main.database, "upsert_earnings", AsyncMock()),
            patch.object(main.database, "record_alert", record_alert),
            patch.object(main.database, "clear_alerts", clear_alerts),
            patch.object(main.database, "list_alerts", AsyncMock(return_value=[])),
            patch.object(main, "_detect_payout", AsyncMock(return_value=None)),
            patch.object(main, "_flatline_check", AsyncMock(return_value=[])),
            patch.object(main, "_pending_payout_alerts", AsyncMock(return_value=[])),
            patch.object(
                main,
                "_collect_bounded",
                AsyncMock(return_value=EarningsResult(platform="storj", balance=1.0, warning=warning)),
            ),
            patch.object(main, "_collector_alerts", []),
            patch.object(main.notify, "send", send),
            patch("app.collectors.make_collectors", lambda deployments, config: [object()]),
            patch("app.collectors._close_stale", AsyncMock()),
            patch.object(main, "_spawn", lambda coro: spawned.append(coro)),
        ):
            spawned: list = []
            await main._run_collection()
            assert not spawned
            record_alert.assert_not_awaited()
            await main._run_collection()
            for coro in spawned:
                await coro

        record_alert.assert_awaited_once_with("notice", "storj", warning)
        assert send.called and send.call_args.kwargs.get("kind") == "notice"
        assert "storj" in send.call_args.args[0]

    @pytest.mark.asyncio
    async def test_a_deduped_notice_is_not_pushed_again(self):
        # Negative control: within the window record_alert says False and the
        # push must stay silent — a node broken for a week must not notify
        # every single hour.
        from app.collectors.base import EarningsResult

        _, _, send = await self._collect(
            EarningsResult(platform="storj", balance=1.0, warning="still unreachable"),
            prior_alerts=[{"kind": "notice", "platform": "storj", "error": "still unreachable"}],
            record_returns=False,
        )
        assert not send.called

    @pytest.mark.asyncio
    async def test_a_warning_free_success_clears_the_stored_notice(self):
        from app.collectors.base import EarningsResult

        _, clear_alerts, send = await self._collect(
            EarningsResult(platform="storj", balance=1.0),
            prior_alerts=[{"kind": "notice", "platform": "storj", "error": "was unreachable"}],
        )
        clear_alerts.assert_any_await("notice", "storj")
        assert not send.called

    @pytest.mark.asyncio
    async def test_a_success_with_no_prior_notice_clears_nothing(self):
        # Negative control: no stored notice, nothing to clear.
        from app.collectors.base import EarningsResult

        _, clear_alerts, _ = await self._collect(EarningsResult(platform="storj", balance=1.0))
        for call in clear_alerts.await_args_list:
            assert call.args[:1] != ("notice",), "cleared a notice that never existed"

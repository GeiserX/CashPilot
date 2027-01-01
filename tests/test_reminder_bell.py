"""Reminders in the bell: catalog deadlines and the yearly income-export reminder.

The bell (``GET /api/collector-alerts``) gains entries of kind ``reminder``,
worked out on each read by ``main._reminder_bell``:

- ``deadline``: a catalog obligation with a fixed date, for a service in use,
  from its first warning until the date passes (app/obligations.py deadlines);
- ``tax_export``: the yearly reminder to download the income export, for an
  owner of an install with income that year (app/income_export.py).

The renderer is run in node against real entries, the way the other bell and
attention checks are, so what a person sees is what is asserted.
"""

from __future__ import annotations

import asyncio
import json
import re
import shutil
import subprocess
from datetime import UTC, date, datetime, timedelta
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import database, income_export, obligations
from app.obligations import Evaluation
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent

CLAIM = {
    "id": "claim-it",
    "action": "claim",
    "title": "Claim your Acme tokens",
    "loss": "Acme keeps what is not claimed.",
    "when": {"date": "2027-01-22"},
    "warn_days": [60, 30, 7, 1],
    "url": "https://app.acme.example/claim",
    "source": "https://acme.example/terms",
    "checked": "2026-11-24",
}
KEEP = {
    "id": "keep",
    "action": "keep-active",
    "title": "Keep Acme active",
    "loss": "The balance expires.",
    "when": {"since": "last_activity", "days": 30},
    "source": "https://acme.example/terms",
    "checked": "2026-11-24",
}
POOL = {
    "id": "pool",
    "action": "claim",
    "title": "Claim the pool",
    "loss": "Lost after 30 days.",
    "when": {"every": "month", "on": 1, "due_days": 30},
    "warn_days": [30],
    "source": "https://acme.example/terms",
    "checked": "2026-11-24",
}


def _svc(slug="acme", rules=None):
    return {
        "slug": slug,
        "name": slug.title(),
        "status": "active",
        "website": f"https://{slug}.example",
        "obligations": rules if rules is not None else [CLAIM],
    }


# ---------------------------------------------------------------------------
# The engine: which items are deadlines
# ---------------------------------------------------------------------------


class TestDeadlines:
    TODAY = date(2026, 11, 28)

    def test_only_fixed_dates_reach_the_bell(self):
        # A monthly window and an activity clock stay in Money waiting only.
        items = obligations.deadlines([_svc(rules=[CLAIM, POOL, KEEP])], {"acme"}, {}, date(2026, 12, 10))
        assert [i.rule for i in items] == ["claim-it"]

    def test_from_the_first_warning_until_the_date_passes(self):
        def shown(day):
            return [i.stage for i in obligations.deadlines([_svc()], {"acme"}, {}, day)]

        assert shown(date(2026, 11, 21)) == []  # before 60 days ahead of the safe day
        assert shown(date(2026, 11, 22)) == ["d60"]
        assert shown(date(2027, 1, 20)) == ["d1"]
        assert shown(date(2027, 1, 21)) == ["d0"]  # the safe day
        assert shown(date(2027, 1, 22)) == [obligations.CLOSING]  # the date itself
        assert shown(date(2027, 1, 23)) == []

    def test_only_for_a_service_in_use(self):
        assert obligations.deadlines([_svc()], set(), {}, self.TODAY) == []

    def test_done_snooze_and_mute_hide_it_as_on_money_waiting(self):
        for row in (
            {"done_for": "2027-01-22", "done_at": "2026-11-28"},
            {"snoozed_until": "2026-12-05"},
            {"muted": 1},
        ):
            assert obligations.deadlines([_svc()], {"acme"}, {("acme", "claim-it"): row}, self.TODAY) == []
        assert obligations.deadlines([_svc()], {"acme"}, {("acme", "*"): {"muted": 1}}, self.TODAY) == []

    def test_the_closing_day_pushes_once_and_says_it_may_be_closed(self):
        (item,) = obligations.deadlines([_svc()], {"acme"}, {}, date(2027, 1, 22))
        title, body = obligations.push_text(item)
        assert title == "CashPilot Club: Acme, claim now if you still can, it closes today"
        assert "may already be closed" in body
        assert "deadline passed" not in title
        assert obligations.push_subject(item) == "acme:claim-it:2027-01-22:closing"
        # The safe day is behind it: no "due by yesterday", no "act a day early".
        assert "Due by" not in body and "act a day early" not in body

    def test_the_last_three_days_push_once_each(self):
        """20, 21 and 22 Jan: the day before the safe day, the safe day, the date."""
        pushes = {}
        for day in (date(2027, 1, 20), date(2027, 1, 21), date(2027, 1, 22)):
            (item,) = obligations.deadlines([_svc()], {"acme"}, {}, day)
            pushes[day.day] = (obligations.push_subject(item), obligations.push_text(item)[0])
        subjects = [subject for subject, _ in pushes.values()]
        assert len(set(subjects)) == 3, subjects
        assert pushes[20][0].endswith(":d1") and "tomorrow" in pushes[20][1]
        assert pushes[21][0].endswith(":d0") and "today" in pushes[21][1]
        assert pushes[22][0].endswith(":closing")

    def test_every_dated_push_says_why_a_day_early(self):
        (item,) = obligations.deadlines([_svc()], {"acme"}, {}, self.TODAY)
        _, body = obligations.push_text(item)
        assert "Due by 21 Jan 2027." in body
        assert "It closes on 22 Jan 2027 at an hour the provider does not state" in body


# ---------------------------------------------------------------------------
# What counts as in use: saving credentials tracks the service; removing it
# stops, even though the credentials stay
# ---------------------------------------------------------------------------


@pytest.fixture
def tmp_db(tmp_path):
    with patch.object(database, "DB_DIR", tmp_path), patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"):
        asyncio.run(database.init_db())
        yield


@pytest.mark.usefixtures("tmp_db")
class TestInUse:
    """A real database: what Settings saves and what a removal leaves behind."""

    def _save(self, data):
        from app import main

        with _as("owner"):
            res = TestClient(main.app, raise_server_exceptions=False).post("/api/config", json={"data": data})
        assert res.status_code == 200, res.text

    def _in_use(self, summary=None):
        from app import main

        rows = list((summary or {}).values())
        with (
            patch.object(main.database, "list_workers", AsyncMock(return_value=[])),
            patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=rows)),
        ):
            # The reminders read Eligibility.money: in use, or a balance left.
            return asyncio.run(main._eligibility()).money

    def test_saving_a_complete_credential_set_tracks_the_service(self):
        """The external row the save creates is what makes it in use."""
        self._save({"grass_access_token": "tok"})
        assert asyncio.run(database.get_deployment("grass"))["status"] == "external"
        assert "grass" in self._in_use()

    def test_a_removed_service_with_its_credentials_left_is_not(self):
        self._save({"grass_access_token": "tok"})
        asyncio.run(database.remove_deployment("grass"))
        assert asyncio.run(database.get_config("grass_access_token")) == "tok", "the credential stays"
        assert "grass" not in self._in_use({"grass": {"platform": "grass", "balance": 0.0}})

    def test_its_balance_left_still_is(self):
        self._save({"grass_access_token": "tok"})
        asyncio.run(database.remove_deployment("grass"))
        assert "grass" in self._in_use({"grass": {"platform": "grass", "balance": 2.5}})

    @pytest.mark.parametrize("blank", ["", "   ", '""', "''"])
    def test_a_blank_or_quote_only_secret_is_not(self, blank):
        self._save({"grass_access_token": blank})
        assert "grass" not in self._in_use()

    def test_deployed_and_external_rows_count(self):
        from app import main

        rows = [{"slug": "honeygain"}, {"slug": "grass", "status": "external"}]
        worker = {
            "id": 1,
            "name": "local",
            "status": "online",
            "system_info": json.dumps({"docker_available": True, "containers_listed": True}),
            "containers": json.dumps([{"slug": "salad", "status": "running"}]),
        }
        with (
            patch.object(main.database, "get_deployments", AsyncMock(return_value=rows)),
            patch.object(main.database, "list_workers", AsyncMock(return_value=[worker])),
            patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
        ):
            assert asyncio.run(main._eligibility()).in_use == {"honeygain", "grass", "salad"}


# ---------------------------------------------------------------------------
# The yearly income-export reminder
# ---------------------------------------------------------------------------


class TestTaxWindow:
    @pytest.mark.parametrize(
        ("today", "expected"),
        [
            (date(2026, 11, 30), None),
            (date(2026, 12, 1), None),
            (date(2026, 12, 31), None),
            (date(2027, 1, 1), 2026),
            (date(2027, 1, 31), 2026),
            (date(2027, 2, 1), None),
            (date(2027, 6, 15), None),
        ],
    )
    def test_january_only(self, today, expected):
        assert income_export.tax_reminder(today, None) == expected

    def test_legacy_december_dismissal_does_not_hide_january(self):
        done = date(2026, 12, 3)
        assert income_export.tax_reminder(date(2027, 1, 1), done) == 2026

    def test_dismissed_in_january_it_waits_for_next_january(self):
        done = date(2027, 1, 5)
        assert income_export.tax_reminder(done, done) is None
        assert income_export.tax_reminder(date(2027, 1, 31), done) is None
        assert income_export.tax_reminder(date(2027, 12, 31), done) is None
        assert income_export.tax_reminder(date(2028, 1, 1), done) == 2027

    def test_january_ends_before_the_year_starts_to_be_deleted(self):
        # The window closes on 31 Jan because readings older than
        # RETENTION_DAYS go: a shorter retention must move the window.
        assert date(2027, 1, 31) < date(2026, 1, 1) + timedelta(days=database.RETENTION_DAYS)


@pytest.mark.usefixtures("tmp_db")
class TestIncomeInYear:
    def test_a_reading_above_zero(self):
        asyncio.run(database.upsert_earnings("acme", 0.0, "USD", date="2025-06-01"))
        assert asyncio.run(database.has_income_in_year(2025)) is False
        asyncio.run(database.upsert_earnings("acme", 1.5, "USD", date="2025-12-31"))
        assert asyncio.run(database.has_income_in_year(2025)) is True
        assert asyncio.run(database.has_income_in_year(2026)) is False

    def test_a_confirmed_payout(self):
        asyncio.run(database.add_manual_payout("acme", 5.0, "USD", paid_on="2026-03-02"))
        assert asyncio.run(database.has_income_in_year(2026)) is True
        assert asyncio.run(database.has_income_in_year(2025)) is False


# ---------------------------------------------------------------------------
# The bell route
# ---------------------------------------------------------------------------


def _as(role):
    users = {
        "owner": {"uid": 1, "u": "admin", "r": "owner"},
        "writer": {"uid": 2, "u": "writer", "r": "writer"},
        "viewer": {"uid": 3, "u": "viewer", "r": "viewer"},
    }
    return patch("app.main.auth.get_current_user", return_value=users[role])


@pytest.fixture
def bell():
    """The bell with Acme in use, on a chosen day, with or without income."""
    from app import main

    def read(role, today=date(2026, 12, 10), income=True, done=None, in_use=("acme",), fail=False):
        now = datetime(today.year, today.month, today.day, 12, tzinfo=UTC)
        used = frozenset(in_use)
        snapshot = main.Eligibility(all_unknown=True) if fail else main.Eligibility(in_use=used, money=used)
        services = AsyncMock(return_value=snapshot)
        with (
            patch.object(main, "_collector_alerts", [{"kind": "collector", "platform": "other", "error": "boom"}]),
            patch.object(main, "_obligations_now", AsyncMock(return_value=now)),
            patch.object(main, "_eligibility", services),
            patch.object(main.database, "get_earnings_summary", AsyncMock(return_value=[])),
            patch.object(main.database, "get_obligation_state", AsyncMock(return_value={})),
            patch.object(main.database, "has_income_in_year", AsyncMock(return_value=income)),
            patch.object(main.database, "get_config", AsyncMock(return_value=done)),
            patch.object(main.catalog, "get_services", return_value=[_svc(), _svc("other", rules=[KEEP])]),
            _as(role),
        ):
            res = TestClient(main.app, raise_server_exceptions=False).get("/api/collector-alerts")
        assert res.status_code == 200
        return [a for a in res.json()["alerts"] if a["kind"] == "reminder"]

    return read


class TestBellRoute:
    @pytest.mark.parametrize("role", ["owner", "writer", "viewer"])
    def test_every_role_sees_a_deadline(self, bell, role):
        deadlines = [a for a in bell(role) if a["category"] == "deadline"]
        assert deadlines == [
            {
                "kind": "reminder",
                "category": "deadline",
                "platform": "Acme",
                "error": "Claim your Acme tokens",
                "slug": "acme",
                "rule": "claim-it",
                "occurrence": "2027-01-22",
                "stage": "d60",
                "due": "2027-01-21",
                "closes": "2027-01-22",
                "days_left": 42,
                "url": "https://app.acme.example/claim",
                "can_done": True,
            }
        ]

    def test_not_for_a_service_not_in_use(self, bell):
        assert bell("owner", in_use=(), income=False) == []

    @pytest.mark.parametrize(("role", "shown"), [("owner", True), ("writer", False), ("viewer", False)])
    def test_the_tax_reminder_is_the_owners(self, bell, role, shown):
        tax = [a for a in bell(role, today=date(2027, 1, 10)) if a["category"] == "tax_export"]
        assert bool(tax) is shown
        if shown:
            assert tax[0]["year"] == 2026 and tax[0]["phase"] == "closed"
            assert tax[0]["url"] == "/payouts#income-export-title"
            assert tax[0]["doc"].endswith("/income-export/")
            assert "2026" in tax[0]["error"]

    @pytest.mark.parametrize(
        ("today", "income"),
        [(date(2027, 1, 1), False), (date(2026, 12, 31), True), (date(2027, 2, 1), True)],
    )
    def test_no_tax_reminder_without_income_or_outside_the_window(self, bell, today, income):
        assert not [a for a in bell("owner", today=today, income=income) if a["category"] == "tax_export"]

    def test_no_tax_reminder_once_dismissed(self, bell):
        alerts = bell("owner", today=date(2027, 1, 10), done="2027-01-02")
        assert not [a for a in alerts if a["category"] == "tax_export"]

    def test_a_failed_check_drops_only_the_reminders(self):
        from app import main

        with (
            patch.object(main, "_collector_alerts", [{"kind": "collector", "platform": "other", "error": "boom"}]),
            patch.object(main, "_reminder_bell", AsyncMock(side_effect=RuntimeError("db down"))),
            _as("owner"),
        ):
            res = TestClient(main.app, raise_server_exceptions=False).get("/api/collector-alerts")
        assert res.status_code == 200
        assert [a["kind"] for a in res.json()["alerts"]] == ["collector"]


class TestTaxDismissRoute:
    @pytest.mark.parametrize(("role", "code"), [("owner", 200), ("writer", 403), ("viewer", 403)])
    def test_only_the_owner_dismisses(self, role, code):
        from app import main

        stored, audit = AsyncMock(), AsyncMock()
        now = datetime(2027, 1, 10, 12, tzinfo=UTC)
        with (
            patch.object(main, "_obligations_now", AsyncMock(return_value=now)),
            patch.object(main.database, "set_config", stored),
            patch.object(main.database, "add_audit_event", audit),
            _as(role),
        ):
            res = TestClient(main.app, raise_server_exceptions=False).post("/api/reminders/tax-export/done")
        assert res.status_code == code
        if code == 200:
            stored.assert_awaited_once_with(income_export.TAX_REMINDER_KEY, "2027-01-10")
            assert audit.await_args.args[0] == "tax_reminder_done"
        else:
            stored.assert_not_awaited()


# ---------------------------------------------------------------------------
# The push
# ---------------------------------------------------------------------------


@pytest.mark.usefixtures("tmp_db")
class TestTaxPush:
    def _job(self, hour=10, today=date(2027, 1, 1), income=True, delivered=1, evaluation_fails=False):
        from app import main

        send = AsyncMock(return_value=delivered)
        now = datetime(today.year, today.month, today.day, hour, tzinfo=UTC)
        evaluate = (
            AsyncMock(side_effect=RuntimeError("catalog down"))
            if evaluation_fails
            else AsyncMock(return_value=(Evaluation(items=[]), now))
        )
        with (
            patch.object(main, "_obligations_now", AsyncMock(return_value=now)),
            patch.object(main, "_evaluate_obligations", evaluate),
            patch.object(main.database, "has_income_in_year", AsyncMock(return_value=income)),
            patch.object(main.notify, "send", send),
            patch.object(main.notify, "is_enabled", return_value=True),
        ):
            asyncio.run(main._run_obligations())
        return send

    @pytest.mark.parametrize("today", [date(2026, 12, 1), date(2026, 12, 31), date(2027, 2, 1)])
    def test_no_push_outside_january(self, today):
        self._job(today=today).assert_not_awaited()

    def test_one_push_per_january(self):
        send = self._job()
        assert send.await_count == 1
        assert send.await_args.kwargs == {"kind": "reminder", "subject": "tax-export:2026:closed"}
        title, body = send.await_args.args
        assert title == "CashPilot Club: download your 2026 income export"
        assert body.startswith("Download your 2026 income export for your taxes before 1 February.")
        assert body.endswith("/income-export/")
        self._job(today=date(2027, 1, 31)).assert_not_awaited()
        assert self._job(today=date(2028, 1, 1)).await_args.kwargs["subject"] == "tax-export:2027:closed"

    def test_dismissal_suppresses_the_push_until_next_january(self):
        asyncio.run(database.set_config(income_export.TAX_REMINDER_KEY, "2027-01-01"))
        self._job(today=date(2027, 1, 2)).assert_not_awaited()
        self._job(today=date(2028, 1, 1)).assert_awaited_once()

    def test_a_failed_catalog_evaluation_does_not_hold_it_back(self):
        send = self._job(evaluation_fails=True)
        assert send.await_count == 1
        assert send.await_args.kwargs["subject"] == "tax-export:2026:closed"

    def test_not_overnight_and_not_without_income(self):
        assert self._job(hour=3).await_count == 0
        assert self._job(income=False).await_count == 0

    def test_a_push_no_channel_took_is_retried(self):
        assert self._job(delivered=0).await_count == 1
        assert self._job().await_count == 1

    def test_never_in_the_restored_bell(self):
        from app import main

        self._job()
        with patch.object(main, "_collector_alerts", []):
            asyncio.run(main._warm_collector_alerts())
            assert not [a for a in main._collector_alerts if a.get("kind") == "reminder"]


# ---------------------------------------------------------------------------
# The bell renderer, run in node
# ---------------------------------------------------------------------------

_HARNESS = r"""
const src = require('fs').readFileSync(process.argv[process.argv.length - 2], 'utf8');
function grab(sig) {
  const i = src.indexOf(`  ${sig}(`);
  if (i < 0) throw new Error(`${sig} not found in app.js`);
  const rest = src.slice(i);
  return rest.slice(0, rest.indexOf('\n  }\n') + 4);
}
const input = JSON.parse(process.argv[process.argv.length - 1]);
const el = () => ({ innerHTML: '', textContent: '', title: '', style: { display: '', background: '' } });
const nodes = { 'topbar-notifications': el(), 'notify-badge': el(), 'notify-list': el() };
const document = { getElementById: id => nodes[id] || null };
const escapeHtml = s => String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
// input.answers: one bell answer per read, each after its own delay, so two
// reads can answer out of order.
let reads = 0;
const api = async path => {
  if (path !== '/api/collector-alerts') return [];
  const answer = input.answers ? input.answers[reads++] : { alerts: input.alerts, delay: 0 };
  await new Promise(resolve => setTimeout(resolve, answer.delay));
  return {
    alerts: answer.alerts,
    collected: input.collected !== false,
    collection_stale: !!input.stale,
    last_run_age_seconds: 5400,
  };
};
const fns = new Function('document', 'escapeHtml', 'api', '_isOwner', '_canWrite',
  `let _attentionReads = 0;
   let _collectorAlertRead = 0;
   let _attentionDrawnRead = 0;
   let _badgeOffSeen = null;
   const _settings = { health: [] };
   const DOCKER_LOST_DOC = 'https://example.invalid/doc';
   const settingsNote = (part, value) => { _settings[part] = value; };
   const loadCredentialHealth = async () => {};
   const renderCredentialHealth = () => {};
   const credentialForecasts = () => [];
   const renderPollRegion = (region, html) => { region.innerHTML = html; };
   function refreshAttentionOnAlertChange() { return null; }
   function notifyDevicesHtml() { return ''; }
   ${grab('function hasReferral')}
   ${grab('function webLink')}${grab('function accountLink')}
   ${grab('function pollKey')}
   ${grab('function isCollectorFailure')}
   ${grab('function isCollectorProblem')}
   ${grab('function collectorAttention')}
   ${grab('function obligationDate')}
   ${grab('function obligationCloses')}
   ${grab('function obligationWhen')}
   ${grab('async function loadCollectorAlerts')}
   ${grab('function renderCollectorAlerts')}
   return { loadCollectorAlerts, obligationWhen };`)(document, escapeHtml, api, input.owner, input.write);
// answer.poll: that read is the 60 s poll; any other read is a reload after a write.
const loads = (input.answers || [null]).map(a => fns.loadCollectorAlerts(a && a.poll ? { poll: true } : undefined));
// input.snapshotAt: what the bell showed at that time, while a slower read is still out.
let snapshot = null;
if (input.snapshotAt) setTimeout(() => { snapshot = nodes['notify-list'].innerHTML; }, input.snapshotAt);
Promise.all(loads).then(() => new Promise(resolve => setTimeout(resolve, input.snapshotAt ? 1 : 0))).then(() => console.log(JSON.stringify({
  snapshot,
  html: nodes['notify-list'].innerHTML,
  badge: nodes['notify-badge'].textContent,
  grey: nodes['notify-badge'].style.background,
  when: input.item ? fns.obligationWhen(input.item) : null,
})));
"""

DEADLINE = {
    "kind": "reminder",
    "category": "deadline",
    "platform": "Acme",
    "error": "Claim your Acme tokens",
    "slug": "acme",
    "rule": "claim-it",
    "occurrence": "2027-01-22",
    "stage": "d60",
    "due": "2027-01-21",
    "closes": "2027-01-22",
    "days_left": 42,
    "url": "https://app.acme.example/claim",
    "can_done": True,
}
TAX = {
    "kind": "reminder",
    "category": "tax_export",
    "platform": "Income for taxes",
    "error": "Download your 2026 income export for your taxes before 1 February.",
    "year": 2026,
    "phase": "closed",
    "url": "/payouts#income-export-title",
    "doc": "https://geiserx.github.io/CashPilot/income-export/",
}


def _render(alerts, owner=True, write=True, answers=None, item=None, stale=False, collected=True, snapshot_at=None):
    node = shutil.which("node")
    if not node:
        pytest.skip("node is not installed")
    payload = json.dumps(
        {
            "alerts": alerts,
            "owner": owner,
            "write": write,
            "answers": answers,
            "item": item,
            "stale": stale,
            "collected": collected,
            "snapshotAt": snapshot_at,
        }
    )
    out = subprocess.run(
        [node, *NODE_T, "-e", _HARNESS, str(ROOT / "app/static/js/app.js"), payload],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return json.loads(out.stdout)


class TestBellRenderer:
    def test_a_deadline_says_what_by_when_and_why_a_day_early(self):
        html = _render([DEADLINE])["html"]
        assert "Acme — deadline" in html
        # The date is drawn in the viewer's locale, so only its parts are fixed.
        assert re.search(
            r"Claim your Acme tokens · by [^·]*21[^·]*2027, 42 days left · Closes [^·]*22[^·]*2027, ", html
        )
        assert "at an hour the provider does not state, so act a day early." in html
        assert 'href="https://app.acme.example/claim"' in html
        assert 'data-action="obligationDone"' in html and 'data-a3="2027-01-22"' in html
        # No credential fix for a reminder.
        assert "openCredentialModal" not in html

    def test_a_viewer_sees_it_without_done(self):
        html = _render([DEADLINE], owner=False, write=False)["html"]
        assert "Claim your Acme tokens" in html and "obligationDone" not in html

    def test_the_last_safe_day_is_a_warning(self):
        last_safe = dict(DEADLINE, stage="d0", days_left=0)
        out = _render([last_safe])
        assert out["grey"] == ""  # the last safe day counts in red, as on Desktop
        assert "notify-item-icon muted" not in out["html"]

    def test_the_last_day_says_it_may_be_closed(self):
        last = dict(DEADLINE, stage="closing", days_left=-1)
        out = _render([last])
        assert "It closes today, at an hour the provider does not state. It may already be closed." in out["html"]
        assert out["grey"] == ""  # the last day counts in red

    def test_the_last_day_has_no_countdown(self):
        """The safe day is behind it, and "1 day ago" would read as missed."""
        last = dict(DEADLINE, stage="closing", days_left=-1)
        out = _render([last], item=last)
        assert "Claim your Acme tokens · It closes today" in out["html"]
        assert "ago" not in out["html"]
        # Money waiting draws its "when" with the same function.
        assert out["when"] == ""
        assert _render([], item=DEADLINE)["when"], "control: a day before, the countdown shows"

    def test_a_stale_collection_shows_first_even_with_reminders(self):
        """A dead scheduler must not read as grey advice because a reminder is in the bell."""
        out = _render([DEADLINE], stale=True)
        stale = "No collection in 90 minutes"
        assert stale in out["html"] and out["html"].index(stale) < out["html"].index("Claim your Acme tokens")
        assert out["grey"] == ""
        assert stale in _render([], stale=True)["html"], "control: an empty bell says it too"

    def test_a_collection_that_never_ran_shows_even_with_reminders(self):
        out = _render([DEADLINE], collected=False)
        assert "No collection has run yet" in out["html"] and "Claim your Acme tokens" in out["html"]

    def test_control_a_fresh_collection_adds_no_line(self):
        html = _render([DEADLINE])["html"]
        assert "No collection" not in html

    def test_an_older_read_answering_last_does_not_redraw_the_bell(self):
        """Done reloads the bell while the poll may be in flight with the item still in it."""
        out = _render(None, answers=[{"alerts": [DEADLINE], "delay": 80, "poll": True}, {"alerts": [TAX], "delay": 0}])
        assert "Income for taxes" in out["html"]
        assert "Claim your Acme tokens" not in out["html"]

    def test_a_poll_answering_before_the_reload_after_done_does_not_draw(self):
        """The poll started before Done answers first: it holds the item Done just cleared."""
        out = _render(
            None,
            answers=[{"alerts": [DEADLINE], "delay": 50, "poll": True}, {"alerts": [TAX], "delay": 400}],
            snapshot_at=200,
        )
        assert "Claim your Acme tokens" not in out["snapshot"], out["snapshot"]
        assert "Income for taxes" in out["html"] and "Claim your Acme tokens" not in out["html"]

    def test_a_read_slower_than_the_poll_still_draws(self):
        """The next poll starts before the slow answer: nothing newer has drawn, so it draws."""
        out = _render(
            None,
            answers=[{"alerts": [DEADLINE], "delay": 50, "poll": True}, {"alerts": [TAX], "delay": 400, "poll": True}],
            snapshot_at=200,
        )
        assert "Claim your Acme tokens" in out["snapshot"], out["snapshot"]
        assert "Income for taxes" in out["html"] and "Claim your Acme tokens" not in out["html"]

    def test_control_reads_in_order_draw_the_newest(self):
        out = _render(None, answers=[{"alerts": [DEADLINE], "delay": 0}, {"alerts": [TAX], "delay": 80}])
        assert "Income for taxes" in out["html"] and "Claim your Acme tokens" not in out["html"]

    def test_advice_only_greys_the_badge(self):
        out = _render([DEADLINE, TAX])
        assert out["badge"] == 2 or out["badge"] == "2"
        assert out["grey"] == "var(--text-muted)"
        out = _render([DEADLINE, {"kind": "collector", "platform": "x", "error": "boom", "category": "auth"}])
        assert out["grey"] == ""

    def test_the_tax_reminder_links_the_export_and_the_guide(self):
        html = _render([TAX])["html"]
        assert "Income for taxes — taxes" in html
        assert 'href="/payouts#income-export-title"' in html
        assert 'href="https://geiserx.github.io/CashPilot/income-export/"' in html
        assert 'data-action="taxReminderDone"' in html

    def test_only_the_owner_dismisses_the_tax_reminder(self):
        assert "taxReminderDone" not in _render([TAX], owner=False, write=True)["html"]


def test_a_login_that_never_worked_is_refused_not_expired():
    alert = {"kind": "collector", "category": "auth", "platform": "honeygain", "error": "401"}
    refused = _render([{**alert, "never_read": True}])["html"]
    assert "honeygain — Login refused" in refused
    assert "expired" not in refused
    # Once the login has worked, the server drops the flag.
    assert "honeygain — credential expired" in _render([alert])["html"]


@pytest.mark.parametrize(
    ("doc", "shown"),
    [
        ("https://example.org/income-export/", 1),
        ("", 0),
        ("https://", 0),
        ("//example.org/x", 0),
        ("app:open", 0),
    ],
)
def test_the_tax_guide_button_needs_a_web_address(doc, shown):
    tax = {
        "kind": "reminder",
        "category": "tax_export",
        "platform": "CashPilot Club",
        "error": "Download it",
        "year": 2026,
        "phase": "closed",
        "url": "/payouts#income-export-title",
        "doc": doc,
    }
    drawn = json.dumps(_render([tax]))
    assert drawn.count("/payouts#income-export-title") == 1
    assert drawn.count("noopener") == shown
    assert 'href=\\"\\"' not in drawn

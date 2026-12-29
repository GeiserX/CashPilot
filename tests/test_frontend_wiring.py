"""Endpoints that exist but that nothing in the UI ever calls.

v1.10.x shipped 35 `/api/**` routes with no frontend consumer. Each one is a
feature that was designed, implemented, tested and then made invisible — the
backend computes the answer and no page ever asks for it. Nothing failed, so
nothing reported it.

The payout queue is the sharpest case and the reason this file exists: a balance
drop was recorded as a PROBABLE payout, and until someone answers "yes, I was
paid" it never counts toward lifetime earnings. There was nowhere to answer. So
a real payout looked exactly like a loss, permanently, which is the opposite of
what the feature was built for.

This guards the endpoints that are wired today. It is deliberately NOT a
list of every route — a test asserting "all 35 are wired" would just be a
failing TODO. It locks in what has been done so it cannot silently rot.
"""

from __future__ import annotations

import re
import shutil
import subprocess
from pathlib import Path

import pytest

from tests.i18n_source import english_source

ROOT = Path(__file__).resolve().parents[1]
JS = sorted((ROOT / "app" / "static" / "js").glob("*.js"))
TEMPLATES = sorted((ROOT / "app" / "templates").glob("*.html"))


def js_function(name: str) -> str:
    """The source of exactly one function in app.js, and no more.

    Slicing a fixed number of characters reads into whatever comes next, which
    is how the first version of these tests reported that `confirmPayout` asks
    for confirmation — it had run on into `rejectPayout`, which does. Bounded
    on the next top-level function instead.
    """
    app_js = english_source("app/static/js/app.js")
    start = app_js.index(f"function {name}(")
    rest = app_js[start:]
    following = [
        match.start() for match in re.finditer(r"\n  (?:async )?function [A-Za-z_]", rest) if match.start() > 0
    ]
    body = rest[: following[0]] if following else rest
    assert len(body) > 100, f"{name} extracted as {len(body)} chars — the bound is wrong"
    return body


def without_comments(text: str) -> str:
    """Source with comments removed, for guards that scan raw text.

    Written after the FOURTH time in one session that a text-matching check
    fired on the comment explaining the very thing it forbids. A guard that
    reads comments punishes documenting the fix, and the reflex response —
    rewording the comment — makes the code worse to read in order to keep a
    weak test green. Strip the comments instead.

    Deliberately crude: it removes `//` line comments, `/* */` blocks and HTML
    comments. It is not a parser and does not need to be — it only has to stop
    prose from being mistaken for code.
    """
    import re

    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    text = re.sub(r"<!--.*?-->", "", text, flags=re.S)
    return "\n".join(re.sub(r"(^|\s)//.*$", "", line) for line in text.splitlines())


def test_display_currency_change_refreshes_the_dashboard_payout_queue():
    source = js_function("initTopbarCurrency")
    handler = source.split("select.addEventListener('change'", 1)[1]
    dashboard = handler.split("document.body.dataset.page === 'dashboard'", 1)[1].split("}", 1)[0]
    assert "refreshPayoutQueueCurrency();" in dashboard
    assert "loadPayoutQueue()" not in dashboard
    refresh = js_function("refreshPayoutQueueCurrency")
    assert ".payout-queue-detail" in refresh
    assert "list.innerHTML" not in refresh


def frontend_text() -> str:
    return "\n".join(p.read_text(encoding="utf-8") for p in [*JS, *TEMPLATES])


#: (route segment that must appear in a fetch, why it matters to a user)
WIRED = [
    ("/api/earnings/income.csv", "the tax export download"),
    ("/api/earnings/payouts", "the queue where a detected payout is confirmed or rejected"),
    ("payouts/${", "the confirm/reject call, built as a template literal"),
]


def test_password_dialog_explains_which_sessions_end():
    modal = english_source("app/templates/base.html").split('id="password-modal"', 1)[1].split('id="pwd-submit"', 1)[0]
    assert "You stay signed in here" in modal
    assert "other sessions for this account are signed out" in modal
    # Its own key: the owner form and /register share the minimum's hint (F19 regression).
    raw = (ROOT / "app/templates/base.html").read_text(encoding="utf-8")
    raw_modal = raw.split('id="password-modal"', 1)[1].split('id="pwd-submit"', 1)[0]
    # A line of its own: joined with a space, it put one after the stop in Japanese and Chinese.
    assert "<div class=\"form-hint\">{{ t('base.pw.sessions_note') }}</div>" in raw_modal


class TestTheseEndpointsHaveAConsumer:
    @pytest.mark.parametrize(("needle", "why"), WIRED, ids=lambda v: v if v.startswith("/") or "$" in v else "")
    def test_the_frontend_actually_calls_it(self, needle, why):
        assert needle in frontend_text(), f"nothing in the UI calls {needle} — {why}"


class TestThePayoutQueueIsReachable:
    """Wiring it up means all four pieces, and each fails silently on its own."""

    def test_the_dashboard_has_somewhere_to_render_it(self):
        dashboard = (ROOT / "app" / "templates" / "dashboard.html").read_text(encoding="utf-8")
        assert 'id="payout-queue-card"' in dashboard
        assert 'id="payout-queue-list"' in dashboard

    def test_the_card_starts_hidden(self):
        """An empty card every day trains people to ignore the one day it matters."""
        dashboard = (ROOT / "app" / "templates" / "dashboard.html").read_text(encoding="utf-8")
        card = dashboard[dashboard.index('id="payout-queue-card"') :][:200]
        assert "display:none" in card.replace(" ", "")

    @pytest.mark.parametrize("handler", ["loadPayoutQueue", "confirmPayout", "rejectPayout"])
    def test_the_handler_is_exported_from_cp(self, handler):
        """delegate.js resolves data-action against CP; unexported means a dead button."""
        app_js = english_source("app/static/js/app.js")
        exported = set(re.findall(r"^\s{4}([A-Za-z_][A-Za-z0-9_]*),\s*$", app_js, re.M))
        assert handler in exported, f"{handler} is not in the CP return block, so its button does nothing"

    def test_the_queue_loads_with_the_rest_of_the_dashboard(self):
        """Defined but never called is the same as not built."""
        app_js = english_source("app/static/js/app.js")
        load_dashboard = app_js[app_js.index("async function loadDashboard()") :][:900]
        assert "loadPayoutQueue()" in load_dashboard

    def test_the_buttons_use_delegated_actions_not_inline_handlers(self):
        queue = js_function("loadPayoutQueue")
        assert 'data-action="confirmPayout"' in queue
        assert 'data-action="rejectPayout"' in queue
        assert "onclick=" not in queue, "CSP has no unsafe-inline; an inline handler would never fire"


class TestTheAmountShownIsTheOneTheProviderPaid:
    """Caught in a real browser, not by a string test.

    A 24.90 USD payout rendered as "£18.55" because the dashboard's display
    currency was applied to it. Everywhere else that is right; here it is a
    converted approximation of one specific real transaction, and the user is
    about to go and check it against the provider's own page.
    """

    def _queue_source(self) -> str:
        return js_function("payoutQueueDetail")

    def test_the_native_amount_leads(self):
        source = self._queue_source()
        assert "nativeCurrency" in source
        assert "Balance dropped by ${escapeHtml(native)}" in source

    def test_the_converted_value_is_marked_approximate(self):
        assert "≈" in self._queue_source(), "a converted figure presented as exact invites a false mismatch"

    def test_it_does_not_repeat_itself_when_both_are_the_same(self):
        """A USD payout on a USD dashboard must not read '24.90 USD (≈ $24.90)'.

        The first version of this test asserted the literal source text
        `converted !== native` — the implementation, not the behaviour — and so
        passed while that very comparison produced the duplication it claims to
        prevent: `formatCurrency` returns "$24.90" through Intl, `native` is
        "24.90 USD", the two strings differ, and the approximation rendered
        anyway. Asserting on the currency CODES is asserting the thing that
        actually decides whether a conversion happened.
        """
        source = self._queue_source()
        # Superseded once more: comparing against _displayCurrency was still
        # wrong when that currency has NO rate, because the amount then stays
        # in USD while the preference says GBP. The effective currency is the
        # one the formatter will actually use.
        assert "effectiveDisplayCurrency(nativeCurrency) !== nativeCurrency" in source
        assert "converted !== native" not in source, "comparing formatted strings re-introduces the duplicate amount"


class TestPayoutActionsRespectTheRoleLadder:
    """The backend requires writer for confirm and reject.

    Showing a viewer buttons that can only ever return 403 teaches them the app
    is broken. The repo already has the idiom for this — `_canWrite` gates the
    deploy button — so the queue follows it.
    """

    def test_the_buttons_are_gated_on_write_access(self):
        assert "_canWrite ?" in js_function("loadPayoutQueue")

    def test_a_viewer_is_told_why_rather_than_shown_nothing(self):
        """A row with no explanation reads as a rendering bug."""
        assert "Writer access required" in js_function("loadPayoutQueue")


@pytest.mark.skipif(not shutil.which("node"), reason="needs Node")
def test_cashout_changes_refresh_the_service_table():
    script = js_function("wirePayoutForm") + "\nasync " + js_function("confirmPayout")
    script += """
const assert = require('node:assert/strict');
const handlers = {};
const item = { dataset: {removePayout: '1'}, addEventListener: (event, fn) => {handlers[event] = fn;} };
const FormData = class { get() { return '1'; } };
const api = async () => ({});
const askConfirm = async () => true;
const toast = (text, kind) => {if (kind === 'error') throw Error(text);};
const noop = () => {};
const showStarPrompt = noop, loadDashboardStats = noop, loadPayoutProgress = noop;
const loadPayoutQueue = noop, loadCollectorAlerts = noop;
let reloads = 0;
const loadServicesTable = () => {reloads++;};
wirePayoutForm({querySelector: () => item, querySelectorAll: () => [item]}, 'repocket');
(async () => {
    await handlers.submit({preventDefault: noop});
    assert.equal(reloads, 1, 'record');
    await handlers.click();
    assert.equal(reloads, 2, 'remove');
    await confirmPayout('1', 'repocket');
    assert.equal(reloads, 3, 'confirm');
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
    subprocess.run(["node", "-e", script], check=True, timeout=10)


@pytest.mark.skipif(not shutil.which("node"), reason="needs Node")
def test_discontinued_notice_keeps_known_negative_balances():
    script = (
        js_function("discontinuedItem")
        + """
const assert = require('node:assert/strict');
const _canWrite = false, escapeHtml = String;
const removableBoxes = () => [], unreachableBoxes = () => [];
const formatCurrency = (amount, unit) => amount + ' ' + unit;
const notice = (balance, balance_known) =>
    discontinuedItem({name: 'Repocket', balance, balance_known}, []).why;
assert.match(notice(-2, true), /-2 USD/);
assert.match(notice(2), /Balance now.*2 USD/);
assert.doesNotMatch(notice(2), /last recorded balance/);
for (const hidden of [notice(0), notice(null), notice(-2, false)]) assert.doesNotMatch(hidden, /USD/);
"""
    )
    subprocess.run(["node", "-e", script], check=True, timeout=10)


class TestRejectionAsksFirst:
    def test_rejecting_requires_a_confirmation(self):
        """Reject is a hard DELETE with no undo."""
        reject = js_function("rejectPayout")
        assert "askConfirm({" in reject and "danger: true" in reject
        assert "cannot be undone" in reject

    def test_confirming_does_not_ask(self):
        """Confirming is reversible in effect and is the common case."""
        confirm = js_function("confirmPayout")
        assert "askConfirm" not in confirm and "window.confirm" not in confirm


class TestAFailedLookupDoesNotHideThePrompt:
    def test_a_failed_read_is_visible_while_a_newer_read_is_pending(self):
        if not shutil.which("node"):
            pytest.skip("Node is needed to run the payout queue loader")
        source = english_source("app/static/js/app.js")
        loader_state = source[source.index("  let _pendingPayouts") : source.index("  async function loadPayoutQueue")]
        harness = """
const card = { style: {} };
const document = { getElementById: () => card };
const _attentionCount = { payoutsUnknown: false };
const updateAttentionSummary = () => {};
const calls = [];
const api = () => new Promise((resolve, reject) => calls.push({ resolve, reject }));
"""
        check = """
(async () => {
    const older = loadPayoutQueue();
    const newer = loadPayoutQueue();
    calls[0].reject(new Error('test read failed'));
    await older;
    if (!_attentionCount.payoutsUnknown) throw new Error('The failed read was hidden');
    calls[1].resolve({ probable: [] });
    await newer;
    if (_attentionCount.payoutsUnknown) throw new Error('The successful read did not clear the warning');
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        result = subprocess.run(
            ["node", "-e", harness + loader_state + "async " + js_function("loadPayoutQueue") + check],
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        assert result.returncode == 0, result.stderr

    def test_an_api_error_leaves_the_card_alone(self):
        """Unknown is not "nothing pending".

        Hiding the card on a failed fetch would silently drop a question the
        user still owes an answer to.
        """
        queue = js_function("loadPayoutQueue")
        # Only the fetch's own catch, which is the first one in the function.
        catch_block = queue[queue.index("} catch (err) {") : queue.index("if (!pending.length)")]
        assert "return" in catch_block, "a failed fetch must bail out, not fall through"
        assert "display = 'none'" not in catch_block, "hiding the card on an error drops a pending question"


class TestPayoutProgressIsShownWhereTheUserLooks:
    """The "how far off is my payout" number, previously computed for nobody.

    It nearly went into `app/templates/service_detail.html`, which turns out to
    be a DEAD template: no route renders it and nothing references it. The real
    detail view is a modal built by `renderServiceDetail`. A card added to that
    template would have passed every string test in this file and never once
    appeared on screen.
    """

    def test_the_dead_template_is_still_dead(self):
        """If someone wires it up later, this test should fail and be deleted."""
        py = "\n".join(p.read_text(encoding="utf-8") for p in [*(ROOT / "app").rglob("*.py")] if "test" not in p.name)
        assert "service_detail.html" not in py, (
            "service_detail.html is now rendered by something — the payout progress card "
            "should probably live there too, and this test has served its purpose"
        )

    def test_the_card_is_built_by_the_modal_renderer(self):
        render = js_function("renderServiceDetail")
        assert 'id="payout-progress-card"' in render
        assert 'id="payout-progress-body"' in render

    def test_the_modal_asks_for_the_data_after_building_the_container(self):
        """Called before the innerHTML assignment, it would find nothing to fill."""
        detail = js_function("openServiceDetail")
        assert "loadPayoutProgress()" in detail
        assert detail.index("renderServiceDetail") < detail.index("loadPayoutProgress()")

    def test_it_is_exported_so_the_modal_can_reach_it(self):
        app_js = english_source("app/static/js/app.js")
        exported = set(re.findall(r"^\s{4}([A-Za-z_][A-Za-z0-9_]*),\s*$", app_js, re.M))
        assert "loadPayoutProgress" in exported


class TestTheProgressCardKeepsItsUnitsStraight:
    """Caught in a browser: "£3.73" rendered directly above "to the 20 minimum".

    Two halves of one comparison in different units, with a progress bar that
    agreed with neither. Everything in this card is stated in the cashout
    currency the provider's own minimum is declared in.
    """

    def test_it_uses_the_cashout_currency_rather_than_the_display_currency(self):
        source = js_function("loadPayoutProgress")
        assert "card.dataset.currency" in source
        assert "const money =" in source

    def test_the_renderer_passes_that_currency_through(self):
        assert "data-currency=" in js_function("renderServiceDetail")

    def test_it_falls_back_when_a_service_declares_no_cashout_currency(self):
        """Not every catalogued service declares one; the card must still render."""
        assert "unit ?" in js_function("loadPayoutProgress")

    def test_the_bar_is_derived_from_remaining_not_from_a_threshold_key(self):
        """`project()` returns `remaining`, never `threshold` — verified against it."""
        source = js_function("loadPayoutProgress")
        assert "projection.remaining" in source
        assert "projection.threshold" not in source, "that key does not exist in the API response"

    def test_no_bar_is_drawn_when_there_is_no_minimum_to_reach(self):
        """A bar stuck at zero says the wrong thing more loudly than no bar."""
        source = js_function("loadPayoutProgress")
        assert "typeof remaining === 'number'" in source


class TestAConvertedFigureIsNeverFabricated:
    """formatCurrency labelled unconverted USD with the display currency's sign.

    With no rate for the display currency the amount was left in USD and then
    formatted AS that currency, so $24.90 rendered as "£24.90" — not a
    conversion, the same number wearing a different sign. Rates are fetched
    asynchronously, so this hit every figure on the dashboard on every page load
    until they arrived, and hit permanently for any currency with no rate.

    Found by driving a freshly restarted server in a browser. The behavioural
    proof lives in scripts/currency_check.mjs, which exercises the real function
    against controlled rate state; these assert the shape that makes it hold.
    """

    def _format_currency(self) -> str:
        return js_function("formatCurrency")

    def test_the_label_follows_the_conversion_rather_than_the_preference(self):
        source = self._format_currency()
        assert "let currency = 'USD'" in source, "the label must be derived, not assumed"
        assert "currency: _displayCurrency" not in source, (
            "labelling with the preferred currency regardless of whether a rate was applied "
            "is exactly the bug: it prints a USD amount as if it were converted"
        )

    def test_the_currency_is_only_upgraded_when_a_rate_was_actually_applied(self):
        source = self._format_currency()
        applied = source.index("displayAmount = usdAmount * _exchangeRates.fiat[_displayCurrency]")
        assigned = source.index("currency = _displayCurrency")
        assert applied < assigned, "the label is set before the conversion it claims to describe"

    def test_there_is_a_committed_harness_that_proves_the_behaviour(self):
        harness = ROOT / "scripts" / "currency_check.mjs"
        assert harness.exists()
        text = harness.read_text(encoding="utf-8")
        assert "NO rate" in text, "the no-rate case is the one that regressed"
        assert "process.exit" in text, "a harness that cannot fail gates nothing"


class TestTheApproximationIsSuppressedWhenNothingWasConverted:
    def test_the_decision_uses_the_effective_currency(self):
        assert "effectiveDisplayCurrency(nativeCurrency) !== nativeCurrency" in js_function("payoutQueueDetail")

    def test_the_effective_currency_accounts_for_a_missing_fiat_rate(self):
        """A GBP preference with no GBP rate resolves to USD, not GBP."""
        source = js_function("effectiveDisplayCurrency")
        assert "_exchangeRates.fiat[_displayCurrency]" in source
        assert "return 'USD'" in source

    def test_an_unpriced_token_is_left_in_its_own_units(self):
        source = js_function("effectiveDisplayCurrency")
        assert "crypto_usd" in source
        assert "if (!priced) return nativeCurrency" in source


class TestTheChartLabelsAndItsBarsAgree:
    """Reported as a bug; it is not one, and the reason is worth pinning down.

    The dataset holds raw USD, which looks wrong on a euro dashboard until you
    notice the y-axis ticks are formatted through the SAME converter as the
    tooltip. Bars and ticks therefore live in one space and the reading is
    consistent: a bar at raw 24.90 sits against a tick labelled in the display
    currency.

    That consistency is entirely accidental-looking and one line from breaking.
    Converting the data without the ticks — or the ticks without the data —
    would silently misplace every bar against its own axis, which is far harder
    to notice than an obviously wrong number.
    """

    def test_the_tooltip_formats_through_the_shared_converter(self):
        assert "formatCurrency(ctx.parsed.y)" in js_function("renderEarningsChart")

    def test_the_axis_ticks_format_through_the_same_one(self):
        assert "callback: (v) => formatCurrency(v)" in js_function("renderEarningsChart")

    def test_the_data_is_not_pre_converted_behind_the_labels_back(self):
        """Converting the values while the ticks also convert would double it."""
        chart = js_function("loadEarningsChart")
        assert "values = data.map(d => d.amount)" in chart, (
            "if the data is converted here, the axis callback must stop converting too, "
            "or every figure is converted twice"
        )


class TestCredentialHealthWarnsBeforeCollectionStops:
    """Several providers issue session cookies measured in hours.

    When one dies, collection stops and nothing says so — the dashboard keeps
    showing the last balance it managed to read, which is indistinguishable
    from a service that simply is not earning. The endpoint computing this
    shipped in 1.10.x with no consumer, so the warning existed and nobody ever
    saw it.
    """

    def _source(self) -> str:
        # The loader, then the table it draws (credentialHealthHtml).
        return js_function("loadCredentialHealth") + js_function("credentialHealthHtml")

    def test_settings_has_somewhere_to_show_it(self):
        settings = (ROOT / "app" / "templates" / "settings.html").read_text(encoding="utf-8")
        assert 'id="credential-health-card"' in settings
        assert 'id="credential-health-body"' in settings

    def test_it_loads_with_the_rest_of_settings(self):
        assert "loadCollectorAlerts()" in js_function("loadSettings")
        assert "loadCredentialHealth(opts)" in js_function("loadCollectorAlerts")
        assert "loadCredentialHealth()" in js_function("loadCollectors")

    def test_it_is_exported(self):
        app_js = english_source("app/static/js/app.js")
        exported = set(re.findall(r"^\s{4}([A-Za-z_][A-Za-z0-9_]*),\s*$", app_js, re.M))
        assert "loadCredentialHealth" in exported

    def test_the_worst_rows_come_first(self):
        """The only rows worth acting on are the bad ones."""
        source = self._source()
        assert "rows.sort(" in source
        assert "likely_expired" in source

    def test_it_offers_the_durable_alternative_as_the_actual_fix(self):
        """Re-pasting a 2-hour cookie restarts the cycle; the alternative ends it."""
        assert "durable_alternative_missing" in self._source()

    def test_the_update_button_is_owner_only(self):
        """Credentials are owner-gated everywhere else."""
        assert "_isOwner ?" in self._source()

    def test_it_renders_no_credential_value(self):
        """Verified in a browser too: the seeded placeholder never reached the DOM.

        The endpoint is documented as never returning values; this asserts the
        renderer does not start printing one if that ever changes.
        """
        source = self._source()
        for forbidden in ("row.value", "row.secret", "row.password", "row.token"):
            assert forbidden not in source, f"the renderer reads {forbidden}"


class TestRunningCostsAreShownWithoutBeingInvented:
    """fleet/economics and earnings/net, both orphaned since 1.10.x.

    The whole point of these endpoints is that the answer is often "this
    machine is not worth leaving on" or "we cannot tell". Rendering them at all
    is only useful if the uncertainty survives the trip to the screen — a zero
    where the cost is unknown would turn gross into apparent profit, which is
    the exact dishonesty app/power.py exists to prevent.
    """

    def _fleet(self) -> str:
        return english_source("app/templates/fleet.html")

    def test_the_fleet_page_has_somewhere_to_show_it(self):
        page = self._fleet()
        assert 'id="fleet-economics-card"' in page
        assert 'id="fleet-economics-body"' in page

    def test_it_starts_hidden(self):
        """With no tariff the answer is "unknown", and saying so daily is noise."""
        page = self._fleet()
        card = page[page.index('id="fleet-economics-card"') - 120 :][:260]
        assert "display:none" in card.replace(" ", "")

    def test_it_loads_with_the_rest_of_the_fleet_page(self):
        assert "loadFleetEconomics()" in self._fleet()

    def test_an_unknown_cost_renders_as_unknown_not_as_zero(self):
        """A zero cost makes gross look like profit."""
        page = self._fleet()
        assert "v == null ? '—'" in page.replace('"', "'"), "money() must distinguish null from 0"

    def test_the_backend_sentence_is_rendered_rather_than_reworded(self):
        """Every branch already states its own uncertainty precisely.

        A rent row is said again from the same backend key, only with its
        amounts in the viewer's currency, so it is not reworded either.
        """
        page = self._fleet()
        assert "esc(said(m))" in page
        assert "if (!s) return m.summary;" in page
        assert "return t(s.key, params) + tail;" in page

    def test_only_attributable_service_costs_are_listed(self):
        assert "s.cost_attributable" in self._fleet()

    def test_what_was_withheld_is_counted_out_loud(self):
        """Dropping rows silently would read as "these services cost nothing"."""
        page = self._fleet()
        assert "withheld" in page
        assert "still counted in the machine totals" in page

    def test_the_break_even_tariff_is_shown_in_the_tariff_unit(self):
        """A price per kWh, not money: toFixed(3) and the returned code.

        CP.formatCurrency would display-convert it, so a EUR tariff read by a
        USD viewer would print a dollar price next to a euro bill.
        """
        page = self._fleet()
        block = page[page.index("const breakEven = m =>") :][:900]
        assert "m.break_even_tariff" in block
        assert "toFixed(3)" in block
        assert "be.currency" in block
        assert "formatCurrency" not in block
        assert "breakEven(m)" in page.replace("const breakEven = m =>", "")

    def test_you_pay_is_only_compared_in_one_currency(self):
        block = self._fleet()
        block = block[block.index("const breakEven = m =>") :][:900]
        assert "economics.tariff_currency === be.currency" in block

    def test_the_heat_setting_posts_its_months_under_the_row_prefix(self):
        page = self._fleet()
        assert "[`${prefix}_heat_months`]: months.join(',')" in page
        assert "Pick the months you heat" in page
        assert "m.heat_prefix" in page
        assert "m.break_even_tariff_heating" in page

    def test_device_draw_is_saved_under_its_own_config_prefix(self):
        page = self._fleet()
        assert "m.kind === 'device'" in page
        assert 'class="form-input power-device-watts"' in page
        assert "`power_device_${input.dataset.slug}_watts`" in page
        assert "!deviceSlugs.has(s.platform)" in page


class TestTheDeployStepWarnsBeforeItActs:
    """deploy-risk and preflight, the last two orphaned endpoints.

    Both were computed since 1.10.x and asked by nothing, which is the worst
    place for them: the backend knew that a second instance behind one IP can
    make a provider forfeit the account balance, and the deploy button never
    mentioned it.
    """

    def test_the_risk_notice_is_built_into_the_service_modal(self):
        render = js_function("renderServiceDetail")
        assert 'id="deploy-risk-card"' in render
        assert 'id="deploy-risk-body"' in render

    def test_the_modal_asks_for_it(self):
        assert "loadDeployRisk()" in js_function("openServiceDetail")

    def test_the_setup_wizard_shows_it_before_its_deploy_button(self):
        """A catalog Add goes straight to the wizard, never through the modal."""
        form = js_function("renderServiceSetupForm")
        assert 'class="deploy-risk-card' in form
        assert form.index("deploy-risk-card") < form.index('data-action="deployService"')
        assert "loadDeployRisk()" in js_function("loadWizardSetupForms")

    def test_undocumented_is_not_rendered_as_safe(self):
        """`documented: false` means nobody checked, not that there is no risk.

        Collapsing that distinction would undo the whole design of
        app/lan_isolation.py, which goes out of its way to preserve it.
        """
        assert "attribution.documented ?" in js_function("fillDeployRisk")

    def test_every_deploy_path_goes_through_the_preflight_gate(self):
        """_deployToWorkers is the single chokepoint for both deploy buttons."""
        assert "_confirmPreflight(slug, workerIds, counts)" in js_function("_deployToWorkers")

    def test_only_serious_findings_interrupt(self):
        """Advisory notes on every deploy would train people to click through."""
        source = js_function("_confirmPreflight")
        predicate = re.search(r"\.filter\(f\s*=>\s*([^\n]+)\)", source)
        assert predicate, "expected a finding filter before the confirmation"
        assert {clause.strip() for clause in predicate[1].split("||")} == {
            "f.verdict === 'will_earn_nothing'",
            "f.kind === 'hosting_note'",
            "a.blocking",
        }

    def test_it_warns_rather_than_blocks(self):
        """The assessment itself reports blocking=false and says so."""
        source = js_function("_confirmPreflight")
        assert "askConfirm(" in source
        assert "Deploy anyway?" in source


class TestTheUiNeverInventsDataItCouldNotFetch:
    """Two places turned a failed request into a confident number or a dead click.

    Both were found by the user-story audit and both are the same mistake in
    different costumes: the code had no value, so it made one up.
    """

    def test_a_failed_chart_fetch_does_not_draw_a_month_of_zeros(self):
        """It fabricated one bar per day at 0.00, with real-money axes.

        The user read "I earned nothing every day for a month" when the browser
        simply could not reach the server. Of everywhere in this app that could
        render unknown as a number, this was the largest on screen.
        """
        source = js_function("loadEarningsChart")
        catch = source[source.index("} catch (err) {") :]
        assert "values.push(0)" not in catch, "the chart still fabricates zeros on failure"
        assert "Generate placeholder data" not in catch

    def test_it_says_the_figures_are_missing_rather_than_zero(self):
        source = js_function("loadEarningsChart")
        assert "not a reading of zero" in source

    def test_an_existing_chart_is_left_alone_rather_than_zeroed(self):
        """Stale real data beats invented data."""
        source = js_function("loadEarningsChart")
        catch = source[source.index("} catch (err) {") :]
        assert "if (!earningsChart" in catch, "a failed refresh must not wipe a chart that already has real data"

    def test_the_retry_uses_a_delegated_action(self):
        """CSP forbids inline handlers; an onclick here would never fire."""
        source = js_function("loadEarningsChart")
        assert 'data-action="loadEarningsChart"' in source
        assert "onclick=" not in source


class TestTheRowActionsPassAnArgumentNotASyntaxFragment:
    """`data-a1` carried inline-onclick argument syntax: `'slug', 1`.

    Another leftover from the inline-handler migration. delegate.js reads each
    `data-aN` as ONE raw string, so the whole fragment — quote, slug, comma,
    worker id — arrived as the `slug` parameter and `workerId` was undefined.
    Every request became `/api/services/'bitping', 1/...`, which the worker
    correctly 404s.

    It hit Logs, Restart and Stop, on the main row and the per-node sub-rows, for
    every deployed service. Nothing errored visibly except the logs modal, so a
    dashboard whose Stop button silently did nothing looked perfectly healthy.
    """

    def test_no_data_a_attribute_opens_with_a_quoted_interpolation(self):
        """The whole class, not just the one instance.

        Matches `data-aN="'${` specifically. A bare `data-aN="'` also appears in
        legitimate string concatenation, where that quote closes the JS string
        and the value follows — `... data-a1="' + escapeHtml(x) + '"`. The
        onclick leftover is the one that opens a template interpolation with a
        quote still pending, which is never a value.
        """
        import re

        for path in [*JS, *TEMPLATES]:
            text = without_comments(path.read_text(encoding="utf-8"))
            assert not re.search(r"""data-a[123]=["']'\$\{""", text), (
                f"{path.name} builds a data-a* value as an onclick argument list; "
                "delegate.js passes it through verbatim as one string"
            )

    def test_the_worker_id_travels_as_its_own_attribute(self):
        app_js = without_comments(english_source("app/static/js/app.js"))
        assert 'data-a2="${inst.worker_id}"' in app_js

    def test_an_absent_worker_emits_no_second_argument(self):
        """`data-a2=""` would be passed as a real workerId.

        delegate.js stops collecting at the first undefined `data-aN`, so the
        single-worker case has to omit the attribute entirely rather than
        render it empty — an empty string is not None to `workerId != null`.
        """
        app_js = without_comments(english_source("app/static/js/app.js"))
        assert 'data-a2=""' not in app_js


class TestTheWizardSelectionIsVisible:
    """`data-a2="this"` passed the literal STRING "this".

    A leftover from the inline-handler migration, where `this` really was the
    element. delegate.js reads arguments from `dataset`, whose values are always
    strings, so the handler threw on `.classList` — AFTER mutating the
    selection. A click therefore selected a service invisibly, and a second
    click deselected it just as invisibly, leaving the user staring at cards
    that never highlight and a Next button that says nothing is selected.
    """

    def test_the_handler_resolves_its_own_element(self):
        source = js_function("toggleWizardService")
        assert "document.querySelector" in source

    def test_it_no_longer_takes_an_element_argument(self):
        source = js_function("toggleWizardService")
        first_line = source.split("\n")[0]
        assert "el)" not in first_line and "elem)" not in first_line, (
            "an element cannot be passed through a data-* attribute; only strings survive"
        )

    def test_the_markup_no_longer_pretends_to_pass_one(self):
        app_js = without_comments(english_source("app/static/js/app.js"))
        assert 'data-a2="this"' not in app_js

    def test_no_data_action_anywhere_tries_to_pass_this(self):
        """The whole class, not just the one instance."""
        import re

        for path in [*JS, *TEMPLATES]:
            text = without_comments(path.read_text(encoding="utf-8"))
            assert not re.search(r'data-a[123]="this"', text), f"{path.name} passes the string 'this' as an argument"


def test_dashboard_all_clear_is_scoped_to_service_alerts_and_payouts():
    summary = js_function("updateAttentionSummary")
    assert "Nothing needs you" not in summary
    assert summary.count("No service alerts or pending payouts.") == 2
    assert "boxes reporting" in summary

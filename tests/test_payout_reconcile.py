"""The reconciliation module must be incapable of the accusation it exists to avoid.

CashPilot-l09j. The tempting feature -- "your balance is lower than your
recorded earnings, so this service is not paying you" -- is wrong, because
withdrawing money produces exactly that picture. These tests pin the refusal
rather than the happy path, because the refusal is the whole point.
"""

from decimal import Decimal

import pytest

from app import payout_reconcile as pr


def obs(*pairs):
    return [pr.Observation(day=d, amount=Decimal(str(a)), currency="KAS") for d, a in pairs]


#: One reading a day, as CashPilot records them: 0 on 1 July, 5 from 10 July,
#: 12 on 20 July. A day with no reading ends a run (see _held_above).
RISING_LONG = obs(
    *zip(
        [f"2026-07-{d:02d}" for d in range(1, 21)],
        [0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 9, 10, 11, 11, 12],
        strict=True,
    )
)

#: A service that pays by itself once 5 units have accrued, in the unit the
#: balance is recorded in. RISING_LONG holds above 5 for 9 days.
AUTO = pr.PayoutTerms(automatic=True, minimum=Decimal("5"), currency="KAS")


class TestItCannotSeeABalanceAtAll:
    def test_reconcile_takes_no_balance_parameter(self):
        """The wrong inference must not be expressible through the interface.

        This is a structural guarantee, not a stylistic one: if a balance can
        never be passed in, no caller can ask this module to compare against
        one, however much they want to.
        """
        import inspect

        params = set(inspect.signature(pr.reconcile).parameters)
        assert params == {"address", "observations", "receipts", "terms", "unchecked"}
        assert not any("balance" in p or "amount" in p for p in params)


class TestAbsentIsNotEmpty:
    """receipts=None (could not look) and receipts=[] (looked, nothing) differ."""

    def test_none_receipts_is_never_a_finding(self):
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=None)
        assert v["state"] == pr.NO_KEY
        assert v["is_finding"] is False

    def test_empty_receipts_with_the_same_inputs_IS_a_finding(self):
        """The control that gives the test above its meaning.

        Identical address and identical earnings history; only the receipts
        argument changes from None to []. If these two ever returned the same
        verdict, the module would be treating "we did not look" as "nothing
        arrived" -- the exact confusion it is built to prevent.
        """
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=AUTO)
        assert v["state"] == pr.NOTHING_EVER_ARRIVED
        assert v["is_finding"] is True

    def test_the_two_differ(self):
        a = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=None)
        b = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=AUTO)
        assert a["state"] != b["state"]
        assert a["is_finding"] != b["is_finding"]


class TestWithdrawalIsNotEvidenceOfNonPayment:
    def test_receipts_present_is_never_a_finding_however_small(self):
        """A user who withdrew everything still has receipts.

        This is the scenario the tempting feature gets wrong: the address holds
        nothing now, yet the service paid correctly. Because this module reads
        receipts and not balances, the case cannot even arise -- but it is
        asserted so that a future change reintroducing a balance is caught.
        """
        v = pr.reconcile(
            address="0xabc",
            observations=RISING_LONG,
            receipts=[{"hash": "0x1", "value": "1"}],
        )
        assert v["state"] == pr.RECEIPTS_SEEN
        assert v["is_finding"] is False

    def test_one_ancient_receipt_still_suppresses_the_finding(self):
        """ "Has it EVER arrived" is the question, so any receipt answers yes."""
        v = pr.reconcile(
            address="0xabc",
            observations=RISING_LONG,
            receipts=[{"hash": "0x1", "day": "2020-01-01"}],
        )
        assert v["is_finding"] is False


class TestItRefusesToSpeakTooSoon:
    def test_too_few_observations(self):
        v = pr.reconcile(
            address="0xabc",
            observations=obs(("2026-07-01", 0), ("2026-07-20", 9)),
            receipts=[],
            terms=AUTO,
        )
        assert v["state"] == pr.INSUFFICIENT_HISTORY
        assert v["is_finding"] is False

    def test_rose_but_over_too_short_a_span(self):
        """A service that started earning yesterday has not had a chance to pay."""
        v = pr.reconcile(
            address="0xabc",
            observations=obs(("2026-07-01", 0), ("2026-07-02", 3), ("2026-07-03", 6)),
            receipts=[],
            terms=AUTO,
        )
        assert v["state"] == pr.INSUFFICIENT_HISTORY
        assert v["is_finding"] is False

    def test_flat_earnings_are_nothing_to_reconcile(self):
        v = pr.reconcile(
            address="0xabc",
            observations=obs(*[(f"2026-07-{d:02d}", 6) for d in range(1, 11)]),
            receipts=[],
            terms=AUTO,
        )
        assert v["state"] == pr.NO_EARNINGS_CLAIMED
        assert v["is_finding"] is False

    def test_a_blip_that_reverted_is_not_a_sustained_claim(self):
        """Ends where it started: no accrual was actually claimed."""
        v = pr.reconcile(
            address="0xabc",
            observations=obs(
                *zip([f"2026-07-{d:02d}" for d in range(1, 11)], [6, 7, 8, 9, 9, 8, 7, 6, 6, 6], strict=True)
            ),
            receipts=[],
            terms=AUTO,
        )
        assert v["state"] == pr.BELOW_MINIMUM
        assert v["is_finding"] is False

    def test_a_day_with_no_reading_ends_the_run(self):
        """Nobody saw the balance that day: it may have dropped and refilled."""
        days = [f"2026-07-{d:02d}" for d in range(1, 13) if d != 6]
        v = pr.reconcile(
            address="0xabc", observations=obs(*[(d, 6 + i) for i, d in enumerate(days)]), receipts=[], terms=AUTO
        )
        assert v["state"] == pr.BELOW_MINIMUM and not v["is_finding"]

    def test_consecutive_days_above_the_minimum_are_one_run(self):
        days = [f"2026-07-{d:02d}" for d in range(1, 13)]
        v = pr.reconcile(
            address="0xabc", observations=obs(*[(d, 6 + i) for i, d in enumerate(days)]), receipts=[], terms=AUTO
        )
        assert v["is_finding"] and v["held_days"] == 11

    def test_a_day_exactly_on_the_minimum_ends_the_run(self):
        """At the minimum the service may have just paid and refilled: only above counts."""
        # Rising every day, so only the first day being ON the minimum keeps
        # the run one day short of a week.
        days = [f"2026-07-{d:02d}" for d in range(1, 9)]
        amounts = [5, 6, 7, 8, 9, 10, 11, 12]
        v = pr.reconcile(address="0xabc", observations=obs(*zip(days, amounts, strict=True)), receipts=[], terms=AUTO)
        assert v["state"] == pr.BELOW_MINIMUM and not v["is_finding"]

    def test_older_readings_before_a_gap_do_not_judge_the_newest_run(self):
        """An older, higher reading or one in another unit says nothing about now."""
        run = [(f"2026-07-{d:02d}", 6 + d) for d in range(10, 18)]
        higher = obs(("2026-07-01", 99), *run)
        other_unit = [pr.Observation(day="2026-07-01", amount=Decimal("1"), currency="USD"), *obs(*run)]
        for o in (higher, other_unit):
            v = pr.reconcile(address="0xabc", observations=o, receipts=[], terms=AUTO)
            assert v["is_finding"] and v["held_days"] == 7, v

    def test_a_drop_above_the_minimum_ends_the_run(self):
        """The balance only grows until money leaves: a drop restarts the week."""
        days = [f"2026-07-{d:02d}" for d in range(1, 13)]
        amounts = [6, 7, 8, 9, 10, 7, 8, 9, 10, 11, 12, 13]
        v = pr.reconcile(address="0xabc", observations=obs(*zip(days, amounts, strict=True)), receipts=[], terms=AUTO)
        assert v["state"] == pr.BELOW_MINIMUM and not v["is_finding"]
        longer = obs(*zip([*days, "2026-07-13"], [*amounts, 14], strict=True))
        v = pr.reconcile(address="0xabc", observations=longer, receipts=[], terms=AUTO)
        assert v["is_finding"] and v["held_days"] == 7

    def test_a_reading_in_another_unit_ends_the_run(self):
        days = [f"2026-07-{d:02d}" for d in range(1, 13)]
        o = obs(*[(d, 6 + i) for i, d in enumerate(days)])
        o[5] = pr.Observation(day=o[5].day, amount=o[5].amount, currency="USD")
        v = pr.reconcile(address="0xabc", observations=o, receipts=[], terms=AUTO)
        assert v["state"] == pr.BELOW_MINIMUM and not v["is_finding"]

    def test_unparseable_days_refuse_rather_than_assume(self):
        """A bad date must not be treated as a wide enough window."""
        v = pr.reconcile(
            address="0xabc",
            observations=obs(("not-a-date", 0), ("also-bad", 5), ("still-bad", 12)),
            receipts=[],
            terms=AUTO,
        )
        assert v["is_finding"] is False


class TestNoAddress:
    @pytest.mark.parametrize("addr", [None, ""])
    def test_no_address_is_not_applicable(self, addr):
        v = pr.reconcile(address=addr, observations=RISING_LONG, receipts=[])
        assert v["state"] == pr.NOT_APPLICABLE
        assert v["is_finding"] is False


class TestExactlyOneVerdictAccuses:
    def test_only_nothing_ever_arrived_is_a_finding(self):
        """A verdict added later must default to not being an accusation.

        Enumerated from the module rather than a hand-kept list, so a new
        constant is covered the day it is added.
        """
        states = {
            v
            for k, v in vars(pr).items()
            if k.isupper() and isinstance(v, str) and not k.startswith("_") and not k.startswith("MIN_")
        }
        accusing = {s for s in states if pr._verdict(s, "x")["is_finding"]}
        assert accusing == {pr.NOTHING_EVER_ARRIVED}, f"exactly one verdict may be a finding; got {accusing}"


class TestASilentAddressNeedsAPayoutToHaveBeenDue:
    """Nothing arrived is a finding only when the service owed a payout.

    Each test changes ONE input from the finding in
    TestAbsentIsNotEmpty.test_empty_receipts_with_the_same_inputs_IS_a_finding,
    so each one shows that input alone is what stops the accusation.
    """

    def test_a_service_that_pays_on_request_is_never_accused(self):
        terms = pr.PayoutTerms(automatic=False, minimum=Decimal("5"), currency=None)
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=terms)
        assert v["state"] == pr.PAID_ON_REQUEST
        assert v["is_finding"] is False

    def test_no_terms_means_no_finding(self):
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[])
        assert v["state"] == pr.TERMS_UNKNOWN
        assert v["is_finding"] is False

    def test_terms_without_a_unit_are_not_compared(self):
        terms = pr.PayoutTerms(automatic=True, minimum=Decimal("5"), currency=None)
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=terms)
        assert v["state"] == pr.TERMS_UNKNOWN

    def test_an_unknown_minimum_means_no_finding(self):
        terms = pr.PayoutTerms(automatic=True, minimum=None, currency=None)
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=terms)
        assert v["state"] == pr.TERMS_UNKNOWN

    def test_a_balance_below_the_minimum_is_not_owed(self):
        """Rose for 19 days, but never reached the 20-unit minimum."""
        terms = pr.PayoutTerms(automatic=True, minimum=Decimal("20"), currency="KAS")
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=terms)
        assert v["state"] == pr.BELOW_MINIMUM
        assert v["is_finding"] is False

    def test_reaching_the_minimum_only_days_ago_is_not_overdue(self):
        terms = pr.PayoutTerms(automatic=True, minimum=Decimal("12"), currency="KAS")
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=terms)
        assert v["state"] == pr.BELOW_MINIMUM

    def test_a_drop_below_the_minimum_restarts_the_clock(self):
        """A drop is a payout somewhere, or a reset: the week starts again after it."""
        o = obs(("2026-07-01", 6), ("2026-07-05", 9), ("2026-07-12", 1), ("2026-07-14", 6), ("2026-07-16", 8))
        v = pr.reconcile(address="0xabc", observations=o, receipts=[], terms=AUTO)
        assert v["state"] == pr.BELOW_MINIMUM

    def test_a_minimum_in_another_unit_is_not_compared(self):
        """5 USD is not 5 MYST."""
        o = [pr.Observation(day=x.day, amount=x.amount, currency="MYST") for x in RISING_LONG]
        terms = pr.PayoutTerms(automatic=True, minimum=Decimal("5"), currency="USD")
        v = pr.reconcile(address="0xabc", observations=o, receipts=[], terms=terms)
        assert v["state"] == pr.TERMS_UNKNOWN

    def test_the_same_unit_is_compared_whatever_its_case(self):
        o = [pr.Observation(day=x.day, amount=x.amount, currency="myst") for x in RISING_LONG]
        terms = pr.PayoutTerms(automatic=True, minimum=Decimal("5"), currency="MYST")
        v = pr.reconcile(address="0xabc", observations=o, receipts=[], terms=terms)
        assert v["state"] == pr.NOTHING_EVER_ARRIVED

    def test_a_sum_of_several_payees_proves_no_one_reached_the_minimum(self):
        """Three nodes with 4 each add up to 12, and none of them is owed 5."""
        terms = pr.PayoutTerms(automatic=True, minimum=Decimal("5"), currency="KAS", single_payee=False)
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=[], terms=terms)
        assert v["state"] == pr.TERMS_UNKNOWN

    def test_a_reason_other_than_no_key_is_reported_as_not_checked(self):
        v = pr.reconcile(address="0xabc", observations=RISING_LONG, receipts=None, terms=AUTO, unchecked="timeout")
        assert v["state"] == pr.NOT_CHECKED
        assert v["is_finding"] is False

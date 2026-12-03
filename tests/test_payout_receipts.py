"""CashPilot-l09j: reading what ARRIVED at a payout address.

The reader may answer "nothing ever arrived" only when the explorer gave a
complete, well-formed answer. Every other outcome is "could not tell". Several
cases below are the exact inputs an adversarial review used to get a wrong
answer out of an earlier version.
"""

from __future__ import annotations

import asyncio
import json
import re
from pathlib import Path
from unittest.mock import AsyncMock, patch

import httpx
import pytest

from app import payout_receipts as rc

EVM = "0x" + "ab" * 20
OTHER = "0x" + "cd" * 20
BTC = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq"
KAS = "kaspa:qqkqkzjvr7zwxxmjxjkmxxdwju9kjs6e9u82uh59z07vgaks6gg62v8707g73"
KEY = "dummy-key-123"


@pytest.fixture(autouse=True)
def _fresh(monkeypatch):
    from app import onchain

    rc.reset_state()
    onchain.reset_state()
    monkeypatch.setattr(rc, "ETHERSCAN_PACE", 0)
    monkeypatch.delenv("CASHPILOT_ETHERSCAN_API_KEY", raising=False)
    for chain in ("BITCOIN", "KASPA", "ETHEREUM", "POLYGON"):
        monkeypatch.delenv(f"CASHPILOT_ONCHAIN_URL_{chain}", raising=False)
    yield
    rc.reset_state()
    onchain.reset_state()


async def _read(chain, address, handler):
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        return await rc.receipts(chain, address, client=client)


def _stats(funded, funded_sum, spent=0, spent_sum=0, tx_count=None):
    return {
        "tx_count": funded if tx_count is None else tx_count,
        "funded_txo_count": funded,
        "funded_txo_sum": funded_sum,
        "spent_txo_count": spent,
        "spent_txo_sum": spent_sum,
    }


def _esplora(chain_stats, mempool_stats=None, address=BTC):
    def handler(request):
        return httpx.Response(
            200, json={"address": address, "chain_stats": chain_stats, "mempool_stats": mempool_stats or _stats(0, 0)}
        )

    return handler


@pytest.mark.anyio
class TestBitcoin:
    async def test_an_address_never_funded_is_a_known_no(self):
        r = await _read("bitcoin", BTC, _esplora(_stats(0, 0)))
        assert (r["state"], r["arrived"]) == (rc.KNOWN, False)

    async def test_a_confirmed_funding_is_a_known_yes(self):
        r = await _read("bitcoin", BTC, _esplora(_stats(1, 5000)))
        assert (r["state"], r["arrived"]) == (rc.KNOWN, True)

    async def test_a_payment_only_in_the_mempool_is_not_decided(self):
        """It can be evicted: neither yes nor no."""
        r = await _read("bitcoin", BTC, _esplora(_stats(0, 0), _stats(1, 5000)))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None

    async def test_an_incomplete_fresh_read_preserves_the_cached_answer(self, monkeypatch):
        clock = [1000.0]
        monkeypatch.setattr(rc, "_now", lambda: clock[0])
        cached = await _read("bitcoin", BTC, _esplora(_stats(0, 0)))
        clock[0] += rc.NEGATIVE_TTL - 1
        responses = iter((_esplora(_stats(0, 0), _stats(1, 1000)), _esplora(_stats(1, 1000))))

        def explorer(request):
            return next(responses)(request)

        async with httpx.AsyncClient(transport=httpx.MockTransport(explorer)) as client:
            fresh = await rc.receipts("bitcoin", BTC, client=client, fresh=True)
            next_read = await rc.receipts("bitcoin", BTC, client=client)
            retry = await rc.receipts("bitcoin", BTC, client=client, fresh=True)
            clock[0] += 2
            after_expiry = await rc.receipts("bitcoin", BTC, client=client)
            clock[0] += 60
            after_cooldown = await rc.receipts("bitcoin", BTC, client=client, fresh=True)
        assert cached["arrived"] is False
        assert fresh["state"] == rc.UNREACHABLE and fresh["reason"] == "incomplete"
        assert next_read == cached
        assert retry == fresh
        assert after_expiry == fresh
        assert after_cooldown["arrived"] is True

    async def test_simultaneous_fresh_reads_do_not_duplicate_a_request(self):
        await _read("bitcoin", BTC, _esplora(_stats(0, 0)))
        started, release = asyncio.Event(), asyncio.Event()
        calls = 0

        async def explorer(request):
            nonlocal calls
            calls += 1
            if calls == 1:
                started.set()
                await release.wait()
                return _esplora(_stats(1, 1000))(request)
            return _esplora(_stats(0, 0))(request)

        async with httpx.AsyncClient(transport=httpx.MockTransport(explorer)) as client:
            first = asyncio.create_task(rc.receipts("bitcoin", BTC, client=client, fresh=True))
            await started.wait()
            try:
                concurrent = await rc.receipts("bitcoin", BTC, client=client, fresh=True)
            finally:
                release.set()
            assert (await first)["arrived"] is True
        assert concurrent["state"] == rc.UNREACHABLE
        assert calls == 1

    @pytest.mark.parametrize(
        "stats",
        [
            _stats(0, 150000, 1, 150000),  # funded value with no funded outputs
            _stats(1, 5000, 0, 5000),  # spent value with no spent outputs
            _stats(True, 1),  # True is an int in Python, not a count
            _stats(-1, 0),
            _stats("1", 5000),
            _stats(0, 0, 1, 5),  # spent value it never received
            _stats(1, 5000, 2, 5000),  # more outputs spent than received
            _stats(1, 5000, 1, 6000),  # more value spent than received
            _stats(1, 5000, tx_count=[]),
            _stats(1, 5000, tx_count=None) | {"tx_count": None},
        ],
    )
    async def test_counts_and_sums_that_disagree_are_not_believed(self, stats):
        r = await _read("bitcoin", BTC, _esplora(stats))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None

    async def test_zero_value_outputs_are_valid_history(self):
        """Bitcoin allows zero-value outputs: a count with a zero sum is not malformed."""
        r = await _read("bitcoin", BTC, _esplora(_stats(1, 0)))
        assert (r["state"], r["arrived"]) == (rc.KNOWN, False)
        r = await _read(
            "bitcoin",
            "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4",
            _esplora(_stats(2, 5000, 1, 0), address="bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"),
        )
        assert (r["state"], r["arrived"]) == (rc.KNOWN, True)

    @pytest.mark.parametrize(
        "mempool",
        [
            _stats(0, 0, 2, 5000),  # pending spends of outputs that do not exist
            _stats(0, 0, 1, 9000),  # pending spends worth more than was received
        ],
    )
    async def test_pending_spending_must_fit_what_was_received(self, mempool):
        r = await _read("bitcoin", BTC, _esplora(_stats(1, 5000), mempool))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None

    async def test_confirmed_spending_must_fit_confirmed_funding_even_with_pending_funds(self):
        """Pending funding must not cover for a confirmed history that overspends."""
        r = await _read("bitcoin", BTC, _esplora(_stats(1, 5000, 2, 5000), _stats(1, 10)))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None

    async def test_an_answer_for_another_address_is_not_believed(self):
        r = await _read("bitcoin", BTC, _esplora(_stats(0, 0), address="bc1qother"))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None


@pytest.mark.anyio
class TestKaspa:
    """The public indexer can prune history, so only a balance proves a receipt."""

    async def test_a_balance_above_zero_shows_a_receipt(self):
        r = await _read("kaspa", KAS, lambda req: httpx.Response(200, json={"address": KAS, "balance": 5}))
        assert (r["state"], r["arrived"]) == (rc.KNOWN, True)

    async def test_a_zero_balance_is_never_a_known_no(self):
        r = await _read("kaspa", KAS, lambda req: httpx.Response(200, json={"address": KAS, "balance": 0}))
        assert r["arrived"] is None and r["state"] != rc.KNOWN

    async def test_a_failure_is_could_not_tell(self):
        r = await _read("kaspa", KAS, lambda req: httpx.Response(503))
        assert r["arrived"] is None

    async def test_a_failed_read_and_a_zero_balance_give_different_reasons(self):
        """Retrying helps after a failure; it cannot help with a zero balance."""
        from app import onchain

        failed = await _read("kaspa", KAS, lambda req: httpx.Response(503))
        onchain.reset_state()  # the balance reader backs off after a failure too
        zero = await _read("kaspa", KAS, lambda req: httpx.Response(200, json={"address": KAS, "balance": 0}))
        assert failed["reason"] == "explorer_failed"
        assert zero["reason"] == "kaspa_history"


def _etherscan(answers):
    """answers: action -> the JSON body Etherscan returns (or an exception to raise)."""
    seen = []

    def handler(request):
        action = request.url.params["action"]
        seen.append((action, request.url.params.get("chainid")))
        answer = answers.get(action, EMPTY)
        if isinstance(answer, Exception):
            raise answer
        return httpx.Response(200, json=answer)

    handler.seen = seen
    return handler


EMPTY = {"status": "0", "message": "No transactions found", "result": []}


def _rows(*rows):
    return {"status": "1", "message": "OK", "result": list(rows)}


def _tx(**fields):
    row = {"to": EVM, "from": OTHER, "value": "1", "isError": "0", "txreceipt_status": "1"}
    row.update(fields)
    return row


@pytest.mark.anyio
class TestEvm:
    @pytest.fixture(autouse=True)
    def _key(self, monkeypatch):
        monkeypatch.setenv("CASHPILOT_ETHERSCAN_API_KEY", KEY)

    async def test_without_a_key_nothing_is_asked(self, monkeypatch):
        monkeypatch.delenv("CASHPILOT_ETHERSCAN_API_KEY")

        def boom(request):  # pragma: no cover - the point is that it never runs
            raise AssertionError("asked Etherscan without a key")

        r = await _read("polygon", EVM, boom)
        assert r["state"] == rc.NO_KEY and r["arrived"] is None

    async def test_every_list_empty_is_a_known_no(self):
        """Written out here, not read from the module: dropping a list must fail."""
        h = _etherscan({})
        r = await _read("ethereum", EVM, h)
        assert (r["state"], r["arrived"]) == (rc.KNOWN, False)
        assert sorted(a for a, _ in h.seen) == sorted(
            [
                "tokentx",
                "tokennfttx",
                "token1155tx",
                "txlist",
                "txlistinternal",
                "getminedblocks",
                "getminedblocks",
                "txsBeaconWithdrawal",
            ]
        )
        h = _etherscan({})
        await _read("polygon", EVM, h)
        assert sorted(a for a, _ in h.seen) == sorted(
            ["tokentx", "tokennfttx", "token1155tx", "txlist", "txlistinternal", "getminedblocks"]
        )

    async def test_an_uncle_reward_is_a_receipt(self):
        """Before the Merge an uncle earned a reward, listed only with blocktype=uncles."""

        def handler(request):
            params = request.url.params
            if params["action"] == "getminedblocks" and params.get("blocktype") == "uncles":
                return httpx.Response(200, json=_rows({"blockNumber": "1", "timeStamp": "1", "blockReward": "7"}))
            return httpx.Response(200, json=EMPTY)

        r = await _read("ethereum", EVM, handler)
        assert r["arrived"] is True

    async def test_a_block_reward_is_a_receipt(self):
        """A block producer is credited with no transaction at all."""
        params = []

        def handler(request):
            action = request.url.params["action"]
            params.append(dict(request.url.params))
            if action == "getminedblocks":
                return httpx.Response(200, json=_rows({"blockNumber": "1", "timeStamp": "1", "blockReward": "7"}))
            return httpx.Response(200, json=EMPTY)

        r = await _read("ethereum", EVM, handler)
        assert r["arrived"] is True
        assert next(p for p in params if p["action"] == "getminedblocks")["blocktype"] == "blocks"

    async def test_polygon_uses_its_own_chain_id(self):
        h = _etherscan({})
        await _read("polygon", EVM, h)
        assert {c for _, c in h.seen} == {"137"}

    async def test_an_incoming_token_transfer_is_a_yes(self):
        r = await _read(
            "ethereum",
            EVM,
            _etherscan({"tokentx": _rows({"from": OTHER, "to": EVM.upper().replace("0X", "0x"), "value": "5"})}),
        )
        assert r["arrived"] is True

    async def test_a_beacon_withdrawal_is_a_receipt(self):
        """An address funded only by validator withdrawals has no transactions."""
        r = await _read("ethereum", EVM, _etherscan({"txsBeaconWithdrawal": _rows({"address": EVM, "amount": "32"})}))
        assert r["arrived"] is True

    async def test_a_contract_created_at_the_address_is_a_receipt(self):
        row = {"from": OTHER, "to": "", "contractAddress": EVM, "type": "create", "value": "42", "isError": "0"}
        r = await _read("ethereum", EVM, _etherscan({"txlistinternal": _rows(row)}))
        assert r["arrived"] is True

    async def test_a_funded_creation_transaction_is_a_receipt(self):
        row = _tx(to="", contractAddress=EVM, value="42")
        r = await _read("polygon", EVM, _etherscan({"txlist": _rows(row)}))
        assert r["arrived"] is True

    @pytest.mark.parametrize(
        ("action", "row"),
        [
            ("tokennfttx", {"to": EVM, "from": OTHER, "tokenID": "7"}),
            ("token1155tx", {"to": EVM, "from": OTHER, "tokenID": "7", "tokenValue": "3"}),
        ],
    )
    async def test_an_nft_transfer_in_is_a_receipt(self, action, row):
        """An address that only ever received an NFT must not read as "nothing received"."""
        for chain in ("ethereum", "polygon"):
            rc.reset_state()
            r = await _read(chain, EVM, _etherscan({action: _rows(row)}))
            assert r["arrived"] is True, chain

    async def test_an_erc1155_transfer_of_nothing_is_not_a_receipt(self):
        row = {"to": EVM, "from": OTHER, "tokenID": "7", "tokenValue": "0"}
        h = _etherscan({"token1155tx": _rows(row)})
        r = await _read("ethereum", EVM, h)
        assert (r["state"], r["arrived"]) == (rc.KNOWN, False)
        assert "token1155tx" in [a for a, _ in h.seen], "the fixture must have been read"

    @pytest.mark.parametrize(
        ("action", "row"),
        [
            ("txlist", _tx(**{"from": EVM})),  # to itself
            ("tokentx", {"from": EVM, "to": EVM, "value": "5"}),
            ("txlistinternal", {"from": OTHER, "to": EVM, "value": "1", "isError": "0", "type": "delegatecall"}),
            ("txlistinternal", {"from": OTHER, "to": EVM, "value": "1", "isError": "0", "type": "staticcall"}),
        ],
    )
    async def test_activity_that_credits_nothing_from_elsewhere_is_not_a_receipt(self, action, row):
        r = await _read("ethereum", EVM, _etherscan({action: _rows(row)}))
        assert (r["state"], r["arrived"]) == (rc.KNOWN, False)

    async def test_the_zero_address_is_not_checked(self):
        r = await rc.receipts("ethereum", "0x" + "0" * 40)
        assert r["state"] == rc.INVALID

    @pytest.mark.parametrize(
        "row",
        [
            _tx(value="0"),  # address poisoning sends zero-value transfers
            _tx(to=OTHER, **{"from": EVM}),  # outgoing
            _tx(isError="1"),
            _tx(txreceipt_status="0"),  # reverted
        ],
    )
    async def test_rows_that_moved_nothing_in_are_not_receipts(self, row):
        r = await _read("ethereum", EVM, _etherscan({"txlist": _rows(row)}))
        assert (r["state"], r["arrived"]) == (rc.KNOWN, False)

    @pytest.mark.parametrize(
        "body",
        [
            {"status": "0", "message": "NOTOK", "result": "Invalid API Key (#err2)"},
            {"status": "0", "message": "NOTOK", "result": "Max calls per sec rate limit reached (3/sec)"},
            {"status": "0", "message": "NOTOK", "result": []},
            {"status": "0", "message": "No API key found", "result": []},
            {"status": "1", "message": "OK", "result": "not a list"},
            {"status": "1", "message": "OK", "result": [{}]},
            {"status": "1", "message": "OK", "result": [_tx(isError=None)]},
            ["not", "an", "object"],
        ],
    )
    async def test_an_error_or_a_malformed_row_is_never_an_empty_history(self, body):
        r = await _read("polygon", EVM, _etherscan({"txlist": body}))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None

    @pytest.mark.parametrize(
        ("action", "body"),
        [
            ("tokentx", {"status": "0", "message": [], "result": []}),  # unhashable message
            ("tokentx", _rows({"from": OTHER, "to": EVM, "value": str(2**256)})),  # 78 digits, past uint256
            ("tokentx", _rows({"to": EVM, "value": "5"})),  # no sender
            ("tokennfttx", _rows({"from": OTHER, "to": EVM})),  # no token id
            ("token1155tx", _rows({"from": EVM, "to": OTHER, "tokenID": "7", "tokenValue": None})),
            ("txlist", _rows({"from": OTHER, "isError": "1", "txreceipt_status": "0", "value": "1"})),  # no `to`
            ("txlistinternal", _rows({"from": OTHER, "to": EVM, "value": "1", "isError": "0", "type": "weird"})),
            ("getminedblocks", _rows({"blockNumber": "1", "blockReward": None})),
            ("tokentx", {"status": "0", "message": {"a": 1}, "result": []}),
            ("tokentx", _rows({"to": "", "value": "5"})),  # a token transfer always has a recipient
            ("tokentx", _rows({"to": "0xabc", "value": "5"})),
            ("tokentx", _rows({"to": f" {EVM}", "value": "5"})),
            ("tokentx", _rows({"to": EVM, "value": "9" * 79})),  # longer than any uint256
            ("tokentx", _rows({"to": EVM, "value": "1" * 5000})),  # past Python's int-conversion limit
            ("tokentx", _rows({"to": EVM, "value": "\u0665"})),  # a digit, but not an ASCII one
            ("tokennfttx", _rows({"to": None, "tokenID": "7"})),
            ("token1155tx", _rows({"to": EVM, "tokenValue": None})),
            ("txlist", _rows(_tx(to="", contractAddress=None))),
        ],
    )
    async def test_a_malformed_list_never_reads_as_nothing_received(self, action, body):
        r = await _read("ethereum", EVM, _etherscan({action: body}))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None

    async def test_an_unforeseen_error_in_one_list_does_not_hide_a_receipt_in_another(self, monkeypatch):
        real = rc._paced

        async def paced(client, host, url, backoff_key, **params):
            if params["action"] == "tokentx":
                raise TypeError("an answer shape nobody foresaw")
            return await real(client, host, url, backoff_key, **params)

        monkeypatch.setattr(rc, "_paced", paced)
        r = await _read("ethereum", EVM, _etherscan({"txlist": _rows(_tx())}))
        assert r["arrived"] is True

    async def test_a_deeply_nested_body_is_one_lists_failure(self):
        def handler(request):
            if request.url.params["action"] == "tokentx":
                return httpx.Response(200, text="[" * 100000 + "]" * 100000)
            if request.url.params["action"] == "txlist":
                return httpx.Response(200, json=_rows(_tx()))
            return httpx.Response(200, json=EMPTY)

        r = await _read("ethereum", EVM, handler)
        assert r["arrived"] is True

    async def test_a_malformed_list_does_not_hide_a_receipt_in_a_later_one(self):
        """An unforeseen malformed answer stays one list's failure; the next list still counts."""
        h = _etherscan({"tokentx": {"status": "0", "message": [], "result": []}, "txlist": _rows(_tx())})
        r = await _read("ethereum", EVM, h)
        assert r["arrived"] is True

    async def test_a_full_page_without_a_receipt_is_could_not_tell(self):
        """The next page might hold one."""
        full = _rows(*[_tx(to=OTHER, **{"from": EVM})] * rc.PAGE)
        r = await _read("ethereum", EVM, _etherscan({"txlist": full}))
        assert r["state"] == rc.UNREACHABLE and r["arrived"] is None

    async def test_one_failing_list_does_not_hide_a_receipt_in_another(self):
        h = _etherscan({"tokentx": httpx.ReadTimeout("slow"), "txlist": _rows(_tx())})
        r = await _read("ethereum", EVM, h)
        assert r["arrived"] is True

    async def test_explorer_text_never_reaches_the_answer(self):
        """An error can echo the key and the address; only our sentence is kept."""
        body = {"status": "0", "message": "NOTOK", "result": f"Bad {KEY} for {EVM}"}
        r = await _read("polygon", EVM, _etherscan({"tokentx": body}))
        text = json.dumps(r)
        assert KEY not in text and EVM not in text

    async def test_a_queued_request_stops_once_the_explorer_backs_off(self):
        """Two addresses on one chain wait in the same line. When the first fails,
        the second must not keep sending its remaining requests."""
        sent = {EVM: 0, OTHER: 0}

        async def handler(request):
            address = request.url.params["address"]
            sent[address] += 1
            # Yield, so both addresses really wait in the line together.
            await asyncio.sleep(0.01)
            if address == EVM:
                raise httpx.ReadTimeout("slow")
            return httpx.Response(200, json=EMPTY)

        async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
            first, second = await asyncio.gather(
                rc.receipts("polygon", EVM, client=client), rc.receipts("polygon", OTHER, client=client)
            )
        assert first["state"] == rc.UNREACHABLE
        assert second["state"] == rc.UNREACHABLE and second["arrived"] is None
        assert sent[OTHER] < len(rc.ETHERSCAN_ACTIONS["polygon"])

    @pytest.mark.parametrize(
        ("body", "reason"),
        [
            ({"status": "0", "message": "NOTOK", "result": "Invalid API Key (#err2)"}, "key_refused"),
            ({"status": "0", "message": "NOTOK", "result": "Max calls per sec rate limit reached"}, "rate_limited"),
            (
                {
                    "status": "0",
                    "message": "NOTOK",
                    "result": "Max rate limit reached, please use API Key for higher rate limit",
                },
                "rate_limited",
            ),
            ({"status": "0", "message": "NOTOK", "result": []}, "explorer_failed"),
        ],
    )
    async def test_each_failure_carries_a_reason_the_page_translates(self, body, reason):
        r = await _read("polygon", EVM, _etherscan({"tokentx": body}))
        assert r["reason"] == reason
        backed_off = await _read("polygon", EVM, _etherscan({}))
        assert backed_off["reason"] == reason, "the back-off keeps the reason it started with"

    @pytest.mark.parametrize("refusal", ["Max calls per sec rate limit reached", "Invalid API Key (#err2)"])
    async def test_a_key_wide_refusal_stops_the_other_lists(self, refusal):
        """The other lists would be refused too; asking them only spends quota,
        and a later answer must not hide the refusal before the back-off starts."""
        h = _etherscan({"tokentx": {"status": "0", "message": "NOTOK", "result": refusal}, "txlist": _rows(_tx())})
        r = await _read("ethereum", EVM, h)
        assert r["state"] == rc.UNREACHABLE and r["reason"] in ("rate_limited", "key_refused")
        assert [action for action, _ in h.seen] == ["tokentx"]

    async def test_a_rate_limit_on_one_chain_pauses_the_other(self):
        """One key serves both chains, so its limit holds on both."""
        limited = {"status": "0", "message": "NOTOK", "result": "Max calls per sec rate limit reached"}
        await _read("ethereum", EVM, _etherscan({"tokentx": limited}))
        h = _etherscan({})
        r = await _read("polygon", EVM, h)
        assert r["reason"] == "rate_limited"
        assert h.seen == []

    async def test_a_plain_failure_on_one_chain_leaves_the_other_alone(self):
        await _read("ethereum", EVM, _etherscan({"tokentx": {"status": "0", "message": "NOTOK", "result": []}}))
        r = await _read("polygon", EVM, _etherscan({"txlist": _rows(_tx())}))
        assert r["arrived"] is True

    async def test_a_skipped_lookup_does_not_extend_the_back_off(self, monkeypatch):
        clock = [1000.0]
        monkeypatch.setattr(rc, "_now", lambda: clock[0])
        rc._backoff_until[(rc.ETHERSCAN_URL, "polygon")] = (clock[0] + 1, "rate_limited")

        def boom(request):  # pragma: no cover - the point is that it never runs
            raise AssertionError("sent a request during a back-off")

        r = await _read("polygon", EVM, boom)
        assert r["reason"] == "rate_limited"
        assert rc._backoff_until[(rc.ETHERSCAN_URL, "polygon")] == (clock[0] + 1, "rate_limited")

    async def test_a_lookup_queued_behind_a_failure_keeps_its_back_off(self, monkeypatch):
        """Another address's failure starts a back-off while this lookup is in line.
        The requests it then skips must not renew that back-off."""
        clock = [1000.0]
        monkeypatch.setattr(rc, "_now", lambda: clock[0])
        key = (rc.ETHERSCAN_URL, "polygon")
        sent = []

        async def get_json(client, url, **params):
            sent.append(params["action"])
            rc._backoff_until[key] = (clock[0] + 1, "rate_limited")
            return EMPTY

        monkeypatch.setattr(rc, "_get_json", get_json)
        r = await _read("polygon", EVM, _etherscan({}))
        assert sent == ["tokentx"]
        assert r["reason"] == "rate_limited"
        assert rc._backoff_until[key] == (clock[0] + 1, "rate_limited")

    async def test_a_failure_on_one_chain_does_not_back_off_the_other(self):
        await _read("polygon", EVM, _etherscan({"tokentx": httpx.ReadTimeout("slow")}))
        r = await _read("ethereum", EVM, _etherscan({"txlist": _rows(_tx())}))
        assert r["arrived"] is True

    async def test_address_case_shares_one_cache_entry(self):
        h = _etherscan({})
        await _read("ethereum", EVM, h)
        calls = len(h.seen)
        await _read("ethereum", EVM.upper().replace("0X", "0x"), h)
        assert len(h.seen) == calls

    async def test_a_negative_answer_is_kept_briefly(self, monkeypatch):
        clock = [1000.0]
        monkeypatch.setattr(rc, "_now", lambda: clock[0])
        await _read("ethereum", EVM, _etherscan({}))
        clock[0] += rc.NEGATIVE_TTL + 1
        r = await _read("ethereum", EVM, _etherscan({"txlist": _rows(_tx())}))
        assert r["arrived"] is True

    async def test_a_fresh_read_skips_the_cached_negative(self):
        """The overdue warning re-reads past the cache, so a payout minutes old is seen."""
        await _read("ethereum", EVM, _etherscan({}))
        async with httpx.AsyncClient(transport=httpx.MockTransport(_etherscan({"txlist": _rows(_tx())}))) as client:
            cached = await rc.receipts("ethereum", EVM, client=client)
            fresh = await rc.receipts("ethereum", EVM, client=client, fresh=True)
        assert cached["arrived"] is False
        assert fresh["arrived"] is True

    async def test_turning_the_chain_off_turns_receipts_off(self, monkeypatch):
        monkeypatch.setenv("CASHPILOT_ONCHAIN_URL_POLYGON", "")

        def boom(request):  # pragma: no cover - the point is that it never runs
            raise AssertionError("asked Etherscan for a chain the operator turned off")

        r = await _read("polygon", EVM, boom)
        assert r["state"] == rc.UNSUPPORTED


@pytest.mark.anyio
class TestNoAnswerWhereNoneCanBeTrusted:
    @pytest.mark.parametrize(
        ("chain", "address"),
        [
            ("solana", "So11111111111111111111111111111111111111112"),
            ("monero", "4" + "A" * 94),
            ("ethereum-classic", EVM),
            ("sia", "x"),
            ("notachain", "x"),
        ],
    )
    async def test_unsupported(self, chain, address):
        r = await rc.receipts(chain, address)
        assert r["state"] == rc.UNSUPPORTED and r["arrived"] is None
        assert r["reason"] in rc.REASONS

    async def test_an_invalid_address_is_not_sent_anywhere(self):
        r = await rc.receipts("bitcoin", "not-an-address")
        assert r["state"] == rc.INVALID


@pytest.mark.anyio
class TestForEntries:
    async def test_each_answer_carries_the_address_it_is_about(self):
        found = rc._result(rc.KNOWN, "bitcoin", arrived=True, source="h")
        with patch.object(rc, "receipts", AsyncMock(return_value=found)):
            out = await rc.for_entries([{"slug": "ocean", "model": "external", "chain": "bitcoin", "address": BTC}])
        assert out == {"ocean": {**found, "address": BTC}}

    async def test_an_unusable_client_setting_answers_could_not_tell(self, monkeypatch):
        def broken(*args, **kwargs):
            raise ValueError("Unknown scheme for proxy URL")

        monkeypatch.setattr(rc.httpx, "AsyncClient", broken)
        out = await rc.for_entries([{"slug": "ocean", "model": "external", "chain": "bitcoin", "address": BTC}])
        assert out["ocean"]["state"] == rc.UNREACHABLE and out["ocean"]["reason"] == "explorer_failed"
        assert out["ocean"]["address"] == BTC

    async def test_a_client_that_fails_to_close_keeps_the_answers(self, monkeypatch):
        found = rc._result(rc.KNOWN, "bitcoin", arrived=True, source="h")

        async def broken_close(self):
            raise OSError("close failed")

        monkeypatch.setattr(httpx.AsyncClient, "aclose", broken_close)
        with patch.object(rc, "receipts", AsyncMock(return_value=found)):
            out = await rc.for_entries([{"slug": "ocean", "model": "external", "chain": "bitcoin", "address": BTC}])
        assert out["ocean"]["arrived"] is True

    async def test_rows_without_a_single_address_are_not_asked_about(self):
        spy = AsyncMock()
        with patch.object(rc, "receipts", spy):
            out = await rc.for_entries(
                [
                    {"slug": "a", "model": "internal", "chain": "bitcoin", "address": BTC},
                    {"slug": "b", "model": "external", "chain": "bitcoin", "address": None, "addresses": [{}, {}]},
                ]
            )
        assert out == {} and spy.await_count == 0


class TestEndpoint:
    def _client(self):
        from fastapi.testclient import TestClient

        from app.main import app

        return TestClient(app, raise_server_exceptions=False)

    def test_owner_only(self):
        with patch("app.main.auth.get_current_user", return_value={"u": "v", "r": "viewer"}):
            assert self._client().get("/api/payout-receipts").status_code in (401, 403)

    def test_returns_the_answers(self):
        answer = {"ocean": {"state": rc.KNOWN, "arrived": True, "address": BTC}}
        with (
            patch("app.main.auth.get_current_user", return_value={"u": "o", "r": "owner"}),
            patch("app.main.payout_registry.registry", AsyncMock(return_value={"entries": [], "summary": {}})),
            patch("app.main.payout_receipts.for_entries", AsyncMock(return_value=answer)),
            patch("app.main.payout_findings.for_entries", AsyncMock(return_value={})),
        ):
            resp = self._client().get("/api/payout-receipts")
        assert resp.status_code == 200
        assert resp.json() == {"receipts": answer, "findings": {}}


def test_the_etherscan_key_and_address_never_reach_a_log_line(monkeypatch):
    from app.log_redaction import redact

    monkeypatch.setenv("CASHPILOT_ETHERSCAN_API_KEY", "SECRETKEY123")
    line = (
        f"HTTP Request: GET https://api.etherscan.io/v2/api?chainid=137&module=account&action=tokentx&address={EVM}"
        '&page=1&offset=100&sort=asc&apikey=SECRETKEY123 "HTTP/1.1 200 OK"'
    )
    out = redact(line)
    assert "SECRETKEY123" not in out and EVM not in out.lower()


def test_the_kaspa_receipt_path_is_redacted_too():
    from app.log_redaction import redact

    out = redact(f'HTTP Request: GET https://api.kaspa.org/addresses/{KAS}/balance "HTTP/1.1 200 OK"')
    assert KAS.split(":")[1] not in out


def test_every_reason_the_reader_can_send_has_a_translation():
    """The page translates ``payouts.rcpt.why.<reason>``; a code without a key
    would fall back to a generic line instead of saying why."""
    root = Path(__file__).resolve().parents[1]
    src = (root / "app" / "payout_receipts.py").read_text(encoding="utf-8")
    sent = set(re.findall(r'reason="([a-z_]+)"', src))
    sent |= set(re.findall(r'ExplorerError\([^()]*?,\s*"([a-z_]+)"\)', src, re.S))
    sent |= {code for code, _ in rc._UNSUPPORTED_WHY.values()}
    assert {"rate_limited", "key_refused", "kaspa_history", "solana"} <= sent, sent
    assert sent <= rc.REASONS, sent - rc.REASONS
    en = json.loads((root / "app" / "i18n" / "en.json").read_text(encoding="utf-8"))
    missing = [r for r in rc.REASONS - {"no_key"} if f"payouts.rcpt.why.{r}" not in en]
    assert missing == []
    assert "payouts.rcpt.why.unknown" in en and "payouts.rcpt.no_key_tip" in en


def test_a_known_answer_carries_no_reason():
    assert rc._result(rc.KNOWN, "bitcoin", arrived=False, reason="incomplete")["reason"] is None

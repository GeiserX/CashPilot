"""CashPilot-l09j: reading what ARRIVED at a payout address.

The reader may answer "nothing ever arrived" only when the explorer gave a
complete, well-formed answer. Every other outcome is "could not tell". Several
cases below are the exact inputs an adversarial review used to get a wrong
answer out of an earlier version.
"""

from __future__ import annotations

import json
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


def _stats(funded, funded_sum, spent=0, spent_sum=0):
    return {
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

    @pytest.mark.parametrize(
        "stats",
        [
            _stats(0, 150000, 1, 150000),  # funded value with no funded outputs
            _stats(1, 0),  # a funded output worth nothing
            _stats(1, 5000, 1, 0),  # spent outputs worth nothing
            _stats(True, 1),  # True is an int in Python, not a count
            _stats(-1, 0),
            _stats("1", 5000),
        ],
    )
    async def test_counts_and_sums_that_disagree_are_not_believed(self, stats):
        r = await _read("bitcoin", BTC, _esplora(stats))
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
        h = _etherscan({})
        r = await _read("ethereum", EVM, h)
        assert (r["state"], r["arrived"]) == (rc.KNOWN, False)
        assert [a for a, _ in h.seen] == list(rc.ETHERSCAN_ACTIONS["ethereum"])
        assert "txsBeaconWithdrawal" in rc.ETHERSCAN_ACTIONS["ethereum"]

    async def test_polygon_uses_its_own_chain_id(self):
        h = _etherscan({})
        await _read("polygon", EVM, h)
        assert {c for _, c in h.seen} == {"137"}

    async def test_an_incoming_token_transfer_is_a_yes(self):
        r = await _read(
            "ethereum", EVM, _etherscan({"tokentx": _rows({"to": EVM.upper().replace("0X", "0x"), "value": "5"})})
        )
        assert r["arrived"] is True

    async def test_a_beacon_withdrawal_is_a_receipt(self):
        """An address funded only by validator withdrawals has no transactions."""
        r = await _read("ethereum", EVM, _etherscan({"txsBeaconWithdrawal": _rows({"address": EVM, "amount": "32"})}))
        assert r["arrived"] is True

    async def test_a_contract_created_at_the_address_is_a_receipt(self):
        row = {"to": "", "contractAddress": EVM, "type": "create", "value": "42", "isError": "0"}
        r = await _read("ethereum", EVM, _etherscan({"txlistinternal": _rows(row)}))
        assert r["arrived"] is True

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
        ):
            resp = self._client().get("/api/payout-receipts")
        assert resp.status_code == 200
        assert resp.json() == {"receipts": answer}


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

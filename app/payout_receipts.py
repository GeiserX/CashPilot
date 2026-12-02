"""Has anything ever ARRIVED at a payout address? (CashPilot-l09j)

A low balance proves nothing about a service: it is what moving the money away
looks like. Receipts are the only evidence that money came in, so this module
reads incoming transfers, and its answer is one of:

    arrived True    at least one incoming transfer of value exists
    arrived False   the explorer listed the address's complete history and
                    nothing of value ever came in
    arrived None    we could not tell, and ``state`` and ``detail`` say why

Only a COMPLETE, well-formed answer may say False. A full page of history with
no incoming transfer is "could not tell", because the next page might hold one.

This reports a fact about the address and judges no service. Whether a payout
was DUE (an automatic payer, a balance held above the payee's own threshold,
history that belongs to this address) needs inputs CashPilot does not record
yet; ``app/payout_reconcile.py`` refuses to accuse without them.

Where the answer comes from:

* Bitcoin: the Esplora explorer (mempool.space) sums every confirmed output
  that ever paid the address, keyless. A payment still in the mempool is
  "could not tell": it can be evicted.
* Kaspa: the public explorer cannot be trusted to list full history (an indexer
  may prune it), so only a positive current balance counts, as proof that
  something arrived. A zero balance is "could not tell".
* Ethereum and Polygon: keyless JSON-RPC cannot list transfers, so this needs
  the user's own Etherscan API key in ``CASHPILOT_ETHERSCAN_API_KEY``. A shared
  key never ships. Etherscan then sees which addresses are checked, linked to
  that key's account.
* Solana, Ethereum Classic, Monero: unsupported, each for a stated reason.

Setting ``CASHPILOT_ONCHAIN_URL_<CHAIN>`` to an empty value turns the chain off
here too.
"""

from __future__ import annotations

import asyncio
import logging
import os
import time
from typing import Any

import httpx

from app import onchain

logger = logging.getLogger(__name__)

KNOWN = "known"
NO_KEY = "no_key"
UNREACHABLE = "unreachable"
UNSUPPORTED = "unsupported"
INVALID = "invalid"

#: A positive answer cannot change back, so it is kept for an hour. A negative
#: one can change at any moment, so it is kept briefly.
CACHE_TTL = 3600
NEGATIVE_TTL = 600
BACKOFF = 300
TIMEOUT = 10.0

ETHERSCAN_URL = "https://api.etherscan.io/v2/api"
#: Etherscan's chain ids. Ethereum Classic is not on Etherscan.
ETHERSCAN_CHAIN_IDS = {"ethereum": 1, "polygon": 137}
#: Every way value reaches an EVM address: a token transfer, a plain transfer,
#: a transfer made by a contract (including a contract created at the address),
#: and, on Ethereum, a validator withdrawal. All must be empty for "nothing".
ETHERSCAN_ACTIONS = {
    "ethereum": ("tokentx", "txlist", "txlistinternal", "txsBeaconWithdrawal"),
    "polygon": ("tokentx", "txlist", "txlistinternal"),
}
#: The only two "nothing here" answers Etherscan gives, with an empty list.
ETHERSCAN_EMPTY = {"No transactions found", "No records found"}
#: Rows per page. A full page with no incoming row is "could not tell".
PAGE = 100
#: Seconds between two Etherscan requests: the free tier allows a few per second.
ETHERSCAN_PACE = 0.4

_UNSUPPORTED_WHY = {
    "solana": "A Solana token payout lands in a token account this address's history does not list.",
    "ethereum-classic": "No explorer CashPilot can use lists Ethereum Classic transfers.",
    "monero": "Monero transfers are private by design.",
}
NOT_READABLE = "The explorer sent an answer CashPilot could not read."
NO_ANSWER = "The explorer did not answer."

# (chain, address, endpoint) -> (expires_at, result)
_cache: dict[tuple[str, str, str], tuple[float, dict[str, Any]]] = {}
# (endpoint, chain) -> time until which we do not retry it.
_backoff_until: dict[tuple[str, str], float] = {}
_host_lock: dict[str, asyncio.Lock] = {}
_host_last: dict[str, float] = {}


class ExplorerError(Exception):
    """A failure whose message is ours, safe to show: never the explorer's text,
    which can echo the address or the key back."""


def _now() -> float:
    return time.monotonic()


def _result(
    state: str, chain: str, *, arrived: bool | None = None, source: str | None = None, detail: str | None = None
) -> dict[str, Any]:
    return {
        "state": state,
        "chain": chain,
        # Only a known answer carries one; anything else is "we could not tell".
        "arrived": arrived if state == KNOWN else None,
        "source": source,
        "detail": detail,
    }


def _count(value: Any) -> int:
    # `type(...) is int`: bool subclasses int, and True is not a count.
    if type(value) is not int or value < 0:
        raise ExplorerError(NOT_READABLE)
    return value


async def _get_json(client: httpx.AsyncClient, url: str, **params: Any) -> Any:
    try:
        response = await client.get(url, params=params or None, follow_redirects=False)
    except httpx.TimeoutException as exc:
        raise ExplorerError("The explorer did not answer in time.") from exc
    except httpx.HTTPError as exc:
        raise ExplorerError(NO_ANSWER) from exc
    if response.status_code == 429:
        raise ExplorerError("The explorer is limiting requests; trying again later.")
    if response.status_code != 200:
        raise ExplorerError(f"The explorer answered HTTP {response.status_code}.")
    try:
        return response.json()
    except ValueError as exc:
        raise ExplorerError(NOT_READABLE) from exc


async def _esplora(client: httpx.AsyncClient, url: str, address: str) -> bool | None:
    payload = await _get_json(client, f"{url.rstrip('/')}/address/{address}")
    if not isinstance(payload, dict) or payload.get("address") != address:
        raise ExplorerError(NOT_READABLE)
    sums = {}
    for stats in ("chain_stats", "mempool_stats"):
        block = payload.get(stats)
        if not isinstance(block, dict):
            raise ExplorerError(NOT_READABLE)
        count, total = _count(block.get("funded_txo_count")), _count(block.get("funded_txo_sum"))
        spent_count, spent = _count(block.get("spent_txo_count")), _count(block.get("spent_txo_sum"))
        # A count and a sum that disagree is a malformed answer, not a fact.
        if (count == 0) != (total == 0) or (spent_count == 0) != (spent == 0):
            raise ExplorerError(NOT_READABLE)
        sums[stats] = total
    if sums["chain_stats"] > 0:
        return True
    # Confirmed nothing. A payment still in the mempool can be evicted, so it
    # is "could not tell", never yes and never no.
    return None if sums["mempool_stats"] > 0 else False


def _value(text: Any) -> int:
    if not isinstance(text, str) or not text.isdecimal():
        raise ExplorerError(NOT_READABLE)
    return int(text)


def _same(a: Any, address: str) -> bool:
    if not isinstance(a, str):
        raise ExplorerError(NOT_READABLE)
    return a.lower() == address.lower()


def _incoming(row: Any, address: str, action: str) -> bool:
    """Whether one Etherscan row moved value INTO ``address``.

    Strict on purpose: a row missing a field it must carry is a malformed
    answer, never a row that "does not count".
    """
    if not isinstance(row, dict):
        raise ExplorerError(NOT_READABLE)
    if action == "txsBeaconWithdrawal":
        return _same(row.get("address"), address) and _value(row.get("amount")) > 0
    value = _value(row.get("value"))
    if action == "tokentx":
        # A Transfer event to the address. It does not prove who sent it, or
        # that the token is worth anything; the UI says so.
        return _same(row.get("to"), address) and value > 0
    if row.get("isError") not in ("0", "1"):
        raise ExplorerError(NOT_READABLE)
    if action == "txlist" and row.get("txreceipt_status") not in ("0", "1", ""):
        # "" is a transaction from before receipts carried a status.
        raise ExplorerError(NOT_READABLE)
    if row["isError"] == "1" or row.get("txreceipt_status") == "0":
        return False
    to = row.get("to")
    if to == "" and action == "txlistinternal":
        # A contract created AT the address, funded by its creator.
        return _same(row.get("contractAddress"), address) and value > 0
    return _same(to, address) and value > 0


async def _paced(client: httpx.AsyncClient, host: str, url: str, **params: Any) -> Any:
    lock = _host_lock.setdefault(host, asyncio.Lock())
    async with lock:
        wait = _host_last.get(host, 0) + ETHERSCAN_PACE - _now()
        if wait > 0:
            await asyncio.sleep(wait)
        try:
            return await _get_json(client, url, **params)
        finally:
            _host_last[host] = _now()


async def _etherscan(client: httpx.AsyncClient, chain: str, address: str, key: str) -> bool | None:
    """True on any incoming transfer, False when every list is complete and
    holds none, None when a list was full. Raises when a list could not be read
    and no other list showed a receipt."""
    host = httpx.URL(ETHERSCAN_URL).host
    complete = True
    failure: ExplorerError | None = None
    for action in ETHERSCAN_ACTIONS[chain]:
        try:
            payload = await _paced(
                client,
                host,
                ETHERSCAN_URL,
                chainid=ETHERSCAN_CHAIN_IDS[chain],
                module="account",
                action=action,
                address=address,
                page=1,
                offset=PAGE,
                sort="asc",
                apikey=key,
            )
            if not isinstance(payload, dict):
                raise ExplorerError(NOT_READABLE)
            rows = payload.get("result")
            status, message = payload.get("status"), payload.get("message")
            if status == "1" and message == "OK" and isinstance(rows, list):
                if any(_incoming(row, address, action) for row in rows):
                    # A receipt from any one list is enough, whatever the others did.
                    return True
                if len(rows) >= PAGE:
                    complete = False
                continue
            if status == "0" and message in ETHERSCAN_EMPTY and rows == []:
                continue
            # Every other answer is an error. Its text can echo the key or the
            # address, so only a fixed sentence leaves this function.
            reason = rows.lower() if isinstance(rows, str) else ""
            if "key" in reason:
                raise ExplorerError("Etherscan refused the API key.")
            if "rate limit" in reason:
                raise ExplorerError("Etherscan is limiting requests; trying again later.")
            raise ExplorerError("Etherscan answered with an error.")
        except ExplorerError as exc:
            # Keep reading the other lists: one of them may still show a receipt.
            failure = failure or exc
    if failure is not None:
        raise failure
    return False if complete else None


async def receipts(chain: str, address: str, *, client: httpx.AsyncClient | None = None) -> dict[str, Any]:
    """Whether anything ever arrived at ``address`` on ``chain``, or why we cannot tell."""
    slug = (chain or "").lower()
    if slug in _UNSUPPORTED_WHY:
        return _result(UNSUPPORTED, slug, detail=_UNSUPPORTED_WHY[slug])
    spec = onchain.CHAINS.get(slug)
    if spec is None or (spec.kind == "evm" and slug not in ETHERSCAN_CHAIN_IDS):
        return _result(UNSUPPORTED, slug, detail="No explorer is configured for this chain.")
    if not onchain.address_looks_valid(slug, address or ""):
        return _result(INVALID, slug, detail="That address is not well formed for this chain.")
    url, why_not = onchain.endpoint(spec)
    if url is None:
        # The operator turned this chain off; that covers receipts too.
        return _result(UNSUPPORTED, slug, detail=why_not)
    address = address.strip()
    if spec.kind == "evm" or (spec.hrp and address.lower().startswith(f"{spec.hrp}1")):
        address = address.lower()

    if spec.kind == "kaspa":
        # Only a positive balance proves anything here; see the module docstring.
        found = await onchain.balance(slug, address, client=client)
        if found.get("state") == onchain.KNOWN and found.get("amount") and found["amount"] > 0:
            return _result(KNOWN, slug, arrived=True, source=found.get("source"))
        return _result(
            UNREACHABLE,
            slug,
            detail="Kaspa's explorer cannot list an address's full history; only a balance above zero shows a receipt.",
        )

    key = ""
    if spec.kind == "evm":
        key = os.environ.get("CASHPILOT_ETHERSCAN_API_KEY", "").strip()
        if not key:
            return _result(NO_KEY, slug, detail="Set CASHPILOT_ETHERSCAN_API_KEY to your own Etherscan API key.")
        resolved, host = ETHERSCAN_URL, httpx.URL(ETHERSCAN_URL).host
    elif spec.kind == "esplora":
        resolved, host = str(url), url.host
    else:
        return _result(UNSUPPORTED, slug, detail="No explorer is configured for this chain.")

    cache_key = (slug, address, resolved)
    hit = _cache.get(cache_key)
    if hit and hit[0] > _now():
        return dict(hit[1])
    if _backoff_until.get((resolved, slug), 0) > _now():
        return _result(UNREACHABLE, slug, detail="Backing off after a recent failure from this explorer.")

    owns_client = client is None
    client = client or httpx.AsyncClient(timeout=TIMEOUT)
    try:
        if spec.kind == "esplora":
            arrived = await _esplora(client, resolved, address)
        else:
            arrived = await _etherscan(client, slug, address, key)
    except ExplorerError as exc:
        _backoff_until[(resolved, slug)] = _now() + BACKOFF
        logger.warning("Could not read %s receipts: %s", slug, exc)
        return _result(UNREACHABLE, slug, detail=str(exc))
    except Exception as exc:  # noqa: BLE001 - every failure means "could not tell"
        _backoff_until[(resolved, slug)] = _now() + BACKOFF
        logger.warning("Could not read %s receipts: %s", slug, type(exc).__name__)
        return _result(UNREACHABLE, slug, detail=NOT_READABLE)
    finally:
        if owns_client:
            await client.aclose()

    if arrived is None:
        out = _result(UNREACHABLE, slug, source=host, detail="Not decided: the history is incomplete or pending.")
    else:
        out = _result(KNOWN, slug, arrived=arrived, source=host)
    now = _now()
    for stale in [k for k, (expires, _) in _cache.items() if expires <= now]:
        del _cache[stale]
    _cache[cache_key] = (now + (CACHE_TTL if arrived else NEGATIVE_TTL), dict(out))
    return out


async def for_entries(entries: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """slug -> what arrived at its payout address, for every registry row with one.

    The address is returned with the answer, so the page shows an answer only
    beside the address it is about. A row with several addresses (``address``
    None) is not asked about.
    """
    wanted = [
        row for row in entries if row.get("model") in ("external", "minted") and row.get("address") and row.get("chain")
    ]
    if not wanted:
        return {}
    async with httpx.AsyncClient(timeout=TIMEOUT) as client:
        found = await asyncio.gather(*(receipts(r["chain"], r["address"], client=client) for r in wanted))
    return {row["slug"]: {**result, "address": row["address"]} for row, result in zip(wanted, found, strict=True)}


def reset_state() -> None:
    """Clear the cache, backoff and pacing. For tests."""
    _cache.clear()
    _backoff_until.clear()
    _host_lock.clear()
    _host_last.clear()

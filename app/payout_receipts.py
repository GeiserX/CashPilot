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
history that belongs to this address) is ``app/payout_findings.py``'s question,
and it answers only where every one of those inputs is sound.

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
import re
import time
from typing import Any

import httpx

from app import http_client, onchain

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
INCOMPLETE_RETRY = 30
BACKOFF = 300
TIMEOUT = 10.0

ETHERSCAN_URL = "https://api.etherscan.io/v2/api"
#: Etherscan's chain ids. Ethereum Classic is not on Etherscan.
ETHERSCAN_CHAIN_IDS = {"ethereum": 1, "polygon": 137}
#: Every way something reaches an EVM address: an ERC-20, ERC-721 or ERC-1155
#: token transfer, a plain transfer, a transfer made by a contract (including a
#: contract created at the address), a block reward or fee credited to it as a
#: block's producer, and, on Ethereum, a validator withdrawal. All must be
#: empty for "nothing".
#:
#: One credit no explorer lists: an ERC-721 contract may assign tokens while it
#: is being created without emitting a Transfer event (EIP-721 allows it). That
#: is never how a service pays, so it is a documented limit, not a check.
ETHERSCAN_ACTIONS = {
    "ethereum": (
        "tokentx",
        "tokennfttx",
        "token1155tx",
        "txlist",
        "txlistinternal",
        "getminedblocks",
        # Before the Merge an uncle was credited too, and Etherscan lists
        # those separately.
        "getminedblocks/uncles",
        "txsBeaconWithdrawal",
    ),
    "polygon": ("tokentx", "tokennfttx", "token1155tx", "txlist", "txlistinternal", "getminedblocks"),
}
#: Parameters one list needs beyond the shared ones. A list is named
#: ``<action>`` or ``<action>/<variant>`` when one action serves two lists.
_ACTION_PARAMS = {
    "getminedblocks": {"blocktype": "blocks"},
    "getminedblocks/uncles": {"blocktype": "uncles"},
}
#: Internal transaction types that move value to ``to``. A delegatecall,
#: staticcall or callcode runs code in another context and credits nothing.
_VALUE_TRACES = {"call", "create", "create2", "suicide", "selfdestruct"}
_NO_VALUE_TRACES = {"delegatecall", "staticcall", "callcode"}
#: The only two "nothing here" answers Etherscan gives, with an empty list.
ETHERSCAN_EMPTY = {"No transactions found", "No records found"}
# Etherscan answers these for the whole key, whichever list or chain is asked.
_KEY_WIDE = frozenset({"rate_limited", "key_refused"})
#: Rows per page. A full page with no incoming row is "could not tell".
PAGE = 100
#: Seconds between two Etherscan requests: the free tier allows a few per second.
ETHERSCAN_PACE = 0.4

#: chain -> (reason code, English detail). The page shows the translated
#: ``payouts.rcpt.why.<reason>``; ``detail`` is for the API and the logs.
_UNSUPPORTED_WHY = {
    "solana": ("solana", "A Solana token payout lands in a token account this address's history does not list."),
    "ethereum-classic": ("ethereum_classic", "No explorer CashPilot can use lists Ethereum Classic transfers."),
    "monero": ("monero", "Monero transfers are private by design."),
}
NOT_READABLE = "The explorer sent an answer CashPilot could not read."
NO_ANSWER = "The explorer did not answer."
#: The longest decimal a uint256 amount can be. Longer is malformed, and a
#: string past Python's int-conversion limit would raise outside our errors.
_MAX_DIGITS = 78
_UINT256_MAX = 2**256 - 1

#: Every code ``reason`` can carry. The page shows ``payouts.rcpt.why.<code>``
#: (``no_key`` has its own tip). A new code needs its translations first.
REASONS = frozenset(
    {
        "solana",
        "ethereum_classic",
        "monero",
        "no_explorer",
        "chain_off",
        "invalid_address",
        "no_key",
        "kaspa_history",
        "explorer_failed",
        "rate_limited",
        "key_refused",
        "incomplete",
    }
)

_EVM_ADDRESS = re.compile(r"0x[0-9a-fA-F]{40}")

# (chain, address, endpoint) -> (answer expiry, result, refresh cooldown).
_cache: dict[tuple[str, str, str], tuple[float, dict[str, Any], float]] = {}
_refreshing: set[tuple[str, str, str]] = set()
# (endpoint, chain) -> (time until which we do not retry it, the reason it failed).
_backoff_until: dict[tuple[str, str], tuple[float, str]] = {}
_host_lock: dict[str, asyncio.Lock] = {}
_host_last: dict[str, float] = {}


class ExplorerError(Exception):
    """A failure whose message is ours, safe to show: never the explorer's text,
    which can echo the address or the key back. ``reason`` is the code the page
    translates."""

    def __init__(self, message: str, reason: str = "explorer_failed") -> None:
        super().__init__(message)
        self.reason = reason


class BackingOff(ExplorerError):
    """No request was sent: an earlier failure's back-off is still running. It
    must not start a new back-off of its own."""


def _now() -> float:
    return time.monotonic()


def _result(
    state: str,
    chain: str,
    *,
    arrived: bool | None = None,
    source: str | None = None,
    detail: str | None = None,
    reason: str | None = None,
) -> dict[str, Any]:
    return {
        "state": state,
        "chain": chain,
        # Only a known answer carries one; anything else is "we could not tell".
        "arrived": arrived if state == KNOWN else None,
        "source": source,
        "detail": detail,
        # Why we could not tell, as a code the page translates. None when known.
        "reason": None if state == KNOWN else reason,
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
        raise ExplorerError("The explorer is limiting requests; trying again later.", "rate_limited")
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
    read = {}
    for stats in ("chain_stats", "mempool_stats"):
        block = payload.get(stats)
        if not isinstance(block, dict):
            raise ExplorerError(NOT_READABLE)
        _count(block.get("tx_count"))
        count, total = _count(block.get("funded_txo_count")), _count(block.get("funded_txo_sum"))
        spent_count, spent = _count(block.get("spent_txo_count")), _count(block.get("spent_txo_sum"))
        # Value with no output to carry it is a malformed answer. The reverse is
        # not: Bitcoin allows zero-value outputs, so outputs can sum to zero.
        if (count == 0 and total > 0) or (spent_count == 0 and spent > 0):
            raise ExplorerError(NOT_READABLE)
        read[stats] = (count, total, spent_count, spent)
    count, total, spent_count, spent = read["chain_stats"]
    m_count, m_total, m_spent_count, m_spent = read["mempool_stats"]
    # An address cannot spend outputs it never received: confirmed spending
    # must fit inside confirmed funding, and pending spending inside the rest.
    if spent_count > count or spent > total:
        raise ExplorerError(NOT_READABLE)
    if m_spent_count > count - spent_count + m_count or m_spent > total - spent + m_total:
        raise ExplorerError(NOT_READABLE)
    if total > 0:
        return True
    # Confirmed nothing. A payment still in the mempool can be evicted, so it
    # is "could not tell", never yes and never no.
    return None if m_total > 0 else False


def _value(text: Any) -> int:
    # isascii: isdecimal alone accepts digits from other scripts. The length
    # check keeps int() away from Python's conversion limit.
    if not isinstance(text, str) or not text.isascii() or not text.isdecimal() or len(text) > _MAX_DIGITS:
        raise ExplorerError(NOT_READABLE)
    value = int(text)
    if value > _UINT256_MAX:
        raise ExplorerError(NOT_READABLE)
    return value


def _addr(a: Any) -> str:
    """An EVM address, lowercased. Anything else is a malformed row: read as
    "some other address", it could hide a receipt."""
    if not isinstance(a, str) or not _EVM_ADDRESS.fullmatch(a):
        raise ExplorerError(NOT_READABLE)
    return a.lower()


def _incoming(row: Any, address: str, action: str) -> bool:
    """Whether one Etherscan row moved value INTO ``address`` from elsewhere.

    Strict on purpose: every field the row must carry is checked BEFORE the row
    is judged, so a malformed row is a malformed answer, never a row that "does
    not count". A transfer from the address to itself brings nothing in.
    """
    if not isinstance(row, dict):
        raise ExplorerError(NOT_READABLE)
    address = address.lower()
    if action == "txsBeaconWithdrawal":
        target, amount = _addr(row.get("address")), _value(row.get("amount"))
        return target == address and amount > 0
    if action == "getminedblocks":
        # Listed per address, so every row is this address's block.
        return _value(row.get("blockReward")) > 0
    sender = _addr(row.get("from"))
    if action in ("tokentx", "tokennfttx", "token1155tx"):
        to = _addr(row.get("to"))
        if action == "tokennfttx":
            # An ERC-721 token has no amount; its id must still be there.
            _value(row.get("tokenID"))
            amount = 1
        else:
            if action == "token1155tx":
                _value(row.get("tokenID"))
            amount = _value(row.get("tokenValue" if action == "token1155tx" else "value"))
        # A Transfer event to the address. It does not prove who sent it, or
        # that the token is worth anything; the UI says so.
        return to == address and sender != address and amount > 0
    value = _value(row.get("value"))
    if row.get("isError") not in ("0", "1"):
        raise ExplorerError(NOT_READABLE)
    if action == "txlist" and row.get("txreceipt_status") not in ("0", "1", ""):
        # "" is a transaction from before receipts carried a status.
        raise ExplorerError(NOT_READABLE)
    kind = row.get("type") if action == "txlistinternal" else "call"
    if kind not in _VALUE_TRACES and kind not in _NO_VALUE_TRACES:
        raise ExplorerError(NOT_READABLE)
    raw_to = row.get("to")
    # An empty `to` is a contract creation: the credit goes to the contract created.
    to = _addr(row.get("contractAddress")) if raw_to == "" else _addr(raw_to)
    if row["isError"] == "1" or row.get("txreceipt_status") == "0" or kind in _NO_VALUE_TRACES:
        return False
    return to == address and sender != address and value > 0


async def _paced(client: httpx.AsyncClient, host: str, url: str, backoff_key: tuple[str, str], **params: Any) -> Any:
    lock = _host_lock.setdefault(host, asyncio.Lock())
    async with lock:
        wait = _host_last.get(host, 0) + ETHERSCAN_PACE - _now()
        if wait > 0:
            await asyncio.sleep(wait)
        # Another address on this chain may have failed while this request
        # waited in line: then it must not go out either.
        _raise_if_backing_off(backoff_key)
        try:
            return await _get_json(client, url, **params)
        finally:
            _host_last[host] = _now()


def _raise_if_backing_off(key: tuple[str, str]) -> None:
    until, reason = _backoff_until.get(key, (0.0, "explorer_failed"))
    if until > _now():
        raise BackingOff("Backing off after a recent failure from this explorer.", reason)


async def _etherscan(client: httpx.AsyncClient, chain: str, address: str, key: str) -> bool | None:
    """True on any incoming transfer, False when every list is complete and
    holds none, None when a list was full. Raises when a list could not be read
    and no other list showed a receipt."""
    host = httpx.URL(ETHERSCAN_URL).host
    complete = True
    failure: ExplorerError | None = None
    for listed in ETHERSCAN_ACTIONS[chain]:
        action = listed.split("/")[0]
        try:
            payload = await _paced(
                client,
                host,
                ETHERSCAN_URL,
                (ETHERSCAN_URL, chain),
                chainid=ETHERSCAN_CHAIN_IDS[chain],
                module="account",
                action=action,
                address=address,
                page=1,
                offset=PAGE,
                sort="asc",
                apikey=key,
                **_ACTION_PARAMS.get(listed, {}),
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
            if status == "0" and isinstance(message, str) and message in ETHERSCAN_EMPTY and rows == []:
                continue
            # Every other answer is an error. Its text can echo the key or the
            # address, so only a fixed sentence leaves this function.
            reason = rows.lower() if isinstance(rows, str) else ""
            # Rate limits first: "Max rate limit reached, please use API Key"
            # names a key but is a rate limit.
            if "rate limit" in reason:
                raise ExplorerError("Etherscan is limiting requests; trying again later.", "rate_limited")
            if "key" in reason:
                raise ExplorerError("Etherscan refused the API key.", "key_refused")
            raise ExplorerError("Etherscan answered with an error.")
        except BackingOff as exc:
            # Nothing more may be sent: stop here, keeping the earlier failure.
            failure = failure or exc
            break
        except ExplorerError as exc:
            if exc.reason in _KEY_WIDE:
                # Every other list would get the same answer and spend more of the key's quota.
                failure = exc
                break
            # Keep reading the other lists: one of them may still show a receipt.
            failure = failure or exc
        except (TypeError, ValueError, KeyError, AttributeError, RecursionError):
            # A malformed answer we did not foresee is still one list's failure.
            failure = failure or ExplorerError(NOT_READABLE)
    if failure is not None:
        raise failure
    return False if complete else None


def normalise(chain: str, address: str) -> str:
    """The one spelling of ``address`` on ``chain``: trimmed, and an EVM or
    bech32 address in lower case. Base58 is case-sensitive and stays as typed."""
    text = (address or "").strip()
    spec = onchain.CHAINS.get((chain or "").lower())
    if spec is None:
        return text
    if spec.kind == "evm" or (spec.hrp and text.lower().startswith(f"{spec.hrp}1")):
        return text.lower()
    return text


def _incomplete_receipt(chain: str, host: str | None) -> dict[str, Any]:
    return _result(
        UNREACHABLE,
        chain,
        source=host,
        detail="Not decided: the history is incomplete or pending.",
        reason="incomplete",
    )


async def receipts(
    chain: str, address: str, *, client: httpx.AsyncClient | None = None, fresh: bool = False
) -> dict[str, Any]:
    """Whether anything ever arrived at ``address`` on ``chain``, or why we cannot tell.

    ``fresh`` skips the cached answer (a running back-off still applies), for a
    caller about to say something a payout minutes ago would make untrue.
    """
    slug = (chain or "").lower()
    if slug in _UNSUPPORTED_WHY:
        reason, detail = _UNSUPPORTED_WHY[slug]
        return _result(UNSUPPORTED, slug, detail=detail, reason=reason)
    spec = onchain.CHAINS.get(slug)
    if spec is None or (spec.kind == "evm" and slug not in ETHERSCAN_CHAIN_IDS):
        return _result(UNSUPPORTED, slug, detail="No explorer is configured for this chain.", reason="no_explorer")
    if not onchain.address_looks_valid(slug, address or ""):
        return _result(
            INVALID, slug, detail="That address is not well formed for this chain.", reason="invalid_address"
        )
    url, why_not = onchain.endpoint(spec)
    if url is None:
        # The operator turned this chain off; that covers receipts too.
        return _result(UNSUPPORTED, slug, detail=why_not, reason="chain_off")
    address = normalise(slug, address)
    if spec.kind == "evm" and int(address, 16) == 0:
        # The zero address is where tokens are burned: nobody's payout address.
        return _result(
            INVALID, slug, detail="That address is not well formed for this chain.", reason="invalid_address"
        )

    if spec.kind == "kaspa":
        # Only a positive balance proves anything here; see the module docstring.
        found = await onchain.balance(slug, address, client=client)
        if found.get("state") != onchain.KNOWN:
            # A failed read is not a zero balance: retrying may still show one.
            return _result(UNREACHABLE, slug, detail="The Kaspa balance could not be read.", reason="explorer_failed")
        if found.get("amount") and found["amount"] > 0:
            return _result(KNOWN, slug, arrived=True, source=found.get("source"))
        return _result(
            UNREACHABLE,
            slug,
            detail="Kaspa's explorer cannot list an address's full history; only a balance above zero shows a receipt.",
            reason="kaspa_history",
        )

    key = ""
    if spec.kind == "evm":
        key = os.environ.get("CASHPILOT_ETHERSCAN_API_KEY", "").strip()
        if not key:
            return _result(
                NO_KEY, slug, detail="Set CASHPILOT_ETHERSCAN_API_KEY to your own Etherscan API key.", reason="no_key"
            )
        resolved, host = ETHERSCAN_URL, httpx.URL(ETHERSCAN_URL).host
    elif spec.kind == "esplora":
        resolved, host = str(url), url.host
    else:
        return _result(UNSUPPORTED, slug, detail="No explorer is configured for this chain.", reason="no_explorer")

    cache_key = (slug, address, resolved)
    hit = _cache.get(cache_key)
    now = _now()
    if hit:
        expires, answer, retry_after = hit
        if not fresh and expires > now:
            return dict(answer)
        if retry_after > now:
            return _incomplete_receipt(slug, host)
    if cache_key in _refreshing:
        return _incomplete_receipt(slug, host)
    try:
        _raise_if_backing_off((resolved, slug))
    except ExplorerError as exc:
        return _result(UNREACHABLE, slug, detail=str(exc), reason=exc.reason)

    owns_client = client is None
    if owns_client:
        try:
            client = httpx.AsyncClient(
                timeout=TIMEOUT, event_hooks=http_client.limit_answer(http_client.MAX_EXPLORER_ANSWER)
            )
        except Exception as exc:  # noqa: BLE001 - e.g. a proxy setting httpx cannot use
            logger.warning("Could not set up the %s explorer client: %s", slug, type(exc).__name__)
            return _result(UNREACHABLE, slug, detail=NO_ANSWER, reason="explorer_failed")
    _refreshing.add(cache_key)
    try:
        if spec.kind == "esplora":
            arrived = await _esplora(client, resolved, address)
        else:
            arrived = await _etherscan(client, slug, address, key)
    except ExplorerError as exc:
        if not isinstance(exc, BackingOff):
            # A skipped request keeps the running back-off as it is. A rate limit
            # or a refused key covers the key on every chain, not just this one.
            paused = ETHERSCAN_CHAIN_IDS if spec.kind == "evm" and exc.reason in _KEY_WIDE else (slug,)
            for chain in paused:
                _backoff_until[(resolved, chain)] = (_now() + BACKOFF, exc.reason)
        logger.warning("Could not read %s receipts: %s", slug, exc)
        return _result(UNREACHABLE, slug, detail=str(exc), reason=exc.reason)
    except Exception as exc:  # noqa: BLE001 - every failure means "could not tell"
        _backoff_until[(resolved, slug)] = (_now() + BACKOFF, "explorer_failed")
        logger.warning("Could not read %s receipts: %s", slug, type(exc).__name__)
        return _result(UNREACHABLE, slug, detail=NOT_READABLE, reason="explorer_failed")
    finally:
        try:
            if owns_client:
                await _close(client)
        finally:
            _refreshing.discard(cache_key)

    out = _incomplete_receipt(slug, host) if arrived is None else _result(KNOWN, slug, arrived=arrived, source=host)
    now = _now()
    for stale in [k for k, (expires, _, retry_after) in _cache.items() if max(expires, retry_after) <= now]:
        del _cache[stale]
    # An incomplete refresh cannot replace a still-valid answer. Return the
    # incomplete result to the caller so it suppresses any overdue warning.
    cached = _cache.get(cache_key)
    retry_after = now + INCOMPLETE_RETRY if arrived is None else 0.0
    if arrived is None and cached and cached[1]["state"] == KNOWN:
        _cache[cache_key] = (cached[0], cached[1], retry_after)
    else:
        _cache[cache_key] = (now + (CACHE_TTL if arrived else NEGATIVE_TTL), dict(out), retry_after)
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
    try:
        client = httpx.AsyncClient(
            timeout=TIMEOUT, event_hooks=http_client.limit_answer(http_client.MAX_EXPLORER_ANSWER)
        )
    except Exception as exc:  # noqa: BLE001 - e.g. a proxy setting httpx cannot use
        logger.warning("Could not set up the explorer client: %s", type(exc).__name__)
        failed = {
            "state": UNREACHABLE,
            "arrived": None,
            "source": None,
            "detail": NO_ANSWER,
            "reason": "explorer_failed",
        }
        return {row["slug"]: {**failed, "chain": row["chain"], "address": row["address"]} for row in wanted}
    try:
        found = await asyncio.gather(*(receipts(r["chain"], r["address"], client=client) for r in wanted))
    finally:
        await _close(client)
    return {row["slug"]: {**result, "address": row["address"]} for row, result in zip(wanted, found, strict=True)}


async def _close(client: httpx.AsyncClient) -> None:
    """Close a client we opened. A failure to close must not lose the answers."""
    try:
        await client.aclose()
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not close the explorer client: %s", type(exc).__name__)


def reset_state() -> None:
    """Clear the cache, backoff and pacing. For tests."""
    _cache.clear()
    _refreshing.clear()
    _backoff_until.clear()
    _host_lock.clear()
    _host_last.clear()

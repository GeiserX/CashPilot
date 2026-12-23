"""Exchange rate service for CashPilot.

Fetches crypto-to-USD rates from CoinGecko and USD-to-fiat rates from
Frankfurter API.  Rates are cached in memory with periodic refresh
(every 15 minutes via the scheduler).

No API keys required — both services are free-tier.
"""

from __future__ import annotations

import asyncio
import logging
import math
import time
from datetime import UTC, date, datetime
from typing import Any

import httpx

logger = logging.getLogger(__name__)

# CoinGecko IDs for crypto tokens tracked by CashPilot collectors.
# Map: our internal currency code -> CoinGecko coin id
# Note: Grass *points* are NOT the GRASS token — they're an internal reward
# that converts to tokens only during airdrops at unknown ratios, so we
# intentionally do NOT map GRASS here.
# Currencies left unpriced ON PURPOSE. A reading in one of these has no rate
# because there is none to have, so it is not a gap in any total and must not
# be reported as one: Grass users were warned about "understated totals" on
# every computation, forever, about points that were never money.
UNPRICED_BY_DESIGN: frozenset[str] = frozenset({"GRASS"})

CRYPTO_IDS: dict[str, str] = {
    "MYST": "mysterium",
    # Anyone Protocol. The id really is "airtor-protocol" — the project was
    # renamed from ATOR and CoinGecko kept the original slug. Taken from the
    # collector, which has been querying that id for the price all along.
    "ANYONE": "airtor-protocol",
    # UpRock's token; its payout minimum is set in UPT (services/depin/uprock.yml).
    "UPT": "uprock",
    # Stablecoins some services pay in (Repocket USDT, Proxybase XYZ USDC); a
    # cash-out recorded in one must count toward the totals.
    "USDT": "tether",
    "USDC": "usd-coin",
    # Mining pools that pay in Bitcoin (OCEAN).
    "BTC": "bitcoin",
    # Mining pools that pay in Monero (SupportXMR).
    "XMR": "monero",
    "KAS": "kaspa",
    "ETC": "ethereum-classic",
    # Pearl mined by KRig. Kryptex account balances are credited in BTC.
    "PRL": "pearl-2",
    # Quantus mined by KRig, also credited in BTC on the Kryptex account.
    "QTC": "quantus",
    # GPU coins mined on Kryptex Pool with SRBMiner-Multi. Ravencoin, Ergo and
    # Xelis are credited in BTC on the Kryptex account; Quai is paid to a wallet.
    "RVN": "ravencoin",
    "ERG": "ergo",
    "XEL": "xelis",
    "QUAI": "quai-network",
    # Coins unMineable pays out that are not already listed above. Any other
    # coin is still tracked, in its own units, without a price.
    "BNB": "binancecoin",
    "DOGE": "dogecoin",
    "LTC": "litecoin",
    # unMineable's ticker for Nano (XNO); its API refuses "XNO" as a coin.
    "NANO": "nano",
    "SHIB": "shiba-inu",
    "TRX": "tron",
}

CACHE_TTL = 900  # 15 minutes
# Rates are considered stale (refreshes are failing) after 2x the cache TTL.
STALE_THRESHOLD = 2 * CACHE_TTL  # 30 minutes

# In-memory caches
_fiat_rates: dict[str, float] = {"USD": 1.0}
_crypto_usd: dict[str, float] = {}
# Crypto (CoinGecko) and fiat (Frankfurter) are independent sources with their own
# staleness clocks, each advanced ONLY on that source's own HTTP 200 -- a failure
# on one source must never mark the other source's rates stale, and must never be
# papered over as "fresh" for the source that actually failed.
_crypto_last_fetch: float = 0
_fiat_last_fetch: float = 0
# Aggregate clock kept for backward-compat callers (rates_stale()/get_all()). It
# reflects the WORSE of the two sources (the older of the two timestamps), so a
# partial failure is never reported as fully fresh.
_last_fetch: float = 0


async def refresh() -> None:
    """Fetch latest exchange rates from external APIs.

    Only a genuine HTTP 200 from a source advances THAT source's own last-fetch
    time -- a non-200 (or an unreachable API) leaves it untouched so staleness is
    tracked per-source and a partial failure can't mislabel the other source.
    """
    global _last_fetch

    try:
        from app import http_client

        async with httpx.AsyncClient(
            timeout=15, follow_redirects=True, verify=http_client.default_ssl_context()
        ) as client:
            # Fetch both sources concurrently — they update independent state, so a slow
            # provider no longer serializes behind the other. This roughly halves the
            # worst case (two 15s-timeout calls: 30s -> 15s), which matters most at
            # startup, where the first collection waits for this refresh.
            # return_exceptions so one source's network failure can't discard the other's
            # success (each source still tracks its own last-fetch / non-200 internally).
            results = await asyncio.gather(_fetch_crypto(client), _fetch_fiat(client), return_exceptions=True)
        for r in results:
            if isinstance(r, Exception):
                # A timeout has an empty str(); name its class so the line says what failed.
                logger.error("Exchange rate fetch failed: %s", str(r) or type(r).__name__)

        _last_fetch = min(_crypto_last_fetch, _fiat_last_fetch)
        logger.info(
            "Exchange rates updated: %d fiat currencies, %d crypto tokens",
            len(_fiat_rates),
            len(_crypto_usd),
        )
    except Exception as exc:
        logger.error("Exchange rate fetch failed: %s", str(exc) or type(exc).__name__)


async def _fetch_crypto(client: httpx.AsyncClient) -> None:
    """Fetch crypto→USD from CoinGecko (free, no key). Updates crypto state in place."""
    global _crypto_usd, _crypto_last_fetch
    if not CRYPTO_IDS:
        # Nothing to fetch -- don't let an empty crypto map hold the aggregate
        # staleness clock back forever.
        _crypto_last_fetch = time.time()
        return
    ids = ",".join(CRYPTO_IDS.values())
    resp = await client.get(
        "https://api.coingecko.com/api/v3/simple/price",
        params={"ids": ids, "vs_currencies": "usd"},
    )
    if resp.status_code == 200:
        data = resp.json()
        for token, cg_id in CRYPTO_IDS.items():
            price = (data.get(cg_id) or {}).get("usd")
            if price is not None:
                _crypto_usd[token] = float(price)
        _crypto_last_fetch = time.time()
    else:
        logger.warning("exchange rate fetch got HTTP %s from %s", resp.status_code, "CoinGecko")


async def _fetch_fiat(client: httpx.AsyncClient) -> None:
    """Fetch USD→fiat from Frankfurter (free, no key). Updates fiat state in place."""
    global _fiat_rates, _fiat_last_fetch
    # The current address: api.frankfurter.app/latest answers 301 to this one,
    # which cost a second request on every refresh.
    resp = await client.get(
        "https://api.frankfurter.dev/v1/latest",
        params={"from": "USD"},
    )
    if resp.status_code == 200:
        data = resp.json()
        new_rates: dict[str, float] = {"USD": 1.0}
        for code, rate in data.get("rates", {}).items():
            new_rates[code] = float(rate)
        _fiat_rates = new_rates
        _fiat_last_fetch = time.time()
    else:
        logger.warning("exchange rate fetch got HTTP %s from %s", resp.status_code, "Frankfurter")


#: How far back CoinGecko's free tier answers a daily price history. A longer
#: window answers 401 without a paid key, so the backfill asks for exactly this.
HISTORY_DAYS = 365
_DAY_MS = 86_400_000


async def fetch_daily_usd_prices(currency: str) -> dict[str, float]:
    """USD price of one unit of ``currency`` per UTC day, ``{"YYYY-MM-DD": price}``.

    For filling in the rate of a reading stored before rates were recorded, so
    each reading is priced at its own day and never at today's. Empty on any
    failure: a day with no price stays unpriced, which is honest, while a guess
    would quietly restate history.

    The price of day D is CoinGecko's 00:00 UTC point of D, the price at the
    start of that day. That is the figure CoinGecko itself gives as the price of
    a date. The series ends with an extra point for "now", which is not at
    midnight; only midnight points are used, so today's price can never stand
    in for a past day.
    """
    coin = CRYPTO_IDS.get(currency)
    if coin is None:
        return {}
    try:
        from app import http_client

        async with httpx.AsyncClient(
            timeout=15, follow_redirects=True, verify=http_client.default_ssl_context()
        ) as client:
            resp = await client.get(
                f"https://api.coingecko.com/api/v3/coins/{coin}/market_chart",
                params={"vs_currency": "usd", "days": HISTORY_DAYS, "interval": "daily"},
            )
        if resp.status_code != 200:
            logger.warning("rate history for %s got HTTP %s from CoinGecko", currency, resp.status_code)
            return {}
        prices: dict[str, float] = {}
        for stamp, price in resp.json()["prices"]:
            # A zero, negative or NaN price is passed on: the writer refuses it
            # with the same rule that reads rates back (database._usd_rate).
            if price is None or int(stamp) % _DAY_MS:
                continue
            day = datetime.fromtimestamp(int(stamp) / 1000, UTC).strftime("%Y-%m-%d")
            prices.setdefault(day, float(price))
        return prices
    except Exception as exc:
        # A timeout has an empty str(); name its class so the line says what failed.
        logger.warning("rate history for %s failed: %s", currency, str(exc) or type(exc).__name__)
        return {}


class UnknownFiat(ValueError):
    """Frankfurter has no daily rates for this currency and range."""


async def fetch_daily_fiat_rates(currency: str, start: str, end: str) -> dict[str, float] | None:
    """Return USD-to-fiat ECB rates by day, or None if the response is unusable."""
    if currency == "USD":
        return {start: 1.0}

    try:
        from app import http_client

        async with httpx.AsyncClient(timeout=15, verify=http_client.default_ssl_context()) as client:
            response = await client.get(
                f"https://api.frankfurter.dev/v1/{start}..{end}",
                params={"from": "USD", "to": currency},
            )
        if response.status_code == 404:
            raise UnknownFiat(currency)
        response.raise_for_status()

        payload = response.json()
        if payload["base"] != "USD":
            logger.warning("daily %s rates from Frankfurter refused: base is not USD", currency)
            return None
        rates = {}
        for day, quoted in payload["rates"].items():
            rate = quoted[currency]
            if (
                date.fromisoformat(day).isoformat() != day
                or day > end
                or isinstance(rate, bool)
                or not isinstance(rate, (int, float))
                or not math.isfinite(rate)
                or rate <= 0
            ):
                logger.warning("daily %s rates from Frankfurter refused: bad rate or date", currency)
                return None
            rates[day] = float(rate)
        # A quote from after the start cannot price the opening days.
        if not rates or min(rates) > start:
            logger.warning("daily %s rates from Frankfurter refused: they do not cover %s", currency, start)
            return None
        return rates
    except UnknownFiat:
        raise
    except httpx.HTTPStatusError as exc:
        logger.warning("daily %s rates from Frankfurter failed: HTTP %s", currency, exc.response.status_code)
        return None
    except (httpx.HTTPError, ValueError, KeyError, TypeError, AttributeError, OverflowError) as exc:
        # The class only: an exception message can quote the response body.
        logger.warning("daily %s rates from Frankfurter failed: %s", currency, type(exc).__name__)
        return None


def rates_stale() -> bool:
    """Return True if cached rates are stale (refreshes appear to be failing).

    Rates are stale once more than ``STALE_THRESHOLD`` seconds have elapsed
    since the last successful fetch (``_last_fetch`` is only updated on
    success, and reflects the WORSE of the crypto/fiat sources -- see
    ``crypto_rates_stale()``/``fiat_rates_stale()`` for the per-source signal).
    A never-fetched cache (``_last_fetch == 0``) is also stale. Callers can use
    this to avoid silently summing balances against rates that may be badly
    out of date.
    """
    return time.time() - _last_fetch > STALE_THRESHOLD


def crypto_rates_stale() -> bool:
    """Return True if crypto rates are stale (CoinGecko refreshes are failing)."""
    return time.time() - _crypto_last_fetch > STALE_THRESHOLD


def fiat_rates_stale() -> bool:
    """Return True if fiat rates are stale (Frankfurter refreshes are failing)."""
    return time.time() - _fiat_last_fetch > STALE_THRESHOLD


def is_fiat(currency: str | None) -> bool:
    """True for USD and every currency Frankfurter priced. A missing code is USD."""
    return str(currency or "USD").strip().upper() in _fiat_rates


def fiat_rates_loaded() -> bool:
    """True once Frankfurter has priced any currency besides USD's own 1.0."""
    return len(_fiat_rates) > 1


#: The currencies Frankfurter v1 prices (api.frankfurter.dev/v1/currencies): the
#: ECB reference rates, EUR, and USD. BGN is not among them.
#: A typed currency is checked against this list while the live rates have
#: not loaded, so an offline save of a real code still works and a code no
#: rate will ever price ("ABC") is refused either way. Once the rates load,
#: they decide (:func:`is_supported_fiat`).
FRANKFURTER_CURRENCIES: frozenset[str] = frozenset(
    {
        "AUD", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD",
        "HUF", "IDR", "ILS", "INR", "ISK", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD",
        "PHP", "PLN", "RON", "SEK", "SGD", "THB", "TRY", "USD", "ZAR",
    }
)  # fmt: skip


def is_supported_fiat(currency: str) -> bool:
    """True for a code the loaded rates price, or before they load, one Frankfurter prices."""
    if fiat_rates_loaded():
        return is_fiat(currency)
    return currency.strip().upper() in FRANKFURTER_CURRENCIES


def get_all() -> dict[str, Any]:
    """Return all cached rates for the frontend."""
    return {
        "fiat": dict(_fiat_rates),
        "crypto_usd": dict(_crypto_usd),
        "last_updated": _last_fetch,
        "stale": rates_stale(),
        "crypto_stale": crypto_rates_stale(),
        "fiat_stale": fiat_rates_stale(),
    }


def from_usd(amount: float, currency: str) -> float | None:
    """Convert a USD amount into *currency*. The inverse of :func:`to_usd`.

    ``_fiat_rates`` stores USD->X rates, so this MULTIPLIES where ``to_usd``
    divides. Getting that backwards would be worse than not converting at all,
    which is why the two live next to each other.

    Fiat only: a USD figure has no meaningful expression in a provider's token,
    and inventing one would put a crypto amount where a currency belongs.
    Returns None when no rate is available.
    """
    if currency == "USD":
        return amount
    rate = _fiat_rates.get(currency)
    if rate and rate > 0:
        return amount * rate
    return None


def to_usd(amount: float, currency: str) -> float | None:
    """Convert an amount in *currency* to USD.

    Returns None if no rate is available (e.g. unknown token).
    """
    if currency == "USD":
        return amount
    if currency in _crypto_usd:
        return amount * _crypto_usd[currency]
    # Fiat: _fiat_rates stores USD->X rates, so divide to get X->USD
    if currency in _fiat_rates and _fiat_rates[currency] > 0:
        return amount / _fiat_rates[currency]
    return None

"""Collector registry for CashPilot.

Maps service slugs to their collector classes and provides a factory
to instantiate collectors for all currently deployed services.
"""

from __future__ import annotations

import hashlib
import logging
from typing import Any

from app import catalog
from app.collectors.anyone import AnyoneCollector
from app.collectors.base import BaseCollector, EarningsResult
from app.collectors.bitping import BitpingCollector
from app.collectors.bytelixir import BytelixirCollector
from app.collectors.earnapp import EarnAppCollector
from app.collectors.earnfm import EarnFMCollector
from app.collectors.grass import GrassCollector
from app.collectors.herominers import HeroMinersKaspaCollector, HeroMinersPearlCollector, HeroMinersQuantusCollector
from app.collectors.honeygain import HoneygainCollector
from app.collectors.idlepay import IdlePayCollector
from app.collectors.iproyal import IPRoyalCollector
from app.collectors.mysterium_claim import MysteriumClaimAdapter
from app.collectors.mystnodes import MystNodesCollector
from app.collectors.ocean import OceanCollector
from app.collectors.packetstream import PacketStreamCollector
from app.collectors.proxyrack import ProxyRackCollector
from app.collectors.repocket import RepocketCollector
from app.collectors.salad import SaladCollector
from app.collectors.storj import StorjCollector
from app.collectors.supportxmr import SupportXMRCollector
from app.collectors.traffmonetizer import TraffmonetizerCollector
from app.collectors.twominers import TwoMinersETCCollector
from app.collectors.unmineable import UnMineableCollector

logger = logging.getLogger(__name__)

# slug -> collector class
COLLECTOR_MAP: dict[str, type[BaseCollector]] = {
    "anyone-protocol": AnyoneCollector,
    "honeygain": HoneygainCollector,
    "earnapp": EarnAppCollector,
    "iproyal": IPRoyalCollector,
    "mysterium": MystNodesCollector,
    "storj": StorjCollector,
    "traffmonetizer": TraffmonetizerCollector,
    "repocket": RepocketCollector,
    "proxyrack": ProxyRackCollector,
    "bitping": BitpingCollector,
    "earnfm": EarnFMCollector,
    "packetstream": PacketStreamCollector,
    "grass": GrassCollector,
    "bytelixir": BytelixirCollector,
    "salad": SaladCollector,
    "ocean": OceanCollector,
    "supportxmr": SupportXMRCollector,
    "herominers-kas": HeroMinersKaspaCollector,
    "herominers-prl": HeroMinersPearlCollector,
    "herominers-quantus": HeroMinersQuantusCollector,
    "2miners-etc": TwoMinersETCCollector,
    "unmineable": UnMineableCollector,
    "idlepay": IdlePayCollector,
}

# Map of slug -> list of config keys needed to instantiate the collector
_COLLECTOR_ARGS: dict[str, list[str]] = {
    "anyone-protocol": ["fingerprints"],
    "honeygain": ["email", "password"],
    "earnapp": ["oauth_token"],
    "iproyal": ["email", "password"],
    "mysterium": ["email", "password"],
    "storj": ["?api_url"],
    "traffmonetizer": ["token"],
    "repocket": ["email", "password"],
    "proxyrack": ["api_key"],
    "bitping": ["email", "password"],
    "earnfm": ["email", "password"],
    "idlepay": ["email", "password"],
    "packetstream": ["auth_token"],
    "grass": ["access_token"],
    # bytelixir_session expires ~2h after issue, so on its own this collector
    # dies the same afternoon it is set up. remember_web is the durable cookie
    # (a year) that lets the session be re-established, and xsrf_token is needed
    # alongside it. Both are optional so a session-only setup still works, but
    # they must be declared here or the UI never asks for them and the values
    # are never passed to the collector — which accepts them already.
    "bytelixir": ["session_cookie", "?remember_web", "?xsrf_token"],
    "salad": ["auth_cookie"],
    # These pools look up stats by a public payout address.
    "ocean": ["address"],
    "supportxmr": ["address"],
    "herominers-kas": ["address"],
    "herominers-prl": ["address"],
    "herominers-quantus": ["address"],
    "2miners-etc": ["address"],
    # unMineable pays in the coin you pick, so its stats need the coin too.
    "unmineable": ["address", "coin"],
}

# How long each credential actually lasts, and why it matters.
#
# Several collectors need a value copied out of a browser, and some of those die
# within hours. Without this the UI cannot warn before a collector goes silent,
# and the user only finds out when earnings stop being recorded - by which point
# the failure looks the same as a provider outage.
#
# `hours` is the expected usable lifetime (None = no known expiry, e.g. an
# account password or an API key that lasts until revoked). `durable` marks the
# long-lived alternative where a service offers both. `why` is shown to the user.
CREDENTIAL_LIFETIMES: dict[str, dict[str, dict[str, object]]] = {
    "bytelixir": {
        "session_cookie": {
            "hours": 2,
            "durable": False,
            "why": (
                "Bytelixir's session cookie expires about 2 hours after it is issued. "
                "On its own this collector stops working the same afternoon you set it up."
            ),
        },
        "remember_web": {
            "hours": 24 * 365,
            "durable": True,
            "why": (
                "The durable 'remember me' cookie, good for about a year. Supply this "
                "alongside the session cookie so the session can be re-established "
                "instead of dying in a couple of hours."
            ),
        },
        "xsrf_token": {
            "hours": 24 * 365,
            "durable": True,
            "why": "Needed alongside the remember-me cookie to re-establish a session.",
        },
    },
    "earnapp": {
        "oauth_token": {
            "hours": None,
            "durable": True,
            "why": "Lasts until you sign out of EarnApp or revoke the session.",
        },
    },
    "packetstream": {
        "auth_token": {
            "hours": None,
            "durable": True,
            "why": "A browser session JWT. Lasts until you log out of PacketStream.",
        },
    },
    "grass": {
        "access_token": {
            "hours": None,
            "durable": True,
            "why": "Bearer token from browser localStorage, a JWT that states its own expiry (about a year); the date shown comes from the token.",
        },
    },
    "traffmonetizer": {
        "token": {
            # No age verdict: tokens have lasted from about a week to 12 days,
            # so any fixed figure says "expired" about one that still works.
            # The provider's own rejection is what marks it expired.
            "hours": None,
            "durable": False,
            "why": (
                "The dashboard's authToken from browser localStorage expires after some days, with no "
                "fixed lifetime, and the login form is captcha-gated, so only a person can renew it. "
                "It shows as expired once Traffmonetizer rejects it."
            ),
        },
    },
    "salad": {
        "auth_cookie": {
            "hours": None,
            "durable": True,
            "why": "Salad's auth cookie. Lasts until you log out.",
        },
    },
}


def credential_lifetime(slug: str, field: str) -> dict[str, object] | None:
    """Return the lifetime metadata for one credential field, if known."""
    return CREDENTIAL_LIFETIMES.get(slug, {}).get(field)


def durable_alternative(slug: str) -> list[str]:
    """Fields for this service that outlive its short-lived credential."""
    return [f for f, meta in CREDENTIAL_LIFETIMES.get(slug, {}).items() if meta.get("durable")]


_cached_collectors: dict[str, BaseCollector] = {}
_cached_kwargs: dict[str, dict[str, str]] = {}
_stale: list[BaseCollector] = []


async def _close_stale() -> None:
    """Close collectors evicted from cache due to config changes."""
    global _stale
    for c in _stale:
        await c.close()
    _stale = []


def _collector_kwargs(slug: str, config: dict[str, str]) -> tuple[dict[str, str], list[str]]:
    """Constructor kwargs for ``slug``'s collector from config, and the required keys missing."""
    kwargs: dict[str, str] = {}
    missing: list[str] = []
    for arg in _COLLECTOR_ARGS.get(slug, []):
        optional = arg.startswith("?")
        arg_name = arg.lstrip("?")
        config_key = f"{slug}_{arg_name}"
        val = config.get(config_key, "")
        if not val and not optional:
            missing.append(config_key)
        elif val:
            kwargs[arg_name] = val
    return kwargs, missing


#: Claim adapters (app/claim_adapters.py), per slug. A new entry needs a live
#: read of the provider's terms first (services/_schema.yml, daily_reward).
CLAIM_ADAPTERS: dict[str, type] = {"mysterium": MysteriumClaimAdapter}


def account_setting(slug: str, config: dict[str, str]) -> str | None:
    """The login setting whose replacement starts a new collection stream.

    The first constructor argument is the email, pool address, or, where
    there is no separate login, the token or endpoint itself.
    """
    args = _COLLECTOR_ARGS.get(slug)
    if not args:
        return None
    key = f"{slug}_{args[0].lstrip('?')}"
    if key in config:
        return key
    collector = (catalog.get_service(slug) or {}).get("collector") or {}
    return key if collector.get("account_setting_optional") is True else None


def has_credentials(slug: str, config: dict[str, str]) -> bool:
    """Whether every required credential of ``slug``'s collector is saved."""
    return slug in COLLECTOR_MAP and not _collector_kwargs(slug, config)[1]


def login_fingerprint(slug: str, config: dict[str, str]) -> str | None:
    """A sha256 of who the saved login is, or None without full credentials.

    Built from the collector's required args that are not secret (an email, a
    username, a payout address), never from a password or a token, so a new
    password for the same account keeps the fingerprint and another account
    changes it. Values are compared trimmed and lower-cased, as providers
    match an email. A collector whose only args are secrets has no identity
    to compare: every login of it gives the same fingerprint.
    """
    if not has_credentials(slug, config):
        return None
    # Late: app.database needs aiosqlite, which the catalog scripts that read
    # COLLECTOR_MAP (cashpilot-tools-catalog generate-readme-tables) run without.
    from app.database import _is_secret_key

    parts = [slug]
    for arg in _COLLECTOR_ARGS.get(slug, []):
        key = f"{slug}_{arg}"
        if arg.startswith("?") or _is_secret_key(key):
            continue
        parts.append(f"{arg}={config.get(key, '').strip().lower()}")
    return hashlib.sha256("\n".join(parts).encode()).hexdigest()


def build_collector(slug: str, config: dict[str, str]) -> BaseCollector | None:
    """A fresh, uncached collector for one-off calls, or None without full credentials.

    Outside the collection cache on purpose: make_collectors() evicts every slug it
    is not given, so asking it for one service would drop all the others. The
    caller closes it.
    """
    if slug not in COLLECTOR_MAP:
        return None
    kwargs, missing = _collector_kwargs(slug, config)
    return None if missing else COLLECTOR_MAP[slug](**kwargs)


def _is_dead_service(slug: str) -> bool:
    """True when the catalog marks ``slug`` as discontinued (status == 'dead')."""
    from app import catalog

    svc = catalog.get_service(slug)
    return bool(svc and svc.get("status") == "dead")


def make_collectors(
    deployments: list[dict[str, Any]],
    config: dict[str, str],
) -> list[BaseCollector]:
    """Create or retrieve cached collector instances for deployed services.

    Reuses a cached instance when the resolved kwargs for a slug match
    the previous invocation. Evicts stale instances when config changes
    or a service is marked discontinued in the catalog.
    """
    collectors: list[BaseCollector] = []
    active_slugs: set[str] = set()

    for dep in deployments:
        slug = dep.get("slug", "")
        if slug not in COLLECTOR_MAP:
            continue
        if _is_dead_service(slug):
            continue

        cls = COLLECTOR_MAP[slug]
        kwargs, missing = _collector_kwargs(slug, config)

        if missing:
            logger.warning(
                "Skipping collector for %s — missing config keys: %s",
                slug,
                missing,
            )
            continue

        active_slugs.add(slug)

        # Reuse cached instance if kwargs unchanged
        if slug in _cached_collectors and _cached_kwargs.get(slug) == kwargs:
            collectors.append(_cached_collectors[slug])
            logger.debug("Reusing cached collector for %s", slug)
            continue

        # Config changed or new slug — evict old instance
        if slug in _cached_collectors:
            _stale.append(_cached_collectors[slug])

        try:
            instance = cls(**kwargs)
            _cached_collectors[slug] = instance
            _cached_kwargs[slug] = kwargs
            collectors.append(instance)
            logger.debug("Created collector for %s", slug)
        except Exception as exc:
            logger.warning("Failed to create collector for %s: %s", slug, type(exc).__name__)

    # Evict collectors for slugs no longer deployed
    for slug in list(_cached_collectors.keys()):
        if slug not in active_slugs:
            _stale.append(_cached_collectors.pop(slug))
            _cached_kwargs.pop(slug, None)

    return collectors


def fully_configured_slugs(config: dict[str, str]) -> set[str]:
    """Slugs whose every REQUIRED credential key has a value in ``config``.

    The one predicate behind "this service's credentials are complete". It is
    what Settings renders as the green "Configured" badge, what decides whether
    saving credentials starts tracking a service, and what the startup backfill
    uses to catch credentials stored before tracking existed. Three copies of it
    would eventually disagree, and the failure when they do is silent: a badge
    that says Configured for a service nothing collects.

    REQUIRED only. Optional args (``?``-prefixed in ``_COLLECTOR_ARGS``) are
    exactly the ones a collector works without, so demanding them would refuse
    to track a service that would collect perfectly well.

    A collector with no required args at all is NOT included. There is no
    credential to be complete, so "the user configured this" would be asserting
    something the user never did.
    """
    configured: set[str] = set()
    for slug in COLLECTOR_MAP:
        required = [f"{slug}_{arg}" for arg in _COLLECTOR_ARGS.get(slug, []) if not arg.startswith("?")]
        if required and all(config.get(key) for key in required):
            configured.add(slug)
    return configured


def build_one(slug: str, config: dict[str, str]) -> tuple[Any | None, list[str] | None]:
    """Build a single, UNCACHED collector for an on-demand credential test.

    Returns ``(collector, missing_config_keys)``, or ``(None, None)`` when
    construction failed. Uncached on purpose: the test
    button exists to check credentials the user just changed, and handing back a
    cached instance built from the previous values would validate the wrong
    thing and report success for a credential that no longer exists.

    Resolution reuses the same ``_COLLECTOR_ARGS`` table as ``make_collectors``
    so the two can never disagree about which keys a service needs.
    """
    cls = COLLECTOR_MAP.get(slug)
    if cls is None:
        return None, []

    kwargs, missing = _collector_kwargs(slug, config)
    if missing:
        return None, missing
    try:
        return cls(**kwargs), []
    except Exception as exc:
        logger.warning("Could not construct collector for %s: %s", slug, type(exc).__name__)
        return None, None


async def close_all_collectors() -> None:
    """Close all cached collector HTTP clients and clear the cache."""
    global _cached_collectors, _cached_kwargs
    for collector in _cached_collectors.values():
        await collector.close()
    _cached_collectors = {}
    _cached_kwargs = {}
    await _close_stale()


__all__ = [
    "BaseCollector",
    "EarningsResult",
    "COLLECTOR_MAP",
    "make_collectors",
    "close_all_collectors",
]

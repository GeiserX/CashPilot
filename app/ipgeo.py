"""Which network (ASN) an address belongs to, and the country it is registered in.

The network table is local. The UI downloads iptoasn.com's ip2asn-combined
table (public domain, PDDL v1.0, about 11 MB) into its own SQLite file beside
the main database, and every ``lookup`` reads that file: no address is sent to
a third party, from the server or from the browser. The quality classifier at
the end of this module is the exception: it sends an egress address to
``CASHPILOT_IP_REPUTATION_URL`` when that is set, and its callers in app/main.py
start it only when IP checks are ``online`` (docs/configuration.md).

The country is where the network is REGISTERED, not where the address is: a
global provider registered in the US reads US everywhere. The Activity page
labels it that way.

Keys are 32 hex digits of the IPv6 form, IPv4 as ::ffff:a.b.c.d, so one ordered
text column covers both families and a range lookup is one index probe.
"""

from __future__ import annotations

import asyncio
import contextlib
import gzip
import ipaddress
import logging
import os
import sqlite3
import threading
import time
from collections.abc import Iterator
from datetime import UTC, datetime
from email.utils import parsedate_to_datetime
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import httpx

from app import database
from app.i18n import t

logger = logging.getLogger(__name__)

DEFAULT_URL = "https://iptoasn.com/data/ip2asn-combined.tsv.gz"
#: Refresh when the table is older than this, and only while a worker is opted in.
MAX_AGE_SECONDS = 7 * 86400
DOWNLOAD_TIMEOUT = 120
#: A real table has hundreds of thousands of ranges; far fewer means a bad file.
MIN_ROWS = 1000
#: Caps, so a bad upstream (or a gzip bomb) cannot fill /data, the volume that
#: holds the main database. The real file is about 11 MB and 600k ranges.
MAX_DOWNLOAD_BYTES = 64 * 1024 * 1024
MAX_ROWS = 3_000_000
#: The same for the decompressed stream: a small gzip can expand without
#: bound. The real table is about 40 MB unpacked, its lines under 200 bytes,
#: and every line parses.
MAX_TABLE_BYTES = 512 * 1024 * 1024
MAX_LINE_BYTES = 4096
MAX_BAD_LINES = 1000

_lock = threading.Lock()


class DownloadBusy(RuntimeError):
    """A download is already running."""


def source_url() -> str:
    """Where the table comes from; empty disables the download."""
    return os.getenv("CASHPILOT_ACTIVITY_ASN_URL", DEFAULT_URL).strip()


def db_path() -> Path:
    return database.DB_DIR / "ipgeo.sqlite"


def key(ip: str) -> str | None:
    """The 32-hex key of an address (IPv4 mapped into IPv6), or None."""
    try:
        addr = ipaddress.ip_address(ip)
    except ValueError:
        return None
    if isinstance(addr, ipaddress.IPv4Address):
        addr = ipaddress.IPv6Address("::ffff:" + str(addr))
    return addr.packed.hex()


def _bounded_lines(f: Any) -> Any:
    """Lines of a binary stream, refusing an over-long line or too many bytes in all."""
    total = 0
    while line := f.readline(MAX_LINE_BYTES + 1):
        if len(line) > MAX_LINE_BYTES:
            raise ValueError(t("err.ipgeo.line_longer_than_any_real"))
        total += len(line)
        if total > MAX_TABLE_BYTES:
            raise ValueError(t("err.ipgeo.table_unpacks_more_than_real"))
        yield line


def _rows(lines: Any) -> Any:
    bad = 0
    for raw in lines:
        line = raw.decode("utf-8", "replace") if isinstance(raw, bytes) else raw
        parts = line.rstrip("\n").split("\t")
        start = end = None
        asn = -1
        if len(parts) >= 5:
            start, end = key(parts[0]), key(parts[1])
            with contextlib.suppress(ValueError):
                asn = int(parts[2])
        if start is None or end is None or asn < 0:
            bad += 1
            if bad > MAX_BAD_LINES:
                raise ValueError(t("err.ipgeo.too_many_lines_not_table"))
            continue
        if asn == 0:
            continue  # AS 0: not routed, nothing to name
        cc = parts[3].strip().upper()
        # The table writes "None" or "Unknown" where no country is registered.
        cc = cc if len(cc) == 2 and cc.isalpha() else ""
        yield start, end, asn, cc, parts[4].strip()[:64]


def build(lines: Any, target: Path | None = None) -> int:
    """Write the table from TSV lines to a temp file, then move it into place.

    Returns the number of ranges. Raises ValueError on a file that is too small
    to be the real table, leaving the existing one untouched.
    """
    target = target or db_path()
    tmp = target.with_suffix(".sqlite.tmp")
    with contextlib.suppress(FileNotFoundError):
        tmp.unlink()
    conn = sqlite3.connect(str(tmp))
    try:
        conn.execute(
            "CREATE TABLE ranges (start TEXT PRIMARY KEY, end TEXT NOT NULL, asn INTEGER, cc TEXT, name TEXT) WITHOUT ROWID"
        )
        conn.execute("CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT)")
        n = 0
        batch = []
        for row in _rows(lines):
            if n + len(batch) >= MAX_ROWS:
                raise ValueError(t("err.ipgeo.table_has_more_ranges_than"))
            batch.append(row)
            if len(batch) >= 5000:
                conn.executemany("INSERT OR REPLACE INTO ranges VALUES (?, ?, ?, ?, ?)", batch)
                n += len(batch)
                batch = []
        if batch:
            conn.executemany("INSERT OR REPLACE INTO ranges VALUES (?, ?, ?, ?, ?)", batch)
            n += len(batch)
        if n < MIN_ROWS:
            raise ValueError(t("err.ipgeo.table_too_small_real_one"))
        conn.execute("INSERT INTO meta VALUES ('rows', ?), ('built_at', ?)", (str(n), datetime.now(UTC).isoformat()))
        conn.commit()
    except BaseException:
        conn.close()
        with contextlib.suppress(FileNotFoundError):
            tmp.unlink()
        raise
    conn.close()
    os.replace(tmp, target)
    return n


def download() -> int:
    """Fetch and build the table. Blocking: call it in a thread. One at a time."""
    url = source_url()
    if not url:
        raise RuntimeError("disabled")
    if not _lock.acquire(blocking=False):
        raise DownloadBusy(t("err.ipgeo.download_already_running"))
    try:
        return _download(url)
    finally:
        _lock.release()


def _https_only(request: httpx.Request) -> None:
    """httpx request hook: refuse to send anything that is not https, each redirect hop included."""
    if request.url.scheme != "https":
        raise ValueError(t("err.ipgeo.download_redirected_off_https"))


@contextlib.contextmanager
def _open_stream(url: str) -> Iterator[httpx.Response]:
    """GET ``url`` as a stream. From an https URL, a redirect to plain http is refused before it is sent."""
    hooks = {"request": [_https_only]} if url.lower().startswith("https://") else {}
    with (
        httpx.Client(timeout=DOWNLOAD_TIMEOUT, follow_redirects=True, event_hooks=hooks) as client,
        client.stream("GET", url) as resp,
    ):
        yield resp


def _download(url: str) -> int:
    target = db_path()
    target.parent.mkdir(parents=True, exist_ok=True)
    gz = target.with_suffix(".tsv.gz.tmp")
    try:
        with _open_stream(url) as resp:
            resp.raise_for_status()
            # Redirects are followed, but never from https down to plain http.
            final = str(getattr(resp.url, "scheme", "")).lower()
            if url.lower().startswith("https://") and final != "https":
                raise ValueError(t("err.ipgeo.download_redirected_off_https"))
            size = 0
            with gz.open("wb") as f:
                for chunk in resp.iter_bytes():
                    size += len(chunk)
                    if size > MAX_DOWNLOAD_BYTES:
                        raise ValueError(t("err.ipgeo.download_larger_than_real_table"))
                    f.write(chunk)
        with gzip.open(gz, "rb") as f:
            return build(_bounded_lines(f))
    finally:
        with contextlib.suppress(FileNotFoundError):
            gz.unlink()


def status() -> dict[str, Any]:
    """Whether the table is present, how old it is and how many ranges it holds."""
    path = db_path()
    out: dict[str, Any] = {"present": False, "age_seconds": None, "rows": None, "download_enabled": bool(source_url())}
    if not path.is_file():
        return out
    try:
        conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
        try:
            rows = conn.execute("SELECT v FROM meta WHERE k = 'rows'").fetchone()
        finally:
            conn.close()
    except sqlite3.Error:
        return out
    out.update(present=True, age_seconds=int(time.time() - path.stat().st_mtime), rows=int(rows[0]) if rows else None)
    return out


def needs_refresh() -> bool:
    if not source_url():
        return False
    path = db_path()
    return not path.is_file() or time.time() - path.stat().st_mtime > MAX_AGE_SECONDS


def lookup(ips: list[str]) -> dict[str, tuple[str, str]]:
    """{ip: (network label, country)} for the addresses the table knows.

    A missing or unreadable table gives an empty dict, which the page shows as
    "network tables not downloaded", never as a wrong answer.
    """
    path = db_path()
    found: dict[str, tuple[str, str]] = {}
    if not ips or not path.is_file():
        return found
    try:
        conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    except sqlite3.Error:
        return found
    try:
        for ip in set(ips):
            k = key(ip)
            if k is None:
                continue
            row = conn.execute(
                "SELECT end, asn, cc, name FROM ranges WHERE start <= ? ORDER BY start DESC LIMIT 1", (k,)
            ).fetchone()
            if row and k <= row[0]:
                found[ip] = (f"AS{row[1]} {row[3]}".strip()[:80], row[2] or "")
    except sqlite3.Error:
        return {}
    finally:
        conn.close()
    return found


def networks(ips: list[str]) -> dict[str, tuple[int, str, str]]:
    """{ip: (asn, AS name, country)} for the addresses the table knows; {} without a table."""
    path = db_path()
    found: dict[str, tuple[int, str, str]] = {}
    if not ips or not path.is_file():
        return found
    try:
        conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    except sqlite3.Error:
        return found
    try:
        for ip in set(ips):
            k = key(ip)
            if k is None:
                continue
            row = conn.execute(
                "SELECT end, asn, cc, name FROM ranges WHERE start <= ? ORDER BY start DESC LIMIT 1", (k,)
            ).fetchone()
            if row and k <= row[0]:
                found[ip] = (int(row[1]), str(row[3] or "")[:64], row[2] or "")
    except sqlite3.Error:
        return {}
    finally:
        conn.close()
    return found


# ---------------------------------------------------------------------------
# HTTPS-only IP quality / residential classification (with TTL cache + fallback)
# ---------------------------------------------------------------------------

#: Off unless the owner sets a URL. Since September 2026 ipapi.is answers a
#: request without a key with ownership data only (no datacenter, VPN, proxy or
#: Tor flag), allows 30 of them a day and then blocks the caller for 24 h, so
#: the old keyless default could only ever give "unknown".
DEFAULT_REPUTATION_URL = ""
REPUTATION_TIMEOUT = 3.0
REPUTATION_CACHE_TTL = 6 * 3600
REPUTATION_ERROR_TTL = 300

_reputation_lock = threading.Lock()
_reputation_cache: dict[str, tuple[float, dict[str, Any]]] = {}
#: Addresses a background lookup is running for, so a burst of heartbeats
#: reporting the same exit starts one request, not one each.
_reputation_inflight: set[str] = set()
#: After an HTTP 429 the service is left alone until then (time.monotonic()).
_reputation_paused_until = 0.0
#: Bounds for a Retry-After header, so a bad value cannot stop lookups for good.
MIN_PAUSE_SECONDS = 60
MAX_PAUSE_SECONDS = 86400


def reputation_url() -> str:
    """HTTPS URL template for IP quality lookups; empty disables remote lookups."""
    return os.getenv("CASHPILOT_IP_REPUTATION_URL", DEFAULT_REPUTATION_URL).strip()


def _validate_https_url(url: str) -> str:
    """Ensure an IP reputation endpoint uses HTTPS strictly (never plain HTTP)."""
    parsed = urlsplit(url)
    if parsed.scheme.lower() != "https" or not parsed.hostname:
        raise ValueError(f"IP reputation URL must use https:// with a valid host, got {url!r}")
    return url


def _unknown_quality(source: str = "fallback") -> dict[str, Any]:
    return {
        "ip_type": "unknown",
        "quality": "caution",
        "is_residential": None,
        "is_hosting": False,
        "is_proxy": False,
        "source": source,
        "checked": False,
    }


def _is_public_ip(ip: str) -> bool:
    try:
        addr = ipaddress.ip_address(ip)
    except ValueError:
        return False
    return bool(addr.is_global and not addr.is_multicast)


def _parse_reputation_payload(payload: dict[str, Any]) -> dict[str, Any]:
    """Normalise an HTTPS IP intelligence JSON response into a stable shape."""
    is_proxy = bool(payload.get("is_proxy") or payload.get("is_vpn") or payload.get("is_tor"))
    asn_info = payload.get("asn") if isinstance(payload.get("asn"), dict) else {}
    company_info = payload.get("company") if isinstance(payload.get("company"), dict) else {}
    org_types = {
        str(asn_info.get("type") or "").strip().lower(),
        str(company_info.get("type") or "").strip().lower(),
    } - {""}
    is_hosting = bool(
        payload.get("is_datacenter") or payload.get("is_hosting") or bool(org_types & {"hosting", "datacenter"})
    )
    is_mobile = bool(payload.get("is_mobile"))

    if is_proxy:
        ip_type = "proxy"
        quality = "poor"
        is_residential: bool | None = False
    elif is_hosting:
        ip_type = "hosting"
        quality = "poor"
        is_residential = False
    elif is_mobile:
        ip_type = "mobile"
        quality = "good"
        is_residential = True
    elif bool(org_types & {"isp", "residential"}) or (
        payload.get("is_datacenter") is False and payload.get("is_proxy") is False and payload.get("is_vpn") is False
    ):
        ip_type = "residential"
        quality = "good"
        is_residential = True
    else:
        ip_type = "unknown"
        quality = "caution"
        is_residential = None

    return {
        "ip_type": ip_type,
        "quality": quality,
        "is_residential": is_residential,
        "is_hosting": is_hosting,
        "is_proxy": is_proxy,
        "source": "https",
        "checked": True,
    }


def clear_reputation_cache() -> None:
    """Clear the in-memory IP quality cache (used in tests)."""
    with _reputation_lock:
        _reputation_cache.clear()
        _reputation_inflight.clear()
    global _reputation_paused_until
    _reputation_paused_until = 0.0


def _paused() -> bool:
    return time.monotonic() < _reputation_paused_until


def _pause_after_429(resp: Any) -> float:
    """Seconds to leave the service alone after a 429: its Retry-After, else until the next UTC day.

    Free tiers count per UTC day, and some block a caller that keeps asking
    after the limit, so retrying every few minutes is the worst thing to do.
    """
    raw = ""
    with contextlib.suppress(Exception):
        raw = str(resp.headers.get("Retry-After") or "").strip()
    if raw.isdigit():
        return float(min(max(int(raw), MIN_PAUSE_SECONDS), MAX_PAUSE_SECONDS))
    if raw:
        with contextlib.suppress(Exception):
            dt = parsedate_to_datetime(raw)
            if dt is not None:
                if dt.tzinfo is None:
                    dt = dt.replace(tzinfo=UTC)
                delta = dt.timestamp() - time.time()
                return float(min(max(delta, MIN_PAUSE_SECONDS), MAX_PAUSE_SECONDS))
    now = datetime.now(UTC)
    midnight = datetime(now.year, now.month, now.day, tzinfo=UTC).timestamp() + 86400
    return float(min(max(midnight - now.timestamp(), MIN_PAUSE_SECONDS), MAX_PAUSE_SECONDS))


def claim_lookup(ip: str | None) -> str | None:
    """The address to look up now, or None when there is nothing to do.

    Nothing to do: lookups are off, the address is not public, a verdict (or a
    recent failure) is cached, or a lookup for it is already running. A claimed
    address must be passed to ``classify_ip_in_thread``, which releases it.
    """
    text = str(ip or "").strip()
    if not text or not reputation_url() or _paused() or not _is_public_ip(text):
        return None
    now = time.monotonic()
    with _reputation_lock:
        entry = _reputation_cache.get(text)
        if (entry and entry[0] > now) or text in _reputation_inflight:
            return None
        _reputation_inflight.add(text)
    return text


async def classify_ip_in_thread(ip: str, *, require_online: bool = False) -> dict[str, Any]:
    """Run ``classify_ip`` for a claimed address off the event loop, then release it.

    The in-flight claim stays held until the worker thread finishes (even if the
    async waiter is cancelled), or is released immediately if the job never starts.
    When ``require_online`` is True, revalidates the saved IP-check mode before
    sending so a stale read cannot trigger a custom lookup after Off is saved.
    """
    if require_online:
        from app import ip_quality

        config = await ip_quality.read_config()
        if ip_quality.mode(config) != "online":
            with _reputation_lock:
                _reputation_inflight.discard(ip)
            return _unknown_quality("fallback")

    def _run() -> dict[str, Any]:
        try:
            if require_online:
                from app import ip_quality

                if ip_quality.online() is not True:
                    return _unknown_quality("fallback")
            return classify_ip(ip)
        finally:
            with _reputation_lock:
                _reputation_inflight.discard(ip)

    loop = asyncio.get_running_loop()
    try:
        fut = loop.run_in_executor(None, _run)
    except BaseException:
        with _reputation_lock:
            _reputation_inflight.discard(ip)
        raise
    try:
        return await fut
    except asyncio.CancelledError:
        if fut.cancel():
            with _reputation_lock:
                _reputation_inflight.discard(ip)
        raise


def cached_ip_quality(ip: str | None) -> dict[str, Any] | None:
    """Return a fresh cached IP quality verdict without hitting the network."""
    text = str(ip or "").strip()
    if not text:
        return None
    now = time.monotonic()
    with _reputation_lock:
        entry = _reputation_cache.get(text)
        if entry and entry[0] > now:
            return dict(entry[1])
    return None


def classify_ip(
    ip: str | None,
    *,
    force: bool = False,
    url_template: str | None = None,
) -> dict[str, Any]:
    """Classify a public egress IP as residential, hosting, proxy, mobile, or unknown.

    Strictly enforces HTTPS and follows no redirect.
    Caches successful responses and falls back gracefully on timeout, rate-limit
    (HTTP 429), non-HTTPS URLs, or network errors.
    """
    text = str(ip or "").strip()
    if not text or not _is_public_ip(text):
        return _unknown_quality("fallback")

    if not force:
        cached = cached_ip_quality(text)
        if cached is not None:
            return cached

    template = reputation_url() if url_template is None else url_template.strip()
    if not template or _paused():
        return _unknown_quality("fallback")

    try:
        url = _validate_https_url(template.format(ip=text))
    except (KeyError, ValueError) as exc:
        logger.warning("Refusing IP reputation lookup for %s: %s", text, exc)
        return _unknown_quality("fallback")

    try:
        # No redirect is followed: the address goes only to the URL's own host,
        # and a 3xx is a failed lookup.
        resp = httpx.get(url, timeout=REPUTATION_TIMEOUT, follow_redirects=False)
        if resp.status_code == 429:
            pause = _pause_after_429(resp)
            global _reputation_paused_until
            with _reputation_lock:
                _reputation_paused_until = max(_reputation_paused_until, time.monotonic() + pause)
            logger.warning("IP reputation service rate-limited this UI; no lookups for %d min", pause // 60)
            return _unknown_quality("fallback")
        final_scheme = str(getattr(resp.url, "scheme", "")).lower()
        if final_scheme != "https":
            raise ValueError(f"IP reputation lookup redirected off HTTPS to {final_scheme!r}")
        resp.raise_for_status()
        payload = resp.json()
        if not isinstance(payload, dict):
            raise ValueError("IP reputation payload must be a JSON object")
        result = _parse_reputation_payload(payload)
        ttl = REPUTATION_CACHE_TTL
    except (httpx.HTTPError, ValueError) as exc:
        logger.debug("IP reputation lookup failed for %s: %s", text, exc)
        result = _unknown_quality("fallback")
        ttl = REPUTATION_ERROR_TTL

    with _reputation_lock:
        _reputation_cache[text] = (time.monotonic() + ttl, dict(result))
    return result

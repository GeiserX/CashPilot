"""How good each egress address is for earning: one score per address (docs/ip-quality.md).

Providers pay by the address they see. A home or mobile line earns; a
datacenter, VPN, proxy or Tor address earns little or is refused. This module
gives every egress the UI knows (a box's own line, a proxy's exit) one verdict:
``good``, ``fair``, ``poor`` or ``unknown``, a 0-100 score, and the reasons.

Three modes, set by the owner (config ``ip_checks``, env ``CASHPILOT_IP_CHECKS``):

- ``off``: nothing is scored, nothing is downloaded, nothing is sent.
- ``local`` (default): lists the UI downloads in bulk (datacenter and VPN ranges,
  Tor exits, Spamhaus DROP, IPsum) plus the ASN table. No egress address leaves
  the UI: a download names only the UI's own address to the list host.
- ``online``: local, plus per-address lookups to the remote services that can be
  used (proxycheck.io works without a key; ipapi.is and AbuseIPDB need the
  owner's key). Each one receives the address, and only the address.

``CASHPILOT_IP_REPUTATION_URL`` (an operator's own ipapi-compatible service) is
one more online source: it is used only when it is set and the mode is
``online``.

Nothing here runs on the event loop or waits on the network in a request: the
API reads the cache and the list files, and a bounded queue looks addresses up
in the background, one at a time, within each service's free daily quota.
"""

from __future__ import annotations

import asyncio
import contextlib
import ipaddress
import json
import logging
import os
import re
import sqlite3
import threading
import time
from collections import OrderedDict
from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass
from datetime import UTC, datetime
from email.utils import parsedate_to_datetime
from pathlib import Path
from typing import Any
from urllib.parse import quote, urlsplit

import httpx

from app import database, egress, ipgeo

logger = logging.getLogger(__name__)

MODES = ("off", "local", "online")
DEFAULT_MODE = "local"
CONFIG_KEY = "ip_checks"
#: Config keys of the owner's own API keys. They end in ``api_key``, so the
#: config table encrypts them and the masked read never returns them.
KEY_CONFIG = {
    "proxycheck": "ip_checks_proxycheck_api_key",
    "ipapi_is": "ip_checks_ipapi_api_key",
    "abuseipdb": "ip_checks_abuseipdb_api_key",
}

VERDICTS = ("good", "fair", "poor", "unknown")
TYPES = ("residential", "mobile", "business", "hosting", "unknown")

# ---------------------------------------------------------------------------
# Mode
# ---------------------------------------------------------------------------


def mode(config: dict[str, Any] | None) -> str:
    """The owner's choice; the env wins when it names a valid mode."""
    env = os.getenv("CASHPILOT_IP_CHECKS", "").strip().lower()
    if env in MODES:
        return env
    value = str((config or {}).get(CONFIG_KEY) or "").strip().lower()
    return value if value in MODES else DEFAULT_MODE


def clean_mode(value: Any) -> str:
    """A mode typed into Settings, or ValueError."""
    text = str(value or "").strip().lower()
    if text not in MODES:
        raise ValueError(text)
    return text


# ---------------------------------------------------------------------------
# Downloaded lists (no address leaves the UI)
# ---------------------------------------------------------------------------

#: Caps: a list host that goes bad, or a gzip bomb, cannot fill /data.
MAX_LIST_BYTES = 16 * 1024 * 1024
MAX_LIST_LINE = 2048
MAX_LIST_ROWS = 2_000_000
MAX_BAD_LINES = 1000
LIST_TIMEOUT = 60
#: Read a download this many bytes at a time, so the size cap trips early.
LIST_CHUNK = 64 * 1024
#: A list entry broader than this is refused: no real list names a /7 or a /15,
#: and one bad line must not mark half the internet as a datacenter.
MIN_PREFIX = {4: 8, 6: 16}
MAX_ASN = 4_294_967_295

_X4B = "https://raw.githubusercontent.com/X4BNet/lists_vpn/main"


@dataclass(frozen=True)
class ListSpec:
    id: str
    urls: tuple[str, ...]
    kind: str  # "nets" or "asns"
    parse: Callable[[str], Iterator[str | int]]
    max_age: int
    min_rows: int
    #: The local source id the list reports under (several files make one source).
    source: str


def _plain_lines(text: str) -> Iterator[str]:
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        if line:
            yield line


def _parse_nets(text: str) -> Iterator[str]:
    yield from _plain_lines(text)


def _parse_asns(text: str) -> Iterator[int]:
    """``AS64500 # comment`` lines, as X4BNet writes them."""
    for line in _plain_lines(text):
        token = line.split()[0].upper().removeprefix("AS")
        if token.isdigit():
            yield int(token)
        else:
            raise ValueError("not an ASN")


def _parse_drop_nets(text: str) -> Iterator[str]:
    """Spamhaus DROP JSON lines: ``{"cidr": ..., "sblid": ...}``; the last line is metadata."""
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            row = json.loads(line)
        except ValueError:
            yield line  # counted as a bad line by _collapse
            continue
        if isinstance(row, dict) and row.get("cidr"):
            yield str(row["cidr"])


def _parse_drop_asns(text: str) -> Iterator[int]:
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        row = json.loads(line)
        if isinstance(row, dict) and "asn" in row:
            yield row["asn"]  # build_list refuses anything but an ASN in range


DAY = 86400
LISTS: dict[str, ListSpec] = {
    spec.id: spec
    for spec in (
        ListSpec(
            "dc",
            (f"{_X4B}/output/datacenter/ipv4.txt", f"{_X4B}/output/datacenter/ipv6.txt"),
            "nets",
            _parse_nets,
            DAY,
            1000,
            "dc_list",
        ),
        ListSpec("dc_asn", (f"{_X4B}/input/datacenter/ASN.txt",), "asns", _parse_asns, DAY, 100, "dc_list"),
        ListSpec(
            "vpn",
            (f"{_X4B}/output/vpn/ipv4.txt", f"{_X4B}/output/vpn/ipv6.txt"),
            "nets",
            _parse_nets,
            DAY,
            100,
            "dc_list",
        ),
        ListSpec("vpn_asn", (f"{_X4B}/input/vpn/ASN.txt",), "asns", _parse_asns, DAY, 5, "dc_list"),
        ListSpec(
            "tor", ("https://check.torproject.org/torbulkexitlist",), "nets", _parse_nets, 6 * 3600, 100, "tor_list"
        ),
        ListSpec(
            "drop",
            ("https://www.spamhaus.org/drop/drop_v4.json", "https://www.spamhaus.org/drop/drop_v6.json"),
            "nets",
            _parse_drop_nets,
            DAY,
            100,
            "drop_list",
        ),
        ListSpec(
            "drop_asn",
            ("https://www.spamhaus.org/drop/asndrop.json",),
            "asns",
            _parse_drop_asns,
            DAY,
            50,
            "drop_list",
        ),
        ListSpec(
            "ipsum",
            ("https://raw.githubusercontent.com/stamparm/ipsum/master/levels/3.txt",),
            "nets",
            _parse_nets,
            DAY,
            100,
            "ipsum",
        ),
    )
}

_download_lock = threading.Lock()


def list_path(list_id: str) -> Path:
    return database.DB_DIR / f"ipq-{list_id}.sqlite"


def _collapse(items: Iterable[str]) -> tuple[list[tuple[str, str]], int]:
    """Non-overlapping (start key, end key) ranges, and the count of lines that were not addresses."""
    v4: list[Any] = []
    v6: list[Any] = []
    bad = 0
    for item in items:
        try:
            net = ipaddress.ip_network(item, strict=False)
        except ValueError:
            bad += 1
            if bad > MAX_BAD_LINES:
                raise ValueError("too many lines that are not addresses") from None
            continue
        if net.prefixlen < MIN_PREFIX[net.version]:
            bad += 1
            if bad > MAX_BAD_LINES:
                raise ValueError("too many lines that are not addresses")
            continue
        (v4 if net.version == 4 else v6).append(net)
        if len(v4) + len(v6) > MAX_LIST_ROWS:
            raise ValueError("more rows than any real list")
    out = []
    for group in (v4, v6):
        for net in ipaddress.collapse_addresses(group):
            start, end = ipgeo.key(str(net.network_address)), ipgeo.key(str(net.broadcast_address))
            if start and end:
                out.append((start, end))
    return out, bad


def build_list(spec: ListSpec, texts: list[str], target: Path | None = None) -> int:
    """Write one list from its downloaded texts to a temp file, then move it into place."""
    target = target or list_path(spec.id)
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp = target.with_suffix(".sqlite.tmp")
    journal = tmp.with_name(tmp.name + "-journal")
    for stale in (tmp, journal):
        with contextlib.suppress(FileNotFoundError):
            stale.unlink()
    rows: list[Any]
    if spec.kind == "nets":
        rows, _bad = _collapse(item for text in texts for item in spec.parse(text))
    else:
        asns: set[int] = set()
        bad = 0
        for text in texts:
            for line in text.splitlines():
                try:
                    got = list(spec.parse(line))
                except (ValueError, json.JSONDecodeError):
                    got = [None]
                for asn in got:
                    if isinstance(asn, bool) or not isinstance(asn, int) or not 1 <= asn <= MAX_ASN:
                        bad += 1
                        if bad > MAX_BAD_LINES:
                            raise ValueError("too many lines that are not ASNs")
                        continue
                    asns.add(asn)
                    if len(asns) > MAX_LIST_ROWS:
                        raise ValueError("more rows than any real list")
        rows = sorted(asns)
    if len(rows) < spec.min_rows:
        raise ValueError(f"{spec.id}: {len(rows)} rows, fewer than any real list")
    conn = sqlite3.connect(str(tmp))
    try:
        if spec.kind == "nets":
            conn.execute("CREATE TABLE nets (start TEXT PRIMARY KEY, end TEXT NOT NULL) WITHOUT ROWID")
            conn.executemany("INSERT OR REPLACE INTO nets VALUES (?, ?)", rows)
        else:
            conn.execute("CREATE TABLE asns (asn INTEGER PRIMARY KEY)")
            conn.executemany("INSERT OR IGNORE INTO asns VALUES (?)", [(a,) for a in rows])
        conn.execute("CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT)")
        conn.execute(
            "INSERT INTO meta VALUES ('rows', ?), ('built_at', ?)", (str(len(rows)), datetime.now(UTC).isoformat())
        )
        conn.commit()
    except BaseException:
        conn.close()
        for stale in (tmp, journal):
            with contextlib.suppress(FileNotFoundError):
                stale.unlink()
        raise
    conn.close()
    os.replace(tmp, target)
    return len(rows)


def _https_only(request: httpx.Request) -> None:
    """httpx request hook: refuse to send anything that is not https, each redirect hop included."""
    if request.url.scheme != "https":
        raise ValueError("refused a request off https")


def _fetch_text(url: str) -> str:
    """One list file over https, size- and line-capped. Blocking."""
    if urlsplit(url).scheme.lower() != "https":
        raise ValueError("list URL must use https")
    chunks: list[bytes] = []
    size = 0
    with (
        httpx.Client(timeout=LIST_TIMEOUT, follow_redirects=True, event_hooks={"request": [_https_only]}) as client,
        client.stream("GET", url) as resp,
    ):
        resp.raise_for_status()
        if str(getattr(resp.url, "scheme", "")).lower() != "https":
            raise ValueError("list download redirected off https")
        for chunk in resp.iter_bytes(chunk_size=LIST_CHUNK):
            size += len(chunk)
            if size > MAX_LIST_BYTES:
                raise ValueError("list larger than any real one")
            chunks.append(chunk)
    text = b"".join(chunks).decode("utf-8", "replace")
    if any(len(line) > MAX_LIST_LINE for line in text.splitlines()):
        raise ValueError("list line longer than any real one")
    return text


def lists_due(now: float | None = None) -> list[str]:
    """Ids of the lists that are missing or older than their refresh period."""
    now = time.time() if now is None else now
    due = []
    for spec in LISTS.values():
        path = list_path(spec.id)
        if not path.is_file() or now - path.stat().st_mtime > spec.max_age:
            due.append(spec.id)
    return due


def refresh_lists(ids: Iterable[str] | None = None) -> dict[str, int | str]:
    """Download and rebuild the given (or due) lists. Blocking; one run at a time.

    Returns {list id: rows, or the error name}. A failed list keeps its old file.
    """
    if not _download_lock.acquire(blocking=False):
        return {}
    try:
        out: dict[str, int | str] = {}
        for list_id in list(ids) if ids is not None else lists_due():
            spec = LISTS.get(list_id)
            if spec is None:
                continue
            try:
                out[list_id] = build_list(spec, [_fetch_text(u) for u in spec.urls])
            except Exception as exc:  # noqa: BLE001
                logger.warning("IP checks: list %s not refreshed (%s)", list_id, type(exc).__name__)
                out[list_id] = type(exc).__name__
        return out
    finally:
        _download_lock.release()


def lists_status() -> list[dict[str, Any]]:
    """For Settings: each list's source, rows and age."""
    out = []
    now = time.time()
    for spec in LISTS.values():
        path = list_path(spec.id)
        row: dict[str, Any] = {
            "id": spec.id,
            "source": spec.source,
            "present": False,
            "rows": None,
            "age_seconds": None,
        }
        if path.is_file():
            try:
                conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
                try:
                    got = conn.execute("SELECT v FROM meta WHERE k = 'rows'").fetchone()
                finally:
                    conn.close()
                row.update(present=True, rows=int(got[0]) if got else None, age_seconds=int(now - path.stat().st_mtime))
            except (sqlite3.Error, ValueError):
                pass
        out.append(row)
    return out


def _in_list(conn: sqlite3.Connection, kind: str, ip_key: str | None, asn: int | None) -> bool:
    if kind == "nets":
        if ip_key is None:
            return False
        row = conn.execute("SELECT end FROM nets WHERE start <= ? ORDER BY start DESC LIMIT 1", (ip_key,)).fetchone()
        return bool(row and ip_key <= row[0])
    if asn is None:
        return False
    return conn.execute("SELECT 1 FROM asns WHERE asn = ?", (asn,)).fetchone() is not None


def local_signals(ips: list[str]) -> dict[str, dict[str, Any]]:
    """What the downloaded lists and the ASN table say about each address. Blocking, no network.

    ``{ip: {"asn": (n, name, cc) | None, "in": {list id: bool | None}}}``; None
    means that list is not downloaded, which is "not checked", never "clean".
    """
    nets = ipgeo.networks(ips)
    out: dict[str, dict[str, Any]] = {ip: {"asn": nets.get(ip), "in": {}} for ip in ips}
    for spec in LISTS.values():
        path = list_path(spec.id)
        conn = None
        if path.is_file():
            with contextlib.suppress(sqlite3.Error):
                conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
        try:
            for ip in ips:
                if conn is None:
                    out[ip]["in"][spec.id] = None
                    continue
                asn = out[ip]["asn"][0] if out[ip]["asn"] else None
                try:
                    out[ip]["in"][spec.id] = _in_list(conn, spec.kind, ipgeo.key(ip), asn)
                except sqlite3.Error:
                    out[ip]["in"][spec.id] = None
        finally:
            if conn is not None:
                conn.close()
    return out


#: AS-name words that usually mean a hosting network. A last guess only: it
#: makes the verdict "fair", never "poor", since a word can mislead.
_HOSTING_WORDS = re.compile(
    r"\b(HOSTING|HOSTER|CLOUD|DATA ?CENT(?:ER|RE)|DATACENTER|SERVERS?|VPS|COLO(?:CATION)?|DEDICATED|COMPUTE)\b"
)


def shared_hint(hints: Iterable[str | None]) -> str | None:
    """One hint for an address several boxes report: theirs when they agree, else None.

    A box with no hint does not disagree. Two boxes on one address that say
    different things cannot both be right, so neither is believed.
    """
    seen = {h for h in hints if h in {egress.RESIDENTIAL, egress.HOSTING}}
    return seen.pop() if len(seen) == 1 else None


def hosting_guess(as_name: str) -> bool:
    return bool(_HOSTING_WORDS.search(as_name.upper().replace("-", " ").replace("_", " ")))


# ---------------------------------------------------------------------------
# Remote sources (only in "online" mode, or the operator's own URL)
# ---------------------------------------------------------------------------

REMOTE_TIMEOUT = 5.0
#: An answer is kept this long.
REMOTE_TTL = DAY
#: First retry after a failure, doubling up to the cap.
FAIL_BACKOFF = 300
FAIL_BACKOFF_MAX = 6 * 3600
#: At most one request per source in this many seconds.
MIN_INTERVAL = 10.0
QUEUE_MAX = 256
MIN_PAUSE = 60
MAX_PAUSE = DAY


class RateLimited(Exception):
    """The service said 429 or that its quota is spent."""

    def __init__(self, pause: float) -> None:
        super().__init__(f"rate-limited for {pause:.0f}s")
        self.pause = pause


def _norm(**kw: Any) -> dict[str, Any]:
    base = {
        "type": None,
        "hosting": None,
        "vpn": None,
        "proxy": None,
        "tor": None,
        "abuser": None,
        "abuse_score": None,
        "risk": None,
    }
    base.update(kw)
    return base


def _bool(value: Any) -> bool | None:
    return value if isinstance(value, bool) else None


def _percent(value: Any) -> int | None:
    """An int 0-100, never a bool (JSON true is an int to Python)."""
    if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= 100:
        return None
    return value


def _quota_words(*values: Any) -> bool:
    text = " ".join(str(v or "") for v in values).lower()
    return any(w in text for w in ("limit", "quota", "exceeded", "too many"))


def _has_verdict(data: dict[str, Any]) -> bool:
    """Whether a parsed answer says anything; an empty one is a failed answer, not a clean one."""
    return any(v is not None for v in data.values())


_PROXYCHECK_TYPES = {
    "residential": "residential",
    "wireless": "mobile",
    "business": "business",
    "education": "business",
    "government": "business",
    "military": "business",
    "hosting": "hosting",
}


def _parse_proxycheck(ip: str, payload: dict[str, Any]) -> dict[str, Any]:
    status = str(payload.get("status") or "").lower()
    if status in {"denied", "error"}:
        if _quota_words(payload.get("message")):
            raise RateLimited(_until_utc_midnight())
        raise ValueError(f"proxycheck: {status}")
    entry = payload.get(ip)
    if not isinstance(entry, dict):
        raise ValueError("proxycheck: no entry for the address")
    net = entry.get("network") if isinstance(entry.get("network"), dict) else {}
    det = entry.get("detections") if isinstance(entry.get("detections"), dict) else {}
    out = _norm(
        type=_PROXYCHECK_TYPES.get(str(net.get("type") or "").strip().lower()),
        hosting=_bool(det.get("hosting")),
        vpn=_bool(det.get("vpn")),
        proxy=_bool(det.get("proxy")),
        tor=_bool(det.get("tor")),
        abuser=_bool(det.get("compromised")),
        risk=_percent(det.get("risk")),
    )
    if not _has_verdict(out):
        raise ValueError("proxycheck: an empty answer")
    return out


_IPAPI_TYPES = {
    "isp": "residential",
    "hosting": "hosting",
    "business": "business",
    "education": "business",
    "government": "business",
}
_IPAPI_FLAGS = ("is_datacenter", "is_vpn", "is_proxy", "is_tor", "is_abuser", "is_mobile")


def _parse_ipapi(payload: dict[str, Any]) -> dict[str, Any]:
    error = payload.get("error") or payload.get("errors")
    if error:
        if _quota_words(error, payload.get("message")):
            raise RateLimited(_until_utc_midnight())
        raise ValueError("ipapi.is: error")
    asn = payload.get("asn") if isinstance(payload.get("asn"), dict) else {}
    company = payload.get("company") if isinstance(payload.get("company"), dict) else {}
    kind = str(asn.get("type") or company.get("type") or "").strip().lower()
    out = _norm(
        type=_IPAPI_TYPES.get(kind),
        hosting=_bool(payload.get("is_datacenter")),
        vpn=_bool(payload.get("is_vpn")),
        proxy=_bool(payload.get("is_proxy")),
        tor=_bool(payload.get("is_tor")),
        abuser=_bool(payload.get("is_abuser")),
    )
    if payload.get("is_mobile") is True:
        out["type"] = "mobile"
    if not any(isinstance(payload.get(k), bool) for k in _IPAPI_FLAGS):
        # A keyless or partial answer: owner data only, no verdict.
        raise ValueError("ipapi.is: no flags in the answer")
    return out


def _parse_abuseipdb(payload: dict[str, Any]) -> dict[str, Any]:
    errors = payload.get("errors")
    if errors:
        rows = errors if isinstance(errors, list) else [errors]
        if any(isinstance(e, dict) and (e.get("status") == 429 or _quota_words(e.get("detail"))) for e in rows):
            raise RateLimited(_until_utc_midnight())
        raise ValueError("abuseipdb: error")
    data = payload.get("data")
    if not isinstance(data, dict):
        raise ValueError("abuseipdb: no data")
    score = _percent(data.get("abuseConfidenceScore"))
    if score is None:
        raise ValueError("abuseipdb: no score in the answer")
    usage = str(data.get("usageType") or "").lower()
    kind = None
    if "hosting" in usage or "data center" in usage or "content delivery" in usage:
        kind = "hosting"
    elif "mobile" in usage:
        kind = "mobile"
    elif "fixed line" in usage or "isp" in usage:
        kind = "residential"
    elif any(w in usage for w in ("business", "commercial", "university", "school", "government", "military")):
        kind = "business"
    return _norm(
        type=kind,
        hosting=True if kind == "hosting" else None,
        tor=_bool(data.get("isTor")),
        abuse_score=score,
    )


@dataclass(frozen=True)
class Source:
    id: str
    host: str
    #: Daily cap without a key and with one: 80% of the free quota, so a restart
    #: that loses count can never reach the limit. 0 = unusable.
    cap_keyless: int
    cap_keyed: int
    fetch: Callable[[httpx.Client, str, str], dict[str, Any]]


def _known_hosts_only(request: httpx.Request) -> None:
    """httpx request hook: a lookup (and the owner's key with it) goes only to the service's own host, over https."""
    _https_only(request)
    if request.url.host not in {s.host for s in SOURCES.values()}:
        raise ValueError("refused a request to another host")


def _check_response(resp: httpx.Response) -> dict[str, Any]:
    if resp.status_code == 429:
        raise RateLimited(_retry_after(resp))
    if str(getattr(resp.url, "scheme", "")).lower() != "https":
        raise ValueError("redirected off https")
    resp.raise_for_status()
    payload = resp.json()
    if not isinstance(payload, dict):
        raise ValueError("answer is not a JSON object")
    return payload


def _fetch_proxycheck(client: httpx.Client, ip: str, key: str) -> dict[str, Any]:
    # proxycheck takes the key only as a query parameter.
    params = {"key": key} if key else {}
    resp = client.get(f"https://proxycheck.io/v3/{quote(ip, safe='')}", params=params)
    return _parse_proxycheck(ip, _check_response(resp))


def _fetch_ipapi(client: httpx.Client, ip: str, key: str) -> dict[str, Any]:
    # The key goes in the body, never in the URL, so it stays out of access logs.
    resp = client.post("https://api.ipapi.is", json={"q": ip, "key": key})
    return _parse_ipapi(_check_response(resp))


def _fetch_abuseipdb(client: httpx.Client, ip: str, key: str) -> dict[str, Any]:
    resp = client.get(
        "https://api.abuseipdb.com/api/v2/check",
        params={"ipAddress": ip, "maxAgeInDays": 90},
        headers={"Key": key, "Accept": "application/json"},
    )
    return _parse_abuseipdb(_check_response(resp))


SOURCES: dict[str, Source] = {
    s.id: s
    for s in (
        Source("proxycheck", "proxycheck.io", 80, 800, _fetch_proxycheck),
        Source("ipapi_is", "api.ipapi.is", 0, 800, _fetch_ipapi),
        Source("abuseipdb", "api.abuseipdb.com", 0, 800, _fetch_abuseipdb),
    )
}


#: Every source that receives the address: the three above and the operator's own URL.
REMOTE_IDS = frozenset(SOURCES) | {"custom_url"}


def custom_host() -> str:
    """The host of the operator's own URL (CASHPILOT_IP_REPUTATION_URL), or ""."""
    with contextlib.suppress(ValueError):
        return urlsplit(ipgeo.reputation_url()).hostname or ""
    return ""


def custom_answer(ip: str) -> dict[str, Any] | None:
    """The operator's own URL's cached verdict (app/ipgeo.py), as a source answer; None if not asked yet."""
    got = ipgeo.cached_ip_quality(ip)
    if got is None:
        return None
    kind = got.get("ip_type")
    data = _norm(
        type=kind if kind in {"residential", "mobile", "hosting"} else None,
        hosting=True if got.get("is_hosting") else None,
        proxy=True if got.get("is_proxy") else None,
    )
    return {"ok": bool(got.get("checked")), "at": None, "next_at": float("inf"), "data": data}


def active_sources(config: dict[str, Any] | None) -> list[tuple[Source, str]]:
    """The remote sources this config allows, each with its key ("" when none)."""
    m = mode(config)
    out: list[tuple[Source, str]] = []
    if m == "off":
        return out
    if m == "online":
        for sid in ("proxycheck", "ipapi_is", "abuseipdb"):
            src = SOURCES[sid]
            key = str((config or {}).get(KEY_CONFIG[sid]) or "").strip()
            if (src.cap_keyed if key else src.cap_keyless) > 0:
                out.append((src, key))
    return out


def _retry_after(resp: Any, now: float | None = None) -> float:
    raw = ""
    with contextlib.suppress(Exception):
        raw = str(resp.headers.get("Retry-After") or "").strip()
    if raw.isdigit():
        return float(min(max(int(raw), MIN_PAUSE), MAX_PAUSE))
    if raw:
        with contextlib.suppress(Exception):
            dt = parsedate_to_datetime(raw)
            if dt is not None:
                if dt.tzinfo is None:
                    dt = dt.replace(tzinfo=UTC)
                ref = time.time() if now is None else now
                return float(min(max(dt.timestamp() - ref, MIN_PAUSE), MAX_PAUSE))
    return _until_utc_midnight(now)


def _until_utc_midnight(now: float | None = None) -> float:
    now = time.time() if now is None else now
    day = datetime.fromtimestamp(now, UTC)
    midnight = datetime(day.year, day.month, day.day, tzinfo=UTC).timestamp() + DAY
    return float(min(max(midnight - now, MIN_PAUSE), MAX_PAUSE))


# ---------------------------------------------------------------------------
# Cache of remote answers, and each source's daily budget (own SQLite file)
# ---------------------------------------------------------------------------

#: Rows for addresses nobody reported for this long are deleted.
KEEP_SECONDS = 30 * DAY

_cache_lock = threading.Lock()


def cache_path() -> Path:
    return database.DB_DIR / "ipq-cache.sqlite"


def _cache() -> sqlite3.Connection:
    path = cache_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(str(path), timeout=5)
    conn.execute(
        "CREATE TABLE IF NOT EXISTS answers (ip TEXT NOT NULL, source TEXT NOT NULL, data TEXT, at REAL NOT NULL,"
        " ok INTEGER NOT NULL, fails INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL, PRIMARY KEY (ip, source))"
    )
    conn.execute("CREATE TABLE IF NOT EXISTS seen (ip TEXT PRIMARY KEY, at REAL NOT NULL)")
    conn.execute(
        "CREATE TABLE IF NOT EXISTS budget (source TEXT PRIMARY KEY, day TEXT NOT NULL, used INTEGER NOT NULL,"
        " paused_until REAL NOT NULL DEFAULT 0)"
    )
    return conn


#: {source: (UTC day, requests used that day, paused until)}.
Budget = dict[str, tuple[str, int, float]]


def read_cache(ips: list[str]) -> tuple[dict[str, dict[str, dict[str, Any]]], Budget]:
    """The cached answers for these addresses and every source's budget, in one open. Blocking."""
    out: dict[str, dict[str, dict[str, Any]]] = {ip: {} for ip in ips}
    budget: Budget = {}
    if not cache_path().is_file():
        return out, budget
    with _cache_lock:
        conn = _cache()
        try:
            for ip in ips:
                for source, data, at, ok, fails, next_at in conn.execute(
                    "SELECT source, data, at, ok, fails, next_at FROM answers WHERE ip = ?", (ip,)
                ):
                    try:
                        parsed = json.loads(data) if data else None
                    except ValueError:
                        parsed = None
                    out[ip][source] = {
                        "ok": bool(ok),
                        "at": at,
                        "next_at": next_at,
                        "fails": int(fails or 0),
                        "data": parsed,
                    }
            for source, day, used, paused in conn.execute("SELECT source, day, used, paused_until FROM budget"):
                budget[source] = (day, used, paused)
        finally:
            conn.close()
    return out, budget


def cached_answers(ips: list[str]) -> dict[str, dict[str, dict[str, Any]]]:
    """{ip: {source: {"ok", "at", "next_at", "fails", "data"}}}. Blocking."""
    return read_cache(ips)[0]


def _record(ip: str, source: str, data: dict[str, Any] | None, *, now: float) -> None:
    with _cache_lock:
        conn = _cache()
        try:
            row = conn.execute("SELECT fails FROM answers WHERE ip = ? AND source = ?", (ip, source)).fetchone()
            if data is not None:
                conn.execute(
                    "INSERT OR REPLACE INTO answers VALUES (?, ?, ?, ?, 1, 0, ?)",
                    (ip, source, json.dumps(data), now, now + REMOTE_TTL),
                )
                conn.execute("INSERT OR REPLACE INTO seen VALUES (?, ?)", (ip, now))
            else:
                fails = (row[0] if row else 0) + 1
                wait = min(FAIL_BACKOFF * 2 ** (fails - 1), FAIL_BACKOFF_MAX)
                conn.execute(
                    "INSERT INTO answers VALUES (?, ?, NULL, ?, 0, ?, ?) ON CONFLICT(ip, source) DO UPDATE SET"
                    " fails = excluded.fails, next_at = excluded.next_at",
                    (ip, source, now, fails, now + wait),
                )
            conn.commit()
        finally:
            conn.close()


#: Retention keeps 30 days, so one "seen" write an hour per address is plenty;
#: a page read does not write each time.
SEEN_EVERY = 3600
_seen_marked: dict[str, float] = {}
_seen_lock = threading.Lock()


def mark_seen(ips: Iterable[str], now: float | None = None) -> None:
    """Note that these addresses are in use, so retention keeps their answers. Writes at most hourly per address."""
    now = time.time() if now is None else now
    with _seen_lock:
        rows = []
        for ip in dict.fromkeys(ips):
            last = _seen_marked.get(ip)
            if last is None or not 0 <= now - last < SEEN_EVERY:
                rows.append((ip, now))
    if not rows:
        return
    with _cache_lock:
        conn = _cache()
        try:
            conn.executemany("INSERT OR REPLACE INTO seen VALUES (?, ?)", rows)
            conn.commit()
        finally:
            conn.close()
    with _seen_lock:
        if len(_seen_marked) > 10_000:
            _seen_marked.clear()
        _seen_marked.update(rows)


def purge(now: float | None = None, keep_ips: Iterable[str] | None = None) -> int:
    """Delete answers for addresses not seen for KEEP_SECONDS. Blocking.

    When ``keep_ips`` is supplied, those currently active fleet egresses are
    stamped as seen before purging so answers for reporting egresses are
    retained even if nobody opens a dashboard page for 30 days.
    """
    now = time.time() if now is None else now
    if not cache_path().is_file():
        return 0
    live = [addr for addr in dict.fromkeys(egress.public_ip(ip) for ip in (keep_ips or ())) if addr]
    with _cache_lock:
        conn = _cache()
        try:
            if live:
                conn.executemany("INSERT OR REPLACE INTO seen VALUES (?, ?)", [(ip, now) for ip in live])
            cut = now - KEEP_SECONDS
            gone = [r[0] for r in conn.execute("SELECT ip FROM seen WHERE at < ?", (cut,))]
            # An answer with no "seen" row at all is also dropped once it is old.
            cur = conn.execute(
                "DELETE FROM answers WHERE ip IN (SELECT ip FROM seen WHERE at < ?)"
                " OR (ip NOT IN (SELECT ip FROM seen) AND at < ?)",
                (cut, cut),
            )
            conn.execute("DELETE FROM seen WHERE at < ?", (cut,))
            conn.commit()
            return cur.rowcount if cur.rowcount >= 0 else len(gone)
        finally:
            conn.close()


def _utc_day(now: float) -> str:
    return datetime.fromtimestamp(now, UTC).strftime("%Y-%m-%d")


def _budget_take(source: Source, key: str, now: float) -> bool:
    """Spend one request of the source's daily cap, unless it is paused or spent."""
    cap = source.cap_keyed if key else source.cap_keyless
    if cap <= 0:
        return False
    day = _utc_day(now)
    with _cache_lock:
        conn = _cache()
        try:
            row = conn.execute("SELECT day, used, paused_until FROM budget WHERE source = ?", (source.id,)).fetchone()
            used = row[1] if row and row[0] == day else 0
            paused = row[2] if row else 0.0
            if paused > now or used >= cap:
                return False
            conn.execute(
                "INSERT OR REPLACE INTO budget VALUES (?, ?, ?, ?)", (source.id, day, used + 1, paused if row else 0.0)
            )
            conn.commit()
            return True
        finally:
            conn.close()


def _pause(source: Source, seconds: float, now: float) -> None:
    with _cache_lock:
        conn = _cache()
        try:
            row = conn.execute("SELECT day, used FROM budget WHERE source = ?", (source.id,)).fetchone()
            conn.execute(
                "INSERT OR REPLACE INTO budget VALUES (?, ?, ?, ?)",
                (source.id, row[0] if row else _utc_day(now), row[1] if row else 0, now + seconds),
            )
            conn.commit()
        finally:
            conn.close()
    logger.warning("IP checks: %s rate-limited this UI; no lookups for %d min", source.id, seconds // 60)


def source_status() -> dict[str, dict[str, Any]]:
    """For Settings: requests used today and any pause, per source."""
    now = time.time()
    out: dict[str, dict[str, Any]] = {}
    if not cache_path().is_file():
        return out
    with _cache_lock:
        conn = _cache()
        try:
            for source, day, used, paused in conn.execute("SELECT source, day, used, paused_until FROM budget"):
                out[source] = {
                    "used_today": used if day == _utc_day(now) else 0,
                    "paused_for": max(0, int(paused - now)),
                }
        finally:
            conn.close()
    return out


def _waits_until(got: dict[str, Any] | None, force: bool) -> float:
    """When this source may ask about the address again: its answer's TTL or its failure backoff.

    ``force`` skips the TTL of a good answer, never the backoff after a failure.
    A failed re-fetch keeps the older good answer (``ok``) but counts ``fails``
    and sets ``next_at`` to the backoff, so ``force`` waits for that too.
    """
    if not got or (force and got.get("ok") and not got.get("fails")):
        return 0.0
    return float(got.get("next_at") or 0.0)


def plan(
    answers: dict[str, dict[str, Any]],
    sources: list[tuple[Source, str]],
    budget: Budget,
    now: float,
    *,
    force: bool = False,
) -> tuple[list[str], float]:
    """Which sources would ask about one address now, and when the next one could.

    A source can take it when it is not paused, its daily cap is not spent, and
    the address's answer from it is due (TTL passed, or ``force``) and not in
    failure backoff. Returns (ids, earliest time another could; inf if none).
    """
    today = _utc_day(now)
    ask: list[str] = []
    nxt = float("inf")
    for source, key in sources:
        cap = source.cap_keyed if key else source.cap_keyless
        if cap <= 0:
            continue
        day, used, paused = budget.get(source.id, (today, 0, 0.0))
        free_at = max(now, float(paused or 0.0), _waits_until(answers.get(source.id), force))
        if day == today and used >= cap:
            free_at = max(free_at, now + _until_utc_midnight(now))
        if free_at <= now:
            ask.append(source.id)
        else:
            nxt = min(nxt, free_at)
    return ask, nxt


_lookup_ctx = threading.local()


def lookup_remote(
    ip: str,
    sources: list[tuple[Source, str]],
    now: float | None = None,
    force: bool = False,
) -> list[str]:
    """Ask each due source about one address. Blocking; the queue runs it in a thread.

    Returns the ids of the sources it asked. Skips a source whose answer is
    still fresh (unless ``force``), whose retry time has not come, or whose
    budget is spent or paused. Redirects are not followed: a redirect is a
    failed answer, and the owner's key never goes to another host.
    """
    explicit_now = now is not None
    now = time.time() if now is None else now
    authorize: Callable[[str, str], bool] | None = getattr(_lookup_ctx, "authorize", None)
    answers = cached_answers([ip])[ip]
    asked = []
    with httpx.Client(
        timeout=REMOTE_TIMEOUT, follow_redirects=False, event_hooks={"request": [_known_hosts_only]}
    ) as client:
        for source, key in sources:
            if authorize is not None and not authorize(source.id, key):
                continue
            if _waits_until(answers.get(source.id), force) > now:
                continue
            if not _budget_take(source, key, now):
                continue
            asked.append(source.id)
            try:
                _record(ip, source.id, source.fetch(client, ip, key), now=now)
            except RateLimited as exc:
                _pause(source, exc.pause, now if explicit_now else time.time())
            except (httpx.HTTPError, ValueError) as exc:
                logger.debug("IP checks: %s failed for an address (%s)", source.id, type(exc).__name__)
                _record(ip, source.id, None, now=now)
    if force and asked:
        with _queue_lock:
            _stamp_forced(ip, now if explicit_now else time.time())
    if authorize is None or online() is True:
        answers, budget = read_cache([ip])
        ask, nxt = plan(answers[ip], sources, budget, now if explicit_now else time.time())
        _hold(ip, None if ask else nxt, bump_seq=True)
    return asked


# ---------------------------------------------------------------------------
# The background queue
# ---------------------------------------------------------------------------

#: Queued addresses; the value says whether the owner forced the lookup.
_queue: OrderedDict[str, bool] = OrderedDict()
#: Whether any remote source can be on, from the last config the UI read.
#: None until a config is read (just after a restart). ``queue`` takes an
#: address only when this is True (or the env says online), so a heartbeat
#: queues nothing until a page, a Settings save or the hourly job reads the config.
_remote_possible: bool | None = None
#: The active sources of the last config read, so a change drops ``_held``.
_sources_seen: tuple[tuple[str, bool], ...] | None = None
#: Currently enabled source_id -> api key (from the last authoritative config).
_enabled_sources: dict[str, str] | None = None
#: Monotonic counter bumped on every config save so stale reads cannot overwrite a newer save.
_config_version: int = 0
#: Monotonic counter bumped when a lookup or config change updates ``_held``.
_hold_seq: int = 0
_queue_lock = threading.Lock()
_worker: asyncio.Task | None = None
_worker_stop: threading.Event | None = None
_active_done: threading.Event | None = None
#: The address the consumer is looking up now, and whether it was forced.
_running: tuple[str, bool] | None = None
#: Address -> time before which no source can take it (fresh, backing off,
#: paused or spent), so a heartbeat does not wake the consumer for nothing.
_held: dict[str, float] = {}
#: Address -> when the owner last forced a lookup of it.
_forced: dict[str, float] = {}
#: A forced lookup of one address at most this often.
FORCE_EVERY = 600
_MAP_MAX = 4096
#: Set by tests; also how the consumer waits between requests.
_sleep: Callable[[float], Any] = asyncio.sleep


def _hold(
    ip: str,
    until: float | None,
    *,
    expected_seq: int | None = None,
    bump_seq: bool = False,
) -> None:
    """Remember when a source can next take this address (None: now)."""
    global _hold_seq
    with _queue_lock:
        if expected_seq is not None and _hold_seq != expected_seq:
            return
        if bump_seq:
            _hold_seq += 1
        if until is None or until == float("inf"):
            _held.pop(ip, None)
            return
        if len(_held) >= _MAP_MAX:
            now = time.time()
            for key in [k for k, v in _held.items() if v <= now]:
                del _held[key]
            if len(_held) >= _MAP_MAX:
                _held.clear()
        _held[ip] = until


def config_version() -> int:
    """Current config save generation; capture before reading DB config."""
    with _queue_lock:
        return _config_version


def note_config(
    config: dict[str, Any] | None,
    *,
    version: int | None = None,
    is_save: bool = False,
) -> None:
    """Remember whether remote lookups can run; called whenever the UI reads or saves the config.

    Pass ``is_save=True`` when saving a new config so concurrent stale reads
    (carrying an older ``version``) cannot overwrite it.
    """
    global _remote_possible, _sources_seen, _enabled_sources, _config_version, _hold_seq
    active_list = active_sources(config)
    active = tuple((s.id, bool(key)) for s, key in active_list)
    enabled = {s.id: key for s, key in active_list}
    with _queue_lock:
        if is_save:
            _config_version += 1
        elif version is not None and version != _config_version:
            return
        if active != _sources_seen:
            _held.clear()
            _hold_seq += 1
        _sources_seen = active
        _enabled_sources = enabled
        _remote_possible = bool(active)


async def read_config() -> dict[str, Any]:
    """Read config from the database and update the in-memory gate without overwriting a newer save."""
    ver = config_version()
    config = await database.get_config() or {}
    note_config(config, version=ver)
    return config


def _source_still_enabled(source_id: str, key: str, stop_event: threading.Event | None = None) -> bool:
    if stop_event is not None and stop_event.is_set():
        return False
    if online() is not True:
        return False
    with _queue_lock:
        if _enabled_sources is not None:
            return _enabled_sources.get(source_id) == key
    return True


def online() -> bool | None:
    """Whether remote lookups can run: True, False, or None when no config was read yet.

    The env ``CASHPILOT_IP_CHECKS`` wins, read live.
    """
    env = os.getenv("CASHPILOT_IP_CHECKS", "").strip().lower()
    if env == "online":
        return True
    if env in {"off", "local"}:
        return False
    return _remote_possible


def queue(ip: str | None, force: bool = False) -> bool:
    """Ask for a background lookup of a public address. Never blocks, never raises.

    A no-op unless remote lookups are known to be on (``online()`` is True), for
    a private address, and (unless ``force``) for one no source can take yet. ``force`` skips the 24 h
    answer TTL, never a pause, the daily cap or a failure backoff, and works
    once per address per FORCE_EVERY; a second one acts as a plain queue. The
    consumer reads the config again before it sends anything. Returns whether
    the address is now queued.
    """
    if online() is not True:
        return False
    addr = egress.public_ip(ip)
    if not addr:
        return False
    now = time.time()
    with _queue_lock:
        force = force and not 0 <= now - _forced.get(addr, -FORCE_EVERY) < FORCE_EVERY
        if _running is not None and _running[0] == addr and (not force or _running[1]):
            return True
        if addr in _queue:
            if force and not _queue[addr]:
                _queue[addr] = True
            return True
        if not force and _held.get(addr, 0.0) > now:
            return False
        if len(_queue) >= QUEUE_MAX:
            return False  # the next report of this address queues it again
        _queue[addr] = force
    _ensure_worker()
    return True


def _stamp_forced(addr: str, now: float) -> None:
    """Note a forced lookup (caller holds _queue_lock)."""
    if len(_forced) >= _MAP_MAX:
        _forced.clear()
    _forced[addr] = now


def in_flight(ip: str) -> tuple[bool, bool]:
    """(queued or being looked up, forced)."""
    with _queue_lock:
        if ip in _queue:
            return True, _queue[ip]
        if _running is not None and _running[0] == ip:
            return True, _running[1]
    return False, False


def _ensure_worker() -> None:
    global _worker, _worker_stop
    try:
        loop = asyncio.get_running_loop()
    except RuntimeError:
        return
    if _worker is not None and not _worker.done() and _worker.get_loop() is loop:
        return
    stop_event = threading.Event()
    _worker_stop = stop_event
    _worker = loop.create_task(_consume(stop_event))


def _cancel_worker() -> tuple[asyncio.Task | None, threading.Event | None]:
    global _worker, _worker_stop, _running
    task, _worker = _worker, None
    stop_event, _worker_stop = _worker_stop, None
    if stop_event is not None:
        stop_event.set()
    with _queue_lock:
        _queue.clear()
        active_done = _active_done
        if active_done is None or active_done.is_set():
            _running = None
    if task is not None and not task.done():
        with contextlib.suppress(RuntimeError):  # its loop is already closed
            task.cancel()
    return task, active_done


def clear_queue() -> None:
    """Drop every queued address, cancel the consumer and forget the in-memory state (tests).

    Back to the state at import, as after a restart: no config read yet.
    """
    global _remote_possible, _sources_seen, _enabled_sources, _config_version, _hold_seq, _running, _active_done
    _cancel_worker()
    with _queue_lock:
        _held.clear()
        _forced.clear()
        _remote_possible = None
        _sources_seen = None
        _enabled_sources = None
        _running = None
        _active_done = None
        _config_version += 1
        _hold_seq += 1
    with _seen_lock:
        _seen_marked.clear()


async def stop() -> None:
    """Cancel the consumer and wait for any active lookup thread; drop the queue. For shutdown."""
    task, active_done = _cancel_worker()
    if task is not None and not task.done():
        try:
            same_loop = task.get_loop() is asyncio.get_running_loop()
        except RuntimeError:
            same_loop = False
        if same_loop:
            await asyncio.gather(task, return_exceptions=True)
    if active_done is not None and not active_done.is_set():
        await asyncio.to_thread(active_done.wait)


async def _consume(stop_event: threading.Event) -> None:
    global _running, _active_done
    while not stop_event.is_set():
        with _queue_lock:
            if not _queue:
                return
            ip, force = _queue.popitem(last=False)
            _running = (ip, force)
        done: threading.Event | None = None
        dispatched = False
        try:
            config = await read_config()
            if stop_event.is_set():
                return
            sources = active_sources(config)
            if not sources:
                # Not online (or no longer): nothing queued may be sent.
                with _queue_lock:
                    _queue.clear()
                return
            done = threading.Event()
            with _queue_lock:
                _active_done = done

            def _run_lookup(
                _ip: str = ip,
                _sources: list[tuple[Source, str]] = sources,
                _force: bool = force,
                _done: threading.Event = done,
            ) -> list[str]:
                global _running, _active_done
                _lookup_ctx.authorize = lambda sid, key: _source_still_enabled(sid, key, stop_event)
                try:
                    return lookup_remote(_ip, _sources, None, _force)
                finally:
                    _lookup_ctx.authorize = None
                    with _queue_lock:
                        if _active_done is _done:
                            _active_done = None
                        if _running is not None and _running[0] == _ip:
                            _running = None
                    _done.set()

            dispatched = True
            asked = await asyncio.to_thread(_run_lookup)
            if asked and not stop_event.is_set():
                await _sleep(MIN_INTERVAL)
        except Exception as exc:  # noqa: BLE001
            logger.warning("IP checks: background lookup failed (%s)", type(exc).__name__)
        finally:
            if not dispatched:
                with _queue_lock:
                    if _running is not None and _running[0] == ip:
                        _running = None


async def drain() -> None:
    """Wait until the queue is empty (tests)."""
    while _worker is not None and not _worker.done():
        await asyncio.sleep(0)
        with contextlib.suppress(Exception):
            await asyncio.wait_for(asyncio.shield(_worker), 5)


# ---------------------------------------------------------------------------
# The score
# ---------------------------------------------------------------------------

#: Points taken off 100 for each finding.
PENALTY = {
    "tor_exit": 80,
    "hosting_list": 60,
    "hosting_remote": 60,
    "worker_says_hosting": 60,
    "drop_listed": 60,
    "vpn": 50,
    "proxy": 50,
    "ipsum_listed": 40,
    "business": 25,
    "residential_asn": 20,
    "hosting_guess": 35,
}
BANDS = {"good": (70, 100), "fair": (40, 69), "poor": (0, 39)}
ABUSE_POOR = 50
ABUSE_FAIR = 25
RISK_POOR = 67
RISK_FAIR = 34


def _clamp(value: float, low: float, high: float) -> float:
    return max(low, min(high, value))


def band_score(verdict: str, raw: int) -> int:
    """Map raw points (100 minus penalties, unclamped) into the verdict's band.

    Linear inside each band, so more and stronger findings always give a lower
    number, and one finding does not land on the band's edge.
    """
    if verdict == "good":
        return int(_clamp(raw, 70, 100))
    if verdict == "fair":
        return 40 + round(29 * _clamp(raw / 100, 0, 1))
    return round(39 * _clamp((raw + 100) / 200, 0, 1))


def _merge(values: Iterable[bool | None]) -> bool | None:
    """True wins over False, False over None."""
    vals = [v for v in values if v is not None]
    if not vals:
        return None
    return any(vals)


def _iso(ts: float | None) -> str | None:
    return datetime.fromtimestamp(ts, UTC).isoformat(timespec="seconds") if ts else None


def score(
    ip: str | None,
    *,
    local: dict[str, Any] | None,
    answers: dict[str, dict[str, Any]] | None,
    hint: str | None = None,
    current_mode: str = DEFAULT_MODE,
    sources_allowed: Iterable[str] = (),
    queued: bool = False,
    now: float | None = None,
) -> dict[str, Any]:
    """The ``ip_score`` object for one address (work/f1/INTERFACE.md). Pure."""
    now = time.time() if now is None else now
    addr = egress.public_ip(ip)
    base: dict[str, Any] = {
        "ip": addr,
        "verdict": "unknown",
        "score": None,
        "ip_type": "unknown",
        "flags": {"hosting": None, "vpn": None, "proxy": None, "tor": None, "abuse": None},
        "asn": None,
        "reasons": [],
        "sources": [],
        "checked_at": None,
        "mode": current_mode,
        "state": "off",
    }
    if current_mode == "off":
        return base
    if addr is None:
        base["state"] = "not_public"
        return base
    local = local or {"asn": None, "in": {}}
    listed = local.get("in") or {}
    asn = local.get("asn")
    sources: list[dict[str, Any]] = []
    if asn:
        base["asn"] = {"number": asn[0], "name": asn[1], "country": asn[2]}
        sources.append({"id": "local_asn", "ok": True, "checked_at": None})
    for source_id, ids in (
        ("dc_list", ("dc", "dc_asn", "vpn", "vpn_asn")),
        ("tor_list", ("tor",)),
        ("drop_list", ("drop", "drop_asn")),
        ("ipsum", ("ipsum",)),
    ):
        if any(listed.get(i) is not None for i in ids):
            sources.append({"id": source_id, "ok": True, "checked_at": None})
    if hint in {egress.HOSTING, egress.RESIDENTIAL}:
        sources.append({"id": "worker_hint", "ok": True, "checked_at": None})

    remote = []
    fresh = False
    allowed = set(sources_allowed)
    for sid, got in (answers or {}).items():
        if sid not in allowed:
            continue  # an answer kept from before the owner turned that source off
        sources.append({"id": sid, "ok": bool(got.get("ok")), "checked_at": _iso(got.get("at"))})
        if got.get("ok") and isinstance(got.get("data"), dict):
            remote.append(got["data"])
            # An older answer still counts for the verdict, but it is "fresh" only
            # inside its TTL. The operator's URL has no time here: app/ipgeo.py
            # expires its own cache.
            at = got.get("at")
            fresh = fresh or at is None or now < float(at) + REMOTE_TTL

    def flag(key: str) -> bool | None:
        return _merge(r.get(key) for r in remote)

    tor = _merge([listed.get("tor"), flag("tor")])
    vpn = _merge([listed.get("vpn"), listed.get("vpn_asn"), flag("vpn")])
    proxy = flag("proxy")
    hosting_listed = _merge([listed.get("dc"), listed.get("dc_asn")])
    hosting_remote = _merge([flag("hosting")] + [True if r.get("type") == "hosting" else None for r in remote])
    drop = _merge([listed.get("drop"), listed.get("drop_asn")])
    ipsum = listed.get("ipsum")
    abuse_scores = [r["abuse_score"] for r in remote if isinstance(r.get("abuse_score"), int)]
    risks = [r["risk"] for r in remote if isinstance(r.get("risk"), int)]
    abuser = flag("abuser")
    remote_types = [r.get("type") for r in remote if r.get("type")]

    reasons: list[str] = []
    ip_type = "unknown"
    if tor:
        reasons.append("tor_exit")
    if vpn:
        reasons.append("vpn")
    if proxy:
        reasons.append("proxy")
    if hosting_listed:
        ip_type = "hosting"
        reasons.append("hosting_list")
    elif hosting_remote:
        ip_type = "hosting"
        reasons.append("hosting_remote")
    elif hint == egress.HOSTING:
        ip_type = "hosting"
        reasons.append("worker_says_hosting")
    elif "mobile" in remote_types and not (tor or vpn or proxy):
        ip_type = "mobile"
        reasons.append("mobile")
    elif "business" in remote_types:
        ip_type = "business"
        reasons.append("business")
    elif "residential" in remote_types and not (tor or vpn or proxy):
        ip_type = "residential"
        reasons.append("residential")
    elif hint == egress.RESIDENTIAL and not (tor or vpn or proxy):
        # The worker's own word beats a guess from the AS name, but a known
        # Tor, VPN or proxy exit is never called a home line.
        ip_type = "residential"
        reasons.append("worker_says_residential")
    elif asn and hosting_guess(asn[1]):
        ip_type = "hosting"
        reasons.append("hosting_guess")
    elif asn and not (tor or vpn or proxy):
        # A network that is not on a hosting list reads as a home provider,
        # unless the address itself is a known Tor, VPN or proxy exit.
        ip_type = "residential"
        reasons.append("residential_asn")
    if tor and ip_type == "unknown":
        ip_type = "hosting"
    if drop:
        reasons.append("drop_listed")
    if ipsum:
        reasons.append("ipsum_listed")
    abuse_score = max(abuse_scores) if abuse_scores else None
    if abuser or (abuse_score is not None and abuse_score >= ABUSE_FAIR):
        reasons.append("abuse_reported")
    risk = max(risks) if risks else None
    if risk is not None and risk >= RISK_FAIR:
        reasons.append("high_risk")

    flags = {
        # A name-only guess is neither a yes nor a no. Hosting is True only from
        # a list, a remote answer or the worker: a Tor exit typed "hosting" for
        # want of a better type does not make the lists say yes.
        "hosting": None
        if "hosting_guess" in reasons
        else _merge([hosting_listed, hosting_remote, True if hint == egress.HOSTING else None]),
        "vpn": vpn,
        "proxy": proxy,
        "tor": tor,
        # True exactly when a reason says abuse: drop_listed, ipsum_listed or abuse_reported.
        "abuse": _merge([drop, ipsum, abuser] + ([abuse_score >= ABUSE_FAIR] if abuse_score is not None else [])),
    }

    # Verdict from the rules; the number is then placed inside the verdict's band.
    poor = bool(
        tor
        or vpn
        or proxy
        or drop
        or ipsum
        or abuser
        or (ip_type == "hosting" and "hosting_guess" not in reasons)
        or (abuse_score is not None and abuse_score >= ABUSE_POOR)
        or (risk is not None and risk >= RISK_POOR)
    )
    confirmed_home = ip_type in {"residential", "mobile"} and (
        any(r in reasons for r in ("residential", "mobile", "worker_says_residential"))
    )
    if ip_type == "unknown" and not reasons:
        verdict = "unknown"
        reasons = ["no_data"]
    elif poor:
        verdict = "poor"
    elif confirmed_home and (abuse_score is None or abuse_score < ABUSE_FAIR) and (risk is None or risk < RISK_FAIR):
        verdict = "good"
    else:
        verdict = "fair"

    number = None
    if verdict != "unknown":
        raw = 100 - sum(PENALTY.get(r, 0) for r in reasons)
        if abuse_score is not None:
            raw -= abuse_score // 2
        if risk is not None:
            raw -= risk // 3
        number = band_score(verdict, raw)

    checked = [s["checked_at"] for s in sources if s["checked_at"] and s["ok"]]
    if not allowed:
        state = "local_only"
    elif queued:
        state = "pending"
    elif fresh:
        state = "fresh"
    else:
        state = "local_only"  # no answer inside its TTL, and no source can ask now

    base.update(
        verdict=verdict,
        score=number,
        ip_type=ip_type,
        flags=flags,
        reasons=reasons,
        sources=sources,
        checked_at=max(checked) if checked else None,
        state=state,
    )
    return base


def legacy(view: dict[str, Any]) -> dict[str, Any]:
    """The older ``ip_quality`` shape, for clients that read it."""
    flags = view.get("flags") or {}
    anonymous = bool(flags.get("vpn") or flags.get("proxy") or flags.get("tor"))
    ip_type = "proxy" if anonymous else view.get("ip_type") or "unknown"
    if ip_type == "business":
        ip_type = "residential"
    quality = {"good": "good", "poor": "poor"}.get(view.get("verdict") or "", "caution")
    remote = any(s.get("id") in REMOTE_IDS and s.get("ok") for s in view.get("sources") or [])
    return {
        "ip_type": ip_type,
        "quality": quality,
        "is_residential": True if ip_type in {"residential", "mobile"} else (False if ip_type != "unknown" else None),
        "is_hosting": bool(flags.get("hosting")),
        "is_proxy": anonymous,
        "source": "https" if remote else ("local" if view.get("verdict") != "unknown" else "fallback"),
        "checked": view.get("verdict") != "unknown",
    }


async def scores(
    items: dict[str, str | None],
    config: dict[str, Any] | None = None,
    *,
    refresh: bool = True,
    config_ver: int | None = None,
) -> dict[str, dict[str, Any]]:
    """{ip: ip_score} for {ip: worker hint or None}. Reads only; queues what is due.

    Never waits on the network. Blocking file reads run in a thread. The keys
    come back as the caller passed them; the lookups use the normal form.
    """
    if config is None:
        config = await read_config()
    else:
        note_config(config, version=config_ver)
    current = mode(config)
    sources = active_sources(config)
    allowed = [s.id for s, _key in sources]
    # The operator's own URL is an online source: never used in off or local.
    custom = current == "online" and bool(ipgeo.reputation_url())
    if custom:
        allowed.append("custom_url")
    norm = {ip: egress.public_ip(ip) for ip in items}
    public = list(dict.fromkeys(a for a in norm.values() if a))
    if current == "off" or not public:
        return {
            ip: score(ip, local=None, answers=None, hint=items[ip], current_mode=current, sources_allowed=allowed)
            for ip in items
        }

    def read() -> tuple[dict[str, Any], dict[str, Any], Budget]:
        mark_seen(public)
        answers, budget = read_cache(public)
        return local_signals(public), answers, budget

    with _queue_lock:
        hold_seq = _hold_seq
    local, answers, budget = await asyncio.to_thread(read)
    now = time.time()
    out = {}
    for ip, hint in items.items():
        addr = norm[ip]
        if addr is None:
            out[ip] = score(ip, local=None, answers=None, hint=hint, current_mode=current, sources_allowed=allowed)
            continue
        got = answers.setdefault(addr, {})
        if custom and "custom_url" not in got and (mine := custom_answer(addr)) is not None:
            got["custom_url"] = mine
        pending = False
        if sources:
            # Only the three online services are queued here; the operator's
            # own URL has its own lookup (app/ipgeo.py).
            ask, nxt = plan(got, sources, budget, now)
            _hold(addr, None if ask else nxt, expected_seq=hold_seq)
            if ask and refresh:
                queue(addr)
            queued, forced = in_flight(addr)
            pending = queued and bool(ask or plan(got, sources, budget, now, force=forced)[0])
        out[ip] = score(
            addr,
            local=local.get(addr),
            answers=got,
            hint=hint,
            current_mode=current,
            sources_allowed=allowed,
            queued=pending,
            now=now,
        )
    return out


def _unknown(ip: Any, current_mode: str) -> dict[str, Any]:
    """The "unknown" ip_score, for when scoring failed."""
    addr = None
    with contextlib.suppress(Exception):
        addr = egress.public_ip(ip)
    out = score(None, local=None, answers=None, current_mode="local")
    out.update(ip=addr, mode=current_mode, state="local_only", reasons=["no_data"])
    return out


async def score_for(ip: str | None, hint: str | None = None, config: dict[str, Any] | None = None) -> dict[str, Any]:
    """One address's ip_score (work/f1/INTERFACE.md), as ``scores`` gives it. Never raises.

    Reads the config if not given, reads the cache and lists in a thread, and
    queues a lookup when one is due. On any error: the "unknown" shape with
    state "local_only".
    """
    current = DEFAULT_MODE
    try:
        if config is None:
            config = await database.get_config() or {}
        current = mode(config)
        return (await scores({ip: hint}, config))[ip]  # type: ignore[dict-item]
    except Exception as exc:  # noqa: BLE001
        logger.warning("IP checks: could not score an address (%s)", type(exc).__name__)
        return _unknown(ip, current)

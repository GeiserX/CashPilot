"""Tell the operator when a newer CashPilot has been released.

WHY THIS EXISTS (CashPilot-w0ss)
--------------------------------
A live fleet sat **33 releases** behind and nothing anywhere said so. Not the
dashboard, not a log line, not the fleet page.

Half the machinery was already here: ``app/version.py`` knows what this build is
and ``version.skewed()`` compares it against each worker. What was missing is a
reference point OUTSIDE the deployment -- nothing in the application had any idea
what the newest published release was.

THREE CONSTRAINTS, and they are the difference between a useful feature and an
unwelcome one:

* **Degrade silently when offline.** An air-gapped or firewalled install must not
  show an error, a spinner, or a warning about the check itself. Unknown is
  unknown -- the same rule the rest of this codebase follows for absent data.
* **Never auto-update.** This deploys containers and holds credentials. It tells
  you; you decide.
* **Answerable.** ``CASHPILOT_UPDATE_CHECK=off`` disables the outbound call
  entirely, for anyone who does not want their install talking to GitHub.

The check is a few unauthenticated GETs to the public releases endpoints, once a
day: the newest release, the list of releases back to the running one (to learn which fix
a security problem), and the newest Android release. It sends no telemetry:
GitHub learns an IP asked which releases exist, and nothing else. There is no
request body, no identifier, and no version reported upstream.

SECURITY RELEASES (issue #715)
------------------------------
Releases came up to seven a day, and a banner for each one teaches the operator
to dismiss it unread. The dashboard therefore shows a plain release at most once
a week after a dismissal, and a release that fixes a security problem at once.
The signal is the release notes: a commit typed ``security:`` lands under a
``### Security`` heading in the notes git-cliff renders (cliff.toml), and those
notes are the GitHub release body. The newest release is not enough to judge
by: a security release on Monday followed by a plain one on Tuesday must still
count for an install on the version before Monday, so the list is read.
"""

from __future__ import annotations

import logging
import os
import re
import time
from typing import Any
from urllib.parse import urlsplit

import httpx

from app import version
from app.i18n import t

logger = logging.getLogger(__name__)

#: Numeric GitHub repository IDs stay fixed when a repository is renamed.
#: Asking by name gets a 301 after a rename, which httpx does not follow, and
#: breaks permanently if another repository later takes the old name.
REPO_ID = 1191597368
ANDROID_REPO_ID = 1197141839

#: Allowed owner/repo names (lowercase) in release URLs returned by GitHub.
#: Both the pre-rename and post-rename names are accepted; any other repository
#: is refused so a wrong repository can never be offered as an update.
_ALLOWED_REPOS = frozenset({"geiserx/cashpilot", "geiserx/cashpilot-club"})
_ALLOWED_ANDROID_REPOS = frozenset({"geiserx/cashpilot-android"})

#: The public releases endpoint. Unauthenticated, and deliberately the "latest"
#: single-object form rather than a paginated list: it is one small response and
#: it cannot be made expensive by a repository with a long release history.
LATEST_URL = f"https://api.github.com/repositories/{REPO_ID}/releases/latest"

#: The releases, newest first. Read only for which of them carry a Security
#: section; the newest tag still comes from LATEST_URL, so a failure here cannot
#: disturb it. A page is a page size, not a history limit: refresh_security()
#: follows GitHub's ``Link: rel="next"`` until a page reaches the running
#: version, so an install many plain releases behind a security fix still
#: learns of it. An install on the newest releases reads one page.
RELEASES_URL = f"https://api.github.com/repositories/{REPO_ID}/releases?per_page=100"

#: The most pages one check reads, 1,000 releases. A bound on the requests a
#: check can make against the shared unauthenticated limit, never reached by an
#: install that is less than years behind.
RELEASES_MAX_PAGES = 10

#: The only place a next-page link may point. The Link header comes from the
#: reply, so it is checked before it is followed.
_RELEASES_NEXT_PREFIX = f"https://api.github.com/repositories/{REPO_ID}/releases?"

#: A Markdown heading of level 2 or 3 named Security, as a whole line. git-cliff
#: writes "### Security" for the `security:` commit group (cliff.toml); the
#: level-2 form and other cases are taken too, so a hand-edited body still counts.
#: The carriage return is allowed because GitHub stores bodies edited on the
#: web with CRLF line ends.
_SECURITY_HEADING = re.compile(r"^#{2,3}[ \t]+security[ \t]*#*[ \t\r]*$", re.IGNORECASE | re.MULTILINE)

#: The Android client ships on its OWN release track and its versions will never
#: match the server's. Comparing a phone running 0.3.0 against a UI running
#: 1.24.1 flagged EVERY Android device as skewed, permanently, which is noise
#: that teaches the operator to ignore the one warning that matters.
ANDROID_LATEST_URL = f"https://api.github.com/repositories/{ANDROID_REPO_ID}/releases/latest"

#: Once a day. A release is not urgent, and a self-hosted app polling a third
#: party more often than that is rude.
CHECK_INTERVAL_SECONDS = 24 * 60 * 60

#: After a FAILED check, the next try comes an hour later instead of a day. A
#: home connection shares GitHub's unauthenticated limit (60 requests an hour
#: per public IP) with everything else in the house, so the one check made at
#: startup is often refused with a 403; waiting a full day after that left the
#: release unknown, and every phone unjudged, for 24 hours after each restart.
#: A reply with no usable release tag counts as a failure too, and keeps the
#: tag already known. The scheduler calls refresh() every
#: SCHEDULER_TICK_SECONDS; refresh() decides whether a fetch is due, so a
#: working install still asks GitHub once a day.
RETRY_AFTER_FAILURE_SECONDS = 60 * 60

#: How often the scheduler calls refresh(). Well under the retry window, so a
#: tick that lands a few seconds before a cooldown ends does not push the retry
#: back by a whole extra window. A tick that is not due fetches nothing.
SCHEDULER_TICK_SECONDS = 15 * 60

_HTTP_TIMEOUT = 10.0

#: Cached result. `tag` is None for UNKNOWN -- never for "up to date", which is a
#: different statement and is carried by `known`.
_latest_tag: str | None = None
_checked_at: float = 0.0
_last_failed: bool = False

#: Same shape, for the Android client. Kept separate rather than folded into a
#: dict so the existing server path cannot be perturbed by a failure fetching
#: the Android one.
_android_tag: str | None = None
_android_checked_at: float = 0.0
_android_last_failed: bool = False

#: The tags of recent releases whose notes carry a Security section. None is
#: UNKNOWN (never fetched, or every fetch failed), which state() reads as "no
#: security release" -- an unreachable list must never raise the alarm.
_security_tags: tuple[str, ...] | None = None
#: All published release tags seen in the same releases-list fetch, so a
#: maintenance line (such as 3.7.x) still discovers its own patches when a newer
#: major (such as 4.x) holds GitHub's Latest release.
_published_tags: tuple[str, ...] | None = None
_releases_checked_at: float = 0.0
_releases_last_failed: bool = False


def _due(checked_at: float, last_failed: bool) -> bool:
    """Whether the cooldown since the last attempt has run out."""
    if not checked_at:
        return True
    wait = RETRY_AFTER_FAILURE_SECONDS if last_failed else CHECK_INTERVAL_SECONDS
    return (time.time() - checked_at) >= wait


def enabled() -> bool:
    """Whether the outbound check is allowed at all.

    On by default, matching how comparable self-hosted projects behave, and how
    this application already reaches CoinGecko and Frankfurter. Off is one
    environment variable away, and when off NOTHING is fetched -- the banner
    simply never appears rather than showing an error.
    """
    return os.getenv("CASHPILOT_UPDATE_CHECK", "").strip().lower() not in {"0", "off", "false", "no"}


#: The one tag shape both release workflows publish: vMAJOR.MINOR.PATCH, ASCII
#: digits, no leading zeros. Anything else from the feed is not a release.
_RELEASE_TAG = re.compile(r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")


def _repo_from_release_url(url: Any, *, host: str, prefix: tuple[str, ...]) -> str | None:
    """Extract lowercase ``owner/repo`` from a GitHub release URL, or None."""
    if not isinstance(url, str) or "\\" in url:
        return None
    try:
        parts = urlsplit(url)
    except ValueError:
        return None
    if (
        parts.scheme != "https"
        or parts.netloc.lower() != host
        or parts.username is not None
        or parts.password is not None
        or parts.query
        or parts.fragment
    ):
        return None
    segments = parts.path.split("/")
    offset = 1 + len(prefix)
    if (
        len(segments) < offset + 4
        or segments[0] != ""
        or tuple(segments[1:offset]) != prefix
        or segments[offset + 2] != "releases"
        or any(seg in ("", ".", "..") for seg in segments[1:])
    ):
        return None
    return f"{segments[offset]}/{segments[offset + 1]}".lower()


def _matches_repo(payload: Any, allowed_repos: frozenset[str]) -> bool:
    """Whether a GitHub release object identifies one of ``allowed_repos``.

    Checks ``html_url`` and ``url``: at least one must be present, and every
    present identity URL must resolve to an allowed repository.
    """
    if not isinstance(payload, dict):
        return False
    checks = (
        ("html_url", "github.com", ()),
        ("url", "api.github.com", ("repos",)),
    )
    matched = False
    for key, host, prefix in checks:
        if key not in payload:
            continue
        repo = _repo_from_release_url(payload[key], host=host, prefix=prefix)
        if repo not in allowed_repos:
            return False
        matched = True
    return matched


def _parse_tag(payload: Any, *, allowed_repos: frozenset[str] | None = None) -> str | None:
    """The tag name from a releases payload, or None if it is not one.

    Validated rather than trusted: this is third-party JSON, and a tag that is
    not a real version would otherwise be rendered to the operator as one.
    When ``allowed_repos`` is given, the payload must also identify one of
    those repositories.
    """
    if not isinstance(payload, dict):
        return None
    if allowed_repos is not None and not _matches_repo(payload, allowed_repos):
        return None
    tag = payload.get("tag_name")
    if not isinstance(tag, str):
        return None  # a number such as 1.36 is not a tag, even once made a string
    tag = tag.strip()
    # The whole tag must have the release shape, not only a readable
    # MAJOR.MINOR: "v1.36.²" told a 1.35 install it was behind, "v1.35.1.1"
    # offered it a patch, and "v0.03.0" flagged a phone on 0.3.0 as skewed.
    # And the comparators must be able to read it: they refuse a part past
    # nine digits, so such a tag would be cached yet compare as nothing.
    return tag if _RELEASE_TAG.fullmatch(tag) and version.release_tuple(tag) is not None else None


async def refresh(*, force: bool = False) -> str | None:
    """Fetch the newest published release tag. Returns it, or None for unknown.

    Never raises. Every failure mode -- offline, DNS, rate limit, a 500, a body
    that is not JSON, a tag that is not a version -- lands on the same answer:
    UNKNOWN. That is what makes the banner safe on an air-gapped install.
    """
    global _latest_tag, _checked_at, _last_failed

    if not enabled():
        return None
    if not force and not _due(_checked_at, _last_failed):
        return _latest_tag

    try:
        from app import http_client

        async with httpx.AsyncClient(
            timeout=_HTTP_TIMEOUT, verify=http_client.default_ssl_context(), event_hooks=http_client.limit_answer()
        ) as client:
            response = await client.get(LATEST_URL, headers={"Accept": "application/vnd.github+json"})
            response.raise_for_status()
            tag = _parse_tag(response.json(), allowed_repos=_ALLOWED_REPOS)
        if tag is None:
            raise ValueError(t("err.update_check.no_release_tag_reply"))
    except Exception as exc:  # noqa: BLE001 - every failure means the same thing
        # DEBUG, not WARNING. A firewalled install would otherwise log a warning
        # every day forever about a feature its operator never asked for, and a
        # log full of harmless warnings is a log nobody reads.
        logger.debug("Update check could not reach %s: %s", LATEST_URL, exc)
        _checked_at = time.time()  # do not hammer a host that is refusing us
        _last_failed = True
        return _latest_tag

    _latest_tag = tag
    _checked_at = time.time()
    _last_failed = False
    logger.debug("Newest published release is %s", tag)
    return tag


async def refresh_android(*, force: bool = False) -> str | None:
    """The newest published CashPilot-android release tag, or None for unknown.

    Same contract as refresh(): never raises, and every failure lands on
    UNKNOWN. That matters more here than for the server check, because this
    value feeds a WARNING on the fleet page -- an unreachable GitHub must make
    the warning disappear, never make every phone look out of date.
    """
    global _android_tag, _android_checked_at, _android_last_failed

    if not enabled():
        return None
    if not force and not _due(_android_checked_at, _android_last_failed):
        return _android_tag

    try:
        from app import http_client

        async with httpx.AsyncClient(
            timeout=_HTTP_TIMEOUT, verify=http_client.default_ssl_context(), event_hooks=http_client.limit_answer()
        ) as client:
            response = await client.get(ANDROID_LATEST_URL, headers={"Accept": "application/vnd.github+json"})
            response.raise_for_status()
            tag = _parse_tag(response.json(), allowed_repos=_ALLOWED_ANDROID_REPOS)
        if tag is None:
            raise ValueError(t("err.update_check.no_release_tag_reply"))
    except Exception as exc:  # noqa: BLE001 - every failure means the same thing
        logger.debug("Android update check could not reach %s: %s", ANDROID_LATEST_URL, exc)
        _android_checked_at = time.time()
        _android_last_failed = True
        return _android_tag

    _android_tag = tag
    _android_checked_at = time.time()
    _android_last_failed = False
    return _android_tag


def _releases_page_tags(payload: Any) -> tuple[tuple[str, ...], tuple[str, ...]] | None:
    """Return ``(published_tags, security_tags)`` from one releases-list page,
    or None if the payload is not a list of releases from an allowed repository.

    Drafts and prereleases are skipped: neither is offered to an install. A
    release whose tag is not a clean vMAJOR.MINOR.PATCH is skipped the same way
    _parse_tag() refuses it for the newest release. A list containing an entry
    from another repository is refused as a whole.
    """
    if not isinstance(payload, list):
        return None
    published: list[str] = []
    security: list[str] = []
    for release in payload:
        if not isinstance(release, dict):
            continue
        if not _matches_repo(release, _ALLOWED_REPOS):
            return None
        if release.get("draft") or release.get("prerelease"):
            continue
        tag = _parse_tag(release)
        if not tag:
            continue
        published.append(tag)
        body = release.get("body")
        if isinstance(body, str) and _SECURITY_HEADING.search(body):
            security.append(tag)
    return tuple(published), tuple(security)


def _security_tags_from(payload: Any) -> tuple[str, ...] | None:
    """The release tags in a releases-list payload whose notes have a Security
    section, or None if the payload is not a list of releases.
    """
    parsed = _releases_page_tags(payload)
    return None if parsed is None else parsed[1]


def _next_releases_page(response: httpx.Response, payload: list[Any], running: str) -> str | None:
    """The next page of the releases list to read, or None when this one is enough.

    Enough when the page holds a release that is not newer than ``running``:
    every release a security fix for this install can be in is then read. A
    build that is not a release (``dev``) is never told of a security fix, so
    it reads one page. A next link off the GitHub API is not followed.
    """
    if version.release_tuple(running) is None:
        return None
    for release in payload:
        tag = release.get("tag_name") if isinstance(release, dict) else None
        if version.release_tuple(tag) is not None and not version.is_newer(tag, running):
            return None
    url = response.links.get("next", {}).get("url")
    if not isinstance(url, str) or not url.startswith(_RELEASES_NEXT_PREFIX):
        return None
    return url


async def refresh_security(*, force: bool = False) -> tuple[str, ...] | None:
    """Fetch which releases newer than this install fix a security problem. None for unknown.

    Same contract and cadence as refresh(): never raises, asks once a day after
    a fetch that worked and an hour after one that failed, and a failure keeps
    what was already known, a failure on a later page too. Its own job and its
    own state, so a failure here leaves the newest-release tag untouched.
    """
    global _security_tags, _published_tags, _releases_checked_at, _releases_last_failed

    if not enabled():
        return None
    if not force and not _due(_releases_checked_at, _releases_last_failed):
        return _security_tags

    try:
        from app import http_client

        running = version.current()
        found_published: list[str] = []
        found_security: list[str] = []
        async with httpx.AsyncClient(
            timeout=_HTTP_TIMEOUT, verify=http_client.default_ssl_context(), event_hooks=http_client.limit_answer()
        ) as client:
            url: str | None = RELEASES_URL
            for _ in range(RELEASES_MAX_PAGES):
                response = await client.get(url, headers={"Accept": "application/vnd.github+json"})
                response.raise_for_status()
                payload = response.json()
                parsed = _releases_page_tags(payload)
                if parsed is None:
                    raise ValueError(t("err.update_check.no_release_list_reply"))
                page_published, page_security = parsed
                found_published.extend(page_published)
                found_security.extend(page_security)
                url = _next_releases_page(response, payload, running)
                if url is None:
                    break
        published = tuple(found_published)
        tags = tuple(found_security)
    except Exception as exc:  # noqa: BLE001 - every failure means the same thing
        logger.debug("Security release check could not reach %s: %s", RELEASES_URL, exc)
        _releases_checked_at = time.time()
        _releases_last_failed = True
        return _security_tags

    _published_tags = published
    _security_tags = tags
    _releases_checked_at = time.time()
    _releases_last_failed = False
    return tags


def android_latest() -> str | None:
    """The cached Android release tag, or None when it is not known.

    None is load-bearing: version.skewed() treats an unknown reference as "no
    evidence of skew", so an install that cannot reach GitHub shows no warning
    at all rather than a wrong one.
    """
    return _android_tag


def state(running: str | None = None) -> dict[str, Any]:
    """What the UI needs to decide whether to say anything.

    ``running`` is the version to judge, the dashboard's own by default. The
    update card passes the version the worker reported, because that is the
    image an update would replace.

    ``known`` is the honest three-valued part: False means we do not know, which
    is NOT the same as "up to date" and must not be rendered as reassurance.

    ``series_latest`` is the newest published release in the running series that
    is newer than ``running`` (for example, v3.7.8 for a 3.7.7 install even when
    v4.0.5 is GitHub's Latest release). ``next_major`` is the newest published
    release on a higher major track than ``running``.

    ``security`` is True when a known release newer than ``running`` fixes a
    security problem, judged on the FULL version: a security patch in the
    running series counts, though ``behind`` (series-based) stays False for it.
    ``security_latest`` is the newest such tag (preferring the running major
    track when one exists), the one the banner names. ``security_major`` is the
    newest such tag on a higher major, or None: a fix in the running track does
    not prove that it covers what the next major fixed, so that notice has to
    stay reachable after the first one is dismissed.
    """
    running = version.current() if running is None else running
    running_series = version.series(running)
    running_tuple = version.release_tuple(running)
    latest_series = version.series(_latest_tag)

    behind = False
    if running_series and latest_series:
        behind = _tuple(latest_series) > _tuple(running_series)

    candidates = [tag for tag in (*(_published_tags or ()), _latest_tag) if tag]
    series_latest: str | None = None
    next_major: str | None = None
    if running_tuple is not None and running_series:
        same_series_newer = [
            tag for tag in candidates if version.series(tag) == running_series and version.is_newer(tag, running)
        ]
        if same_series_newer:
            series_latest = max(same_series_newer, key=version.release_tuple)
        major_newer = [
            tag
            for tag in candidates
            if (parsed := version.release_tuple(tag)) is not None and parsed[0] > running_tuple[0]
        ]
        if major_newer:
            next_major = max(major_newer, key=version.release_tuple)

    newer_fixes = [tag for tag in _security_tags or () if version.is_newer(tag, running)]
    security_major: str | None = None
    if running_tuple is not None:
        same_major_fixes = [
            tag
            for tag in newer_fixes
            if (parsed := version.release_tuple(tag)) is not None and parsed[0] == running_tuple[0]
        ]
        security_pool = same_major_fixes or newer_fixes
        major_fixes = [tag for tag in newer_fixes if tag not in same_major_fixes]
        security_major = max(major_fixes, key=version.release_tuple) if major_fixes else None
    else:
        security_pool = newer_fixes
    security_latest = max(security_pool, key=version.release_tuple) if security_pool else None

    return {
        "enabled": enabled(),
        # Unknown whenever the check is off, has not run, failed, or this build
        # is not a release (a dev checkout must not be told it is behind).
        "known": bool((_latest_tag or series_latest) and running_series),
        "current": running,
        "latest": _latest_tag,
        "behind": behind,
        "series_latest": series_latest,
        "next_major": next_major,
        "security": security_latest is not None,
        "security_latest": security_latest,
        "security_major": security_major,
    }


def _tuple(series_text: str) -> tuple[int, ...]:
    """MAJOR.MINOR as integers, so 1.9 sorts BELOW 1.10.

    String comparison gets this backwards, and it would do so exactly once a
    project reaches its tenth minor -- which this one has.
    """
    return tuple(int(part) for part in series_text.split("."))


def _reset_for_tests() -> None:
    """Clear the module cache. Tests only."""
    global _latest_tag, _checked_at, _last_failed, _android_tag, _android_checked_at, _android_last_failed
    global _security_tags, _published_tags, _releases_checked_at, _releases_last_failed
    _latest_tag, _checked_at, _last_failed = None, 0.0, False
    _android_tag, _android_checked_at, _android_last_failed = None, 0.0, False
    _security_tags, _published_tags, _releases_checked_at, _releases_last_failed = None, None, 0.0, False

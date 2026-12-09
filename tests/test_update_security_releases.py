"""A release that fixes a security problem is known as one (issue #715).

The update banner pauses for a week after a dismissal, because releases came up
to seven a day. A security release must skip that pause, so the server reads the
list of recent releases and marks those whose notes carry a "### Security"
section, the heading git-cliff writes for `security:` commits (cliff.toml).

The newest release alone is not enough: a security release on Monday followed by
a plain one on Tuesday must still count for an install on the version before
Monday. And the security check is judged on the full version, so a security
patch in the running series counts although `behind` (series-based) is False.
"""

from __future__ import annotations

import asyncio
from unittest.mock import AsyncMock, patch

import httpx
import pytest

from app import update_check


@pytest.fixture(autouse=True)
def _clean():
    update_check._reset_for_tests()
    yield
    update_check._reset_for_tests()


SECURITY_NOTES = "### Fixes\n\n- Stop a crash\n\n### Security\n\n- Refuse a forged session\n"
PLAIN_NOTES = "### Features\n\n- A new card\n\n### Fixes\n\n- Stop a crash\n"


def _release(tag, body=PLAIN_NOTES, **extra):
    return {"tag_name": tag, "body": body, "draft": False, "prerelease": False, **extra}


def _reply(url, payload, status=200):
    return httpx.Response(status, json=payload, request=httpx.Request("GET", url))


def _client(*outcomes):
    client = AsyncMock()
    client.get.side_effect = list(outcomes)
    client.__aenter__.return_value = client
    return client


def _known(latest, releases, running):
    """state() for `running` after a newest-release fetch and a list fetch."""
    client = _client(
        _reply(update_check.LATEST_URL, {"tag_name": latest}),
        _reply(update_check.RELEASES_URL, releases),
    )
    with (
        patch.dict("os.environ", {"CASHPILOT_VERSION": running}, clear=False),
        patch("app.update_check.httpx.AsyncClient", return_value=client),
    ):
        assert asyncio.run(update_check.refresh(force=True)) == latest
        asyncio.run(update_check.refresh_security(force=True))
        return update_check.state()


class TestWhichReleasesFixASecurityProblem:
    def test_a_security_patch_in_the_running_series_counts(self):
        state = _known("v3.6.1", [_release("v3.6.1", SECURITY_NOTES), _release("v3.6.0")], "3.6.0")
        assert state["behind"] is False, "behind is series-based; a patch never set it"
        assert state["security"] is True
        assert state["security_latest"] == "v3.6.1"

    def test_a_plain_release_after_the_security_one_does_not_hide_it(self):
        releases = [_release("v3.8.0"), _release("v3.7.1", SECURITY_NOTES), _release("v3.7.0"), _release("v3.6.0")]
        state = _known("v3.8.0", releases, "3.7.0")
        assert state["security"] is True
        assert state["security_latest"] == "v3.7.1"

    def test_the_newest_of_several_security_releases_is_named(self):
        releases = [_release("v3.9.0", SECURITY_NOTES), _release("v3.8.0"), _release("v3.7.1", SECURITY_NOTES)]
        assert _known("v3.9.0", releases, "3.7.0")["security_latest"] == "v3.9.0"

    @pytest.mark.parametrize("running", ["3.7.1", "3.8.0"])
    def test_a_security_release_the_install_already_runs_or_passed_does_not_count(self, running):
        releases = [_release("v3.8.0"), _release("v3.7.1", SECURITY_NOTES), _release("v3.7.0")]
        state = _known("v3.8.0", releases, running)
        assert state["security"] is False
        assert state["security_latest"] is None

    def test_drafts_and_prereleases_do_not_count(self):
        releases = [
            _release("v3.9.0", SECURITY_NOTES, draft=True),
            _release("v3.8.1", SECURITY_NOTES, prerelease=True),
            _release("v3.8.0"),
        ]
        assert _known("v3.8.0", releases, "3.7.0")["security"] is False

    def test_a_release_whose_tag_is_not_a_version_does_not_count(self):
        releases = [_release("nightly", SECURITY_NOTES), _release("v3.08.0", SECURITY_NOTES), _release("v3.8.0")]
        assert _known("v3.8.0", releases, "3.7.0")["security"] is False

    def test_a_dev_build_is_never_told_about_a_security_release(self):
        state = _known("v3.8.0", [_release("v3.8.0", SECURITY_NOTES)], "")
        assert state["security"] is False


class TestTheSecurityHeading:
    @pytest.mark.parametrize(
        "body",
        [
            "### Security\n- x",
            "## Security\n- x",
            "### security\n- x",
            "### Fixes\r\n\r\n- y\r\n\r\n### Security\r\n\r\n- x\r\n",  # edited on the web: CRLF
            "Upgrading? Read [Upgrading to 4.0](u) first.\n\n### Security\n- x",
        ],
    )
    def test_a_security_section_is_found(self, body):
        assert update_check._security_tags_from([_release("v3.8.0", body)]) == ("v3.8.0",)

    @pytest.mark.parametrize(
        "body",
        [
            PLAIN_NOTES,
            "- Security + reliability + docs: whole-repo audit follow-ups",  # an entry, not a heading
            "#### Security\n- x",  # a deeper heading is not a release section
            "### Security fixes for the docs page\n- x",  # not the whole line
            "- docs: put security first\n### Documentation",
            None,
        ],
    )
    def test_no_security_section_is_found(self, body):
        assert update_check._security_tags_from([_release("v3.8.0", body)]) == ()

    def test_a_reply_that_is_not_a_list_is_unknown(self):
        assert update_check._security_tags_from({"message": "API rate limit exceeded"}) is None


class TestAFailedListLeavesTheRestAlone:
    def _run(self, client, coro_name, running="3.7.0"):
        with (
            patch.dict("os.environ", {"CASHPILOT_VERSION": running}, clear=False),
            patch("app.update_check.httpx.AsyncClient", return_value=client),
        ):
            return asyncio.run(getattr(update_check, coro_name)(force=True))

    @pytest.mark.parametrize(
        "failure",
        [
            httpx.ConnectError("no route to host"),
            _reply(update_check.RELEASES_URL, {"message": "API rate limit exceeded"}, status=403),
            _reply(update_check.RELEASES_URL, {"not": "a list"}),
        ],
    )
    def test_the_newest_release_still_updates_and_nothing_claims_a_security_fix(self, failure):
        assert self._run(_client(_reply(update_check.LATEST_URL, {"tag_name": "v3.8.0"})), "refresh") == "v3.8.0"
        assert self._run(_client(failure), "refresh_security") is None  # never raises
        with patch.dict("os.environ", {"CASHPILOT_VERSION": "3.7.0"}, clear=False):
            state = update_check.state()
        assert state["known"] is True
        assert state["latest"] == "v3.8.0"
        assert state["behind"] is True
        assert state["security"] is False

    def test_a_failure_after_a_success_keeps_what_was_known(self):
        ok = _reply(update_check.RELEASES_URL, [_release("v3.8.0", SECURITY_NOTES)])
        assert self._run(_client(ok), "refresh_security") == ("v3.8.0",)
        assert self._run(_client(httpx.ConnectError("offline")), "refresh_security") == ("v3.8.0",)

    def test_the_list_is_asked_once_a_day_and_retried_an_hour_after_a_failure(self):
        now = [1_000_000.0]
        url = update_check.RELEASES_URL
        client = _client(httpx.ConnectError("offline"), _reply(url, []), _reply(url, []))
        with (
            patch("app.update_check.httpx.AsyncClient", return_value=client),
            patch("app.update_check.time.time", lambda: now[0]),
        ):
            asyncio.run(update_check.refresh_security())
            now[0] += update_check.RETRY_AFTER_FAILURE_SECONDS - 1
            asyncio.run(update_check.refresh_security())
            assert client.get.await_count == 1
            now[0] += 1
            assert asyncio.run(update_check.refresh_security()) == ()
            now[0] += update_check.CHECK_INTERVAL_SECONDS - 1
            asyncio.run(update_check.refresh_security())
            assert client.get.await_count == 2, "a working install asked for the list more than once a day"

    def test_off_fetches_nothing(self):
        client = _client()
        with (
            patch.dict("os.environ", {"CASHPILOT_UPDATE_CHECK": "off"}, clear=False),
            patch("app.update_check.httpx.AsyncClient", return_value=client),
        ):
            assert asyncio.run(update_check.refresh_security(force=True)) is None
        assert client.get.await_count == 0

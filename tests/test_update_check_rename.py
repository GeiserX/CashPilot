"""The update check keeps finding CashPilot releases across a repository rename,
and refuses an answer that belongs to another repository.

GitHub answers the old repository name with a 301 to
``https://api.github.com/repositories/<id>/...``, and httpx does not follow
redirects by default. Asking by the numeric repository ID survives both a
rename and a later repository created under the old name, while checking the
repository URLs in each release object ensures an answer from another
repository is never offered as an update.
"""

from __future__ import annotations

import asyncio
from unittest.mock import patch

import httpx
import pytest

from app import update_check


@pytest.fixture(autouse=True)
def _clean():
    update_check._reset_for_tests()
    yield
    update_check._reset_for_tests()


def _release(repo: str, tag: str, *, body: str = "### Fixes\n\n- fix\n", release_id: int = 1) -> dict:
    return {
        "tag_name": tag,
        "html_url": f"https://github.com/{repo}/releases/tag/{tag}",
        "url": f"https://api.github.com/repos/{repo}/releases/{release_id}",
        "body": body,
        "draft": False,
        "prerelease": False,
    }


def _transport_by_id(repo_id: int, latest_payload: dict, list_payload: list[dict]):
    """Mock GitHub after a rename: /repositories/<id>/... answers 200, /repos/... answers 301."""

    def handler(request: httpx.Request) -> httpx.Response:
        if request.url.path == f"/repositories/{repo_id}/releases/latest":
            return httpx.Response(200, json=latest_payload, request=request)
        if request.url.path == f"/repositories/{repo_id}/releases":
            return httpx.Response(200, json=list_payload, request=request)
        return httpx.Response(
            301,
            headers={"location": f"https://api.github.com/repositories/{repo_id}/releases/latest"},
            request=request,
        )

    return httpx.MockTransport(handler)


class TestSurvivesRepositoryRename:
    @pytest.mark.parametrize("repo", ["GeiserX/CashPilot", "GeiserX/CashPilot-Club"])
    def test_latest_and_security_work_with_old_and_new_repo_name(self, repo):
        latest = _release(repo, "v3.7.7")
        releases = [_release(repo, "v3.7.7", body="### Security\n\n- fix\n")]
        client = httpx.AsyncClient(transport=_transport_by_id(1191597368, latest, releases))
        with (
            patch.dict("os.environ", {"CASHPILOT_VERSION": "3.7.6"}, clear=False),
            patch("app.update_check.httpx.AsyncClient", return_value=client),
        ):
            assert asyncio.run(update_check.refresh(force=True)) == "v3.7.7"
            # AsyncClient was closed by the first `async with`, supply a fresh one for the list call.
        client2 = httpx.AsyncClient(transport=_transport_by_id(1191597368, latest, releases))
        with (
            patch.dict("os.environ", {"CASHPILOT_VERSION": "3.7.6"}, clear=False),
            patch("app.update_check.httpx.AsyncClient", return_value=client2),
        ):
            assert asyncio.run(update_check.refresh_security(force=True)) == ("v3.7.7",)

    def test_android_check_uses_its_numeric_repository_id(self):
        latest = _release("GeiserX/CashPilot-android", "v1.4.0")
        client = httpx.AsyncClient(transport=_transport_by_id(1197141839, latest, []))
        with patch("app.update_check.httpx.AsyncClient", return_value=client):
            assert asyncio.run(update_check.refresh_android(force=True)) == "v1.4.0"


class TestRefusesWrongRepository:
    @pytest.mark.parametrize(
        "payload",
        [
            _release("OtherOwner/CashPilot", "v9.9.9"),
            _release("GeiserX/CashPilot-evil", "v9.9.9"),
            _release("GeiserX/CashPilot-Club2", "v9.9.9"),
            _release("GeiserX/CashPilot-android", "v9.9.9"),
            {"tag_name": "v9.9.9"},
            {
                "tag_name": "v9.9.9",
                "html_url": "https://github.com/GeiserX/CashPilot/releases/tag/v9.9.9",
                "url": "https://api.github.com/repos/OtherOwner/CashPilot/releases/1",
            },
            {
                "tag_name": "v9.9.9",
                "html_url": "https://evil.example/GeiserX/CashPilot/releases/tag/v9.9.9",
                "url": "https://api.github.com/repos/GeiserX/CashPilot/releases/1",
            },
        ],
    )
    def test_refresh_refuses_answer_from_another_repository(self, payload):
        client = httpx.AsyncClient(
            transport=httpx.MockTransport(lambda req: httpx.Response(200, json=payload, request=req))
        )
        with patch("app.update_check.httpx.AsyncClient", return_value=client):
            assert asyncio.run(update_check.refresh(force=True)) is None
        assert update_check.state("3.7.6")["latest"] is None

    @pytest.mark.parametrize(
        "payload",
        [
            _release("GeiserX/CashPilot", "v9.9.9"),
            _release("OtherOwner/CashPilot-android", "v9.9.9"),
            {"tag_name": "v9.9.9"},
        ],
    )
    def test_refresh_android_refuses_answer_from_another_repository(self, payload):
        client = httpx.AsyncClient(
            transport=httpx.MockTransport(lambda req: httpx.Response(200, json=payload, request=req))
        )
        with patch("app.update_check.httpx.AsyncClient", return_value=client):
            assert asyncio.run(update_check.refresh_android(force=True)) is None
        assert update_check.android_latest() is None

    def test_refresh_security_refuses_list_from_another_repository(self):
        payload = [_release("OtherOwner/CashPilot", "v9.9.9", body="### Security\n\n- fix\n")]
        client = httpx.AsyncClient(
            transport=httpx.MockTransport(lambda req: httpx.Response(200, json=payload, request=req))
        )
        with (
            patch.dict("os.environ", {"CASHPILOT_VERSION": "3.7.6"}, clear=False),
            patch("app.update_check.httpx.AsyncClient", return_value=client),
        ):
            assert asyncio.run(update_check.refresh_security(force=True)) is None
        assert update_check.state("3.7.6")["security"] is False

    def test_next_page_link_to_another_repository_id_is_not_followed(self):
        seen: list[str] = []

        def handler(request: httpx.Request) -> httpx.Response:
            seen.append(str(request.url))
            return httpx.Response(
                200,
                json=[_release("GeiserX/CashPilot-Club", "v3.8.0")],
                headers={"Link": '<https://api.github.com/repositories/999/releases?page=2>; rel="next"'},
                request=request,
            )

        client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
        with (
            patch.dict("os.environ", {"CASHPILOT_VERSION": "3.7.6"}, clear=False),
            patch("app.update_check.httpx.AsyncClient", return_value=client),
        ):
            assert asyncio.run(update_check.refresh_security(force=True)) == ()
        assert len(seen) == 1

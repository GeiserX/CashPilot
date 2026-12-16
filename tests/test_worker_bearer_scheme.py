"""The worker reads the Bearer scheme in any case, like the UI (F70 review).

RFC 7235 makes the scheme case-insensitive. The UI's checks used app.bearer,
but the worker's own inbound checks still compared the whole header against
f"Bearer {key}", so "bearer KEY" was refused on the worker alone. The token
itself is still compared exactly.
"""

from __future__ import annotations

import os
from contextlib import asynccontextmanager
from unittest.mock import patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402
from fastapi import HTTPException  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402
from starlette.requests import Request  # noqa: E402

from app import worker_api  # noqa: E402

SHARED = "Shared-Fleet-Key"
OWN = "Own-Worker-Key"
SCHEMES = ["Bearer", "bearer", "BEARER", "bEaReR"]


def _request(header: str | None) -> Request:
    headers = [(b"authorization", header.encode())] if header is not None else []
    return Request({"type": "http", "method": "POST", "path": "/", "headers": headers})


def _verify(header: str | None) -> int:
    try:
        worker_api._verify_api_key(_request(header))
    except HTTPException as exc:
        return exc.status_code
    return 200


@pytest.fixture
def enrolled():
    with (
        patch.object(worker_api, "API_KEY", SHARED),
        patch.object(worker_api, "_worker_key", OWN),
        patch.object(worker_api, "_key_pending", False),
    ):
        yield


@pytest.fixture
def pending():
    with (
        patch.object(worker_api, "API_KEY", SHARED),
        patch.object(worker_api, "_worker_key", OWN),
        patch.object(worker_api, "_key_pending", True),
    ):
        yield


@pytest.fixture
def not_enrolled():
    with (
        patch.object(worker_api, "API_KEY", SHARED),
        patch.object(worker_api, "_worker_key", None),
        patch.object(worker_api, "_key_pending", False),
    ):
        yield


class TestTheActiveKey:
    @pytest.mark.parametrize("scheme", SCHEMES)
    def test_any_case_of_the_scheme_is_accepted(self, enrolled, scheme):
        assert _verify(f"{scheme} {OWN}") == 200

    @pytest.mark.parametrize("scheme", SCHEMES)
    def test_the_shared_key_before_enrolment_in_any_case(self, not_enrolled, scheme):
        assert _verify(f"{scheme} {SHARED}") == 200

    @pytest.mark.parametrize("token", [OWN.lower(), OWN.upper(), OWN + "x", ""])
    def test_the_token_is_still_exact(self, enrolled, token):
        assert _verify(f"bearer {token}") == 401

    def test_the_shared_key_is_refused_once_enrolled(self, enrolled):
        assert _verify(f"bearer {SHARED}") == 401

    @pytest.mark.parametrize("header", [None, "", OWN, f"Basic {OWN}", f"Bearer{OWN}"])
    def test_no_bearer_header_is_refused(self, enrolled, header):
        assert _verify(header) == 401

    @pytest.mark.parametrize("scheme", SCHEMES)
    def test_leading_whitespace_in_configured_key_matches_exactly(self, scheme):
        spaced = " abc"
        with (
            patch.object(worker_api, "API_KEY", spaced),
            patch.object(worker_api, "_worker_key", None),
            patch.object(worker_api, "_key_pending", False),
        ):
            assert _verify(f"{scheme} {spaced}") == 200
            assert _verify(f"{scheme} abc") == 401


class TestThePendingHandover:
    @pytest.mark.parametrize("scheme", SCHEMES)
    def test_both_keys_in_any_case(self, pending, scheme):
        assert _verify(f"{scheme} {OWN}") == 200
        assert _verify(f"{scheme} {SHARED}") == 200

    def test_the_shared_token_is_still_exact(self, pending):
        assert _verify(f"bearer {SHARED.lower()}") == 401


@asynccontextmanager
async def _noop(_app):
    yield


class TestTheSelfTest:
    def _ask(self, header: str, tmp_path):
        with (
            patch.object(worker_api.app.router, "lifespan_context", _noop),
            patch.object(worker_api, "SECURE_VM_OF", "box"),
            patch.object(worker_api, "SECURE_VM_ASK_DIR", tmp_path),
            TestClient(worker_api.app) as client,
        ):
            return client.post("/api/secure-vm/selftest", headers={"Authorization": header})

    @pytest.mark.parametrize("scheme", SCHEMES)
    def test_its_own_key_in_any_case(self, enrolled, scheme, tmp_path):
        res = self._ask(f"{scheme} {OWN}", tmp_path)
        assert res.status_code == 200, res.text
        assert (tmp_path / "selftest").exists()

    def test_its_own_token_is_still_exact(self, enrolled, tmp_path):
        assert self._ask(f"bearer {OWN.lower()}", tmp_path).status_code == 401

    def test_never_the_shared_key_even_in_another_case(self, pending, tmp_path):
        assert self._ask(f"bearer {SHARED}", tmp_path).status_code == 401
        assert self._ask(f"bearer {OWN}", tmp_path).status_code == 401
        assert not (tmp_path / "selftest").exists()

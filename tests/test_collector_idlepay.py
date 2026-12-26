"""Test the IdlePay collector against controlled replies of its dashboard API."""

import json
from copy import deepcopy
from pathlib import Path

import httpx
import pytest

from app import credential_test
from app.collectors import base, build_one

SLUG = "idlepay"
CONTRACT = json.loads((Path(__file__).parent / "fixtures/collectors/idlepay.json").read_text())
CSRF = "csrf-value-123"


def _dashboard(overview=None, *, login_status=200, login_body=None, overview_status=200, csrf=True):
    """A handler that answers like app.idlepay.io: sign-in page, login, overview."""

    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if request.method == "GET" and path == "/auth/login":
            headers = {"set-cookie": f"ipaycsrf={CSRF}; Path=/; Secure"} if csrf else {}
            return httpx.Response(200, text="<form id=authForm>", headers=headers)
        if request.method == "POST" and path == "/api/auth/login":
            if request.headers.get("X-CSRF-Token") != CSRF:
                return httpx.Response(400, json={"message": "missing csrf token in request header"})
            if login_status != 200:
                body = {"message": "Invalid email or password."} if login_body is None else login_body
                return httpx.Response(login_status, json=body)
            return httpx.Response(
                200, json={"redirect": "/"}, headers={"set-cookie": "_nnsid=session; Path=/; HttpOnly; Secure"}
            )
        if request.method == "GET" and path == "/api/overview":
            if overview_status != 200 or "_nnsid=session" not in request.headers.get("cookie", ""):
                return httpx.Response(
                    overview_status if overview_status != 200 else 401, json={"message": "Please sign in."}
                )
            if isinstance(overview, str):
                return httpx.Response(200, text=overview)
            return httpx.Response(200, json=CONTRACT["sample"] if overview is None else overview)
        return httpx.Response(404, json={"message": "Not Found"})

    return handler


@pytest.fixture
def read(monkeypatch):
    async def collect(handler, email="owner@example.com", password="Secret123"):
        collector, missing = build_one(SLUG, {f"{SLUG}_email": email, f"{SLUG}_password": password})
        assert collector is not None and not missing
        requests = []

        def record(request):
            requests.append(request)
            return handler(request)

        async with httpx.AsyncClient(transport=httpx.MockTransport(record)) as client:
            monkeypatch.setattr(collector, "_get_client", lambda **kwargs: client)
            result = await collector.collect()
        return result, requests

    return collect


@pytest.mark.asyncio
async def test_signs_in_with_the_csrf_cookie_and_reads_available_plus_estimated(read):
    result, requests = await read(_dashboard())

    assert result.error is None and result.warning is None
    assert result.platform == SLUG
    assert result.currency == "USD"
    assert result.balance == CONTRACT["parsed"]
    assert [(r.method, r.url.path) for r in requests] == [
        ("GET", "/auth/login"),
        ("POST", "/api/auth/login"),
        ("GET", "/api/overview"),
    ]
    login = requests[1]
    assert login.headers["X-CSRF-Token"] == CSRF
    assert json.loads(login.content) == {"email": "owner@example.com", "password": "Secret123"}


@pytest.mark.asyncio
async def test_micro_dollars_are_converted_once(read):
    overview = deepcopy(CONTRACT["sample"])
    overview["balance"] = {"available": 10_000_000, "estimated": 0, "paid": 25_000_000}
    result, _ = await read(_dashboard(overview))

    # The paid-out total is not part of the balance: only what is still on the account.
    assert result.error is None
    assert result.balance == 10.0


@pytest.mark.asyncio
async def test_a_rejected_password_is_an_auth_error(read):
    result, requests = await read(_dashboard(login_status=401))

    assert result.balance == 0.0
    assert result.error_kind == base.KIND_AUTH
    assert "email and password" in result.error
    assert [r.url.path for r in requests] == ["/auth/login", "/api/auth/login"]


@pytest.mark.asyncio
async def test_verification_check_on_login_is_a_shape_error_not_bad_credentials(read):
    result, requests = await read(
        _dashboard(
            login_status=400,
            login_body={"message": "Please complete the verification check and try again."},
        )
    )

    assert result.balance == 0.0
    assert result.error_kind == base.KIND_SHAPE
    assert result.error == (
        "IdlePay blocked the automatic sign-in with a verification check, "
        "so CashPilotClub can't read the balance. Your email and password are not the problem."
    )
    lower = result.error.lower()
    assert "credentials" not in lower
    assert "invalid" not in lower
    assert "wrong" not in lower
    assert credential_test.classify(result.error, result.error_kind) != credential_test.BAD_CREDENTIALS
    assert [r.url.path for r in requests] == ["/auth/login", "/api/auth/login"]


@pytest.mark.asyncio
async def test_a_403_on_login_is_not_an_auth_error(read):
    result, requests = await read(_dashboard(login_status=403, login_body={"message": "Forbidden"}))

    assert result.balance == 0.0
    assert result.error == "IdlePay refused the sign-in (HTTP 403)"
    assert result.error_kind != base.KIND_AUTH
    assert result.error_kind == base.KIND_SHAPE
    assert credential_test.classify(result.error, result.error_kind) != credential_test.BAD_CREDENTIALS
    assert [r.url.path for r in requests] == ["/auth/login", "/api/auth/login"]


@pytest.mark.asyncio
async def test_another_400_on_login_keeps_its_http_error(read):
    result, requests = await read(
        _dashboard(login_status=400, login_body={"message": "missing csrf token in request header"})
    )

    assert result.balance == 0.0
    assert result.error and "HTTPStatusError" in result.error and "400" in result.error
    assert result.error_kind is None
    assert [r.url.path for r in requests] == ["/auth/login", "/api/auth/login"]


@pytest.mark.asyncio
async def test_login_and_overview_send_origin_and_referer_headers(read):
    result, requests = await read(_dashboard())

    assert result.error is None
    login, overview = requests[1], requests[2]
    assert login.headers["Origin"] == "https://app.idlepay.io"
    assert login.headers["Referer"] == "https://app.idlepay.io/auth/login"
    assert overview.headers["Origin"] == "https://app.idlepay.io"
    assert overview.headers["Referer"] == "https://app.idlepay.io/"


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [401, 403])
async def test_a_refused_overview_after_login_is_not_an_auth_error(read, status):
    result, requests = await read(_dashboard(overview_status=status))

    assert result.balance == 0.0
    assert result.error == f"IdlePay refused the balance request (HTTP {status})"
    assert result.error_kind != base.KIND_AUTH
    assert result.error_kind == base.KIND_SHAPE
    assert credential_test.classify(result.error, result.error_kind) != credential_test.BAD_CREDENTIALS
    assert [r.url.path for r in requests] == ["/auth/login", "/api/auth/login", "/api/overview"]


@pytest.mark.asyncio
async def test_no_csrf_cookie_fails_loudly_instead_of_posting_without_one(read):
    result, requests = await read(_dashboard(csrf=False))

    assert result.error and "ipaycsrf" in result.error
    assert result.error_kind == base.KIND_SHAPE
    assert [r.url.path for r in requests] == ["/auth/login"]


@pytest.mark.asyncio
async def test_a_renamed_balance_field_is_an_error_not_a_zero(read):
    result, _ = await read(_dashboard({"wallet": {"available": 4250000}}))

    assert result.error and "balance.available" in result.error
    assert result.error_kind == base.KIND_SHAPE
    assert result.balance == 0.0


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "balance",
    [
        {"available": 4250000, "paid": 0},
        {"available": 4250000, "estimated": None, "paid": 0},
        {"available": None, "estimated": 500000, "paid": 0},
        {"available": 4250000, "estimated": "500000", "paid": 0},
    ],
    ids=["estimated-missing", "estimated-null", "available-null", "estimated-text"],
)
async def test_a_missing_or_null_balance_part_is_an_error_not_an_understated_balance(read, balance):
    result, _ = await read(_dashboard({"balance": balance, "min_payout": 10000000}))

    assert result.error and "/api/overview" in result.error
    assert result.error_kind == base.KIND_SHAPE
    assert result.balance == 0.0


@pytest.mark.asyncio
@pytest.mark.parametrize("overview", [[], "null", "<html>"], ids=["list", "null", "not-json"])
async def test_a_reply_that_is_not_an_object_is_a_shape_error(read, overview):
    result, _ = await read(_dashboard(overview))

    assert result.error and "/api/overview" in result.error
    assert result.error_kind == base.KIND_SHAPE
    assert result.balance == 0.0


@pytest.mark.asyncio
async def test_an_explicit_zero_estimate_is_a_valid_reading(read):
    result, _ = await read(_dashboard({"balance": {"available": 4250000, "estimated": 0, "paid": 0}}))

    assert result.error is None
    assert result.balance == 4.25


@pytest.mark.asyncio
async def test_missing_credentials_never_reach_the_network(monkeypatch):
    from app.collectors.idlepay import IdlePayCollector

    collector = IdlePayCollector(email=" ", password="")
    monkeypatch.setattr(collector, "_get_client", lambda **kwargs: pytest.fail("no request without credentials"))
    result = await collector.collect()
    assert result.error and "No credentials" in result.error

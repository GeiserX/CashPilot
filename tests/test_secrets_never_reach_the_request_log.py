"""No secret that travels in a request URL may reach the container log.

httpx logs every request at INFO with its full URL, and the root logger of both
containers is at INFO. The Telegram Bot API puts the bot token in the URL path,
so every alert sent to Telegram wrote ``https://api.telegram.org/bot<token>/...``
to ``docker logs cashpilot-ui``. The same line carries a webhook's path token, an
ntfy topic, ``user:password@`` and API keys in query strings.

These tests send real requests through httpx with a mocked transport, capture
what gets logged, and assert the fake secret is nowhere in it while the request
line itself is still logged.
"""

from __future__ import annotations

import asyncio
import logging
import os
import subprocess
import sys
from pathlib import Path
from unittest.mock import patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import httpx  # noqa: E402
import pytest  # noqa: E402

from app import log_redaction, network_stats, notify, onchain  # noqa: E402
from app.collectors import base, herominers, twominers  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]

# Obviously fake values, shaped like the real ones.
FAKE_BOT_TOKEN = "123456789:FAKE_TEST_TOKEN_not_a_real_bot_0000000"
FAKE_WEBHOOK_TOKEN = "fake-webhook-token-not-real-0000"
FAKE_NTFY_TOPIC = "fake-private-topic-not-real-0000"
FAKE_USERINFO = "fake-userinfo-not-real"
FAKE_API_KEY = "fake-api-key-not-real-0000"

_NOTIFY_ENV = {
    "CASHPILOT_NTFY_URL": "",
    "CASHPILOT_WEBHOOK_URL": "",
    "CASHPILOT_TELEGRAM_BOT_TOKEN": "",
    "CASHPILOT_TELEGRAM_CHAT_ID": "",
}


@pytest.fixture
def redacting():
    """The record factory as the containers install it, removed afterwards."""
    previous = logging.getLogRecordFactory()
    log_redaction.install()
    yield
    logging.setLogRecordFactory(previous)


class _MockedClient(httpx.AsyncClient):
    """A real httpx client, so httpx's own request logging runs, with no network."""

    def __init__(self, *args, **kwargs):
        kwargs["transport"] = httpx.MockTransport(lambda request: httpx.Response(200, json={"ok": True}))
        super().__init__(*args, **kwargs)


def _send_alert(caplog, **env) -> str:
    with (
        patch.dict(os.environ, {**_NOTIFY_ENV, **env}),
        patch.object(notify.httpx, "AsyncClient", _MockedClient),
        caplog.at_level(logging.DEBUG),
    ):
        delivered = asyncio.run(notify.send("Collector failed", "honeygain: timeout"))
    assert delivered == 1
    return caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("coin", "address"),
    [
        ("kaspa", "kaspa:qp5y3dq23g8nts03peqhvlq9xx4asd2mr84r22zqxqglkle7jf5qvrjsw5lkd"),
        ("pearl", "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu"),
        ("quantus", "qzjmcQVrYPcP4dUSCJuB7ASpoMbTqnphm2a9VwTbi45v1A3i6"),
    ],
)
async def test_herominers_request_logs_omit_the_payout_address(redacting, caplog, coin, address):
    endpoint = f"https://{coin}.herominers.com/api/stats_address"
    with caplog.at_level(logging.INFO, logger="httpx"):
        async with _MockedClient() as client:
            await client.get(endpoint, params={"address": address, "longpoll": "false"})

    assert address[6:] not in caplog.text
    assert f"{endpoint}?address=<redacted>&longpoll=false" in caplog.text


HEROMINERS_POOLS = [
    (herominers.HeroMinersKaspaCollector, "kaspa:qp5y3dq23g8nts03peqhvlq9xx4asd2mr84r22zqxqglkle7jf5qvrjsw5lkd"),
    (herominers.HeroMinersPearlCollector, "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu"),
    (herominers.HeroMinersQuantusCollector, "qzjmcQVrYPcP4dUSCJuB7ASpoMbTqnphm2a9VwTbi45v1A3i6"),
]


async def _herominers_answers(monkeypatch, collector, handler):
    async def no_sleep(_seconds):
        return None

    monkeypatch.setattr(base.asyncio, "sleep", no_sleep)
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        monkeypatch.setattr(collector, "_get_client", lambda **kwargs: client)
        return await collector.collect()


@pytest.mark.asyncio
@pytest.mark.parametrize("echo", ["{}", "Bad address={}", "GET%20{}%20failed"])
@pytest.mark.parametrize("change", [str, str.upper])
@pytest.mark.parametrize(("cls", "address"), HEROMINERS_POOLS)
async def test_herominers_502_that_echoes_the_address_leaks_it_nowhere(
    redacting, caplog, monkeypatch, cls, address, change, echo
):
    reason = echo.format(change(address)).encode()
    with caplog.at_level(logging.DEBUG):
        result = await _herominers_answers(
            monkeypatch, cls(address), lambda _: httpx.Response(502, extensions={"reason_phrase": reason})
        )

    assert result.error == "HeroMiners returned HTTP 502."
    assert result.error_kind == base.KIND_TRANSIENT
    assert {"httpx", "app.collectors.herominers"} <= {record.name for record in caplog.records}
    assert address[6:].lower() not in caplog.text.lower()


@pytest.mark.asyncio
@pytest.mark.parametrize(("cls", "address"), HEROMINERS_POOLS)
async def test_a_malformed_herominers_answer_leaks_the_address_nowhere(redacting, caplog, monkeypatch, cls, address):
    """The HTTP library quotes a malformed status line in its error."""

    def malformed(request):
        raise httpx.RemoteProtocolError(f"illegal status line: bytearray(b'{address}')", request=request)

    with caplog.at_level(logging.DEBUG):
        result = await _herominers_answers(monkeypatch, cls(address), malformed)

    assert result.error and "illegal status line" in result.error
    assert address[6:] not in result.error
    assert "HeroMiners collection failed" in caplog.text
    assert address[6:] not in caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize("change", [str, str.upper])
@pytest.mark.parametrize("line", ["HTTP/1.1 502 Unknown{}", "HTTP/1.1 502{}", "HTTP/1.1 502 qz{}Failed"])
@pytest.mark.parametrize(("cls", "address"), HEROMINERS_POOLS)
async def test_a_herominers_status_line_with_the_address_glued_to_it_leaks_it_nowhere(
    redacting, caplog, monkeypatch, cls, address, line, change
):
    """Sent over a real socket, so the HTTP library itself writes the log line and the error."""

    async def answer(reader, writer):
        await reader.readuntil(b"\r\n\r\n")
        writer.write(f"{line.format(change(address))}\r\nContent-Length: 0\r\n\r\n".encode())
        await writer.drain()
        writer.close()

    class ToLocalServer(httpx.AsyncHTTPTransport):
        async def handle_async_request(self, request):
            url = request.url.copy_with(scheme="http", host="127.0.0.1", port=port)
            return await super().handle_async_request(httpx.Request(request.method, url))

    collector = cls(address)
    server = await asyncio.start_server(answer, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    async with server, httpx.AsyncClient(transport=ToLocalServer()) as client:
        monkeypatch.setattr(collector, "_get_client", lambda **kwargs: client)
        with caplog.at_level(logging.INFO):
            result = await collector.collect()

    assert result.error and "502" in result.error
    assert "app.collectors.herominers" in {record.name for record in caplog.records}
    shown = (result.error + caplog.text).lower()
    # The start and the end are checked apart, so no part of the address may be left over.
    assert address[6:16].lower() not in shown
    assert address[-10:].lower() not in shown


@pytest.mark.parametrize(
    "line",
    [
        "pulled image sha256:" + "0123456789abcdef" * 4,
        "container " + "9f" * 32 + " started",
        "Unknown quiz prl1 kaspa: qz",
        "GET /api/services/herominers-prl qzip " + "word " * 20,
    ],
)
def test_a_line_without_a_herominers_address_stays_readable(line):
    assert log_redaction.redact(line) == line


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "address", ["bc1q4efd2vns8qwawg3nt4xxzs9053shh0q3x0tuu9", "1BoatSLRHtKNngkdXEeobR76b53LETtpyT"]
)
async def test_ocean_request_logs_omit_the_payout_address(redacting, caplog, address):
    """The OCEAN read is also where the expected-earnings hashrate comes from."""
    reason = f"Unknown {address.upper()}".encode()
    transport = httpx.MockTransport(lambda _: httpx.Response(200, json={}, extensions={"reason_phrase": reason}))
    with caplog.at_level(logging.INFO, logger="httpx"):
        async with httpx.AsyncClient(transport=transport) as client:
            await client.get(f"https://api.ocean.xyz/v1/statsnap/{address}")

    assert address.lower() not in caplog.text.lower()
    assert "https://api.ocean.xyz/v1/statsnap/<redacted>" in caplog.text


# Synthetic addresses of other coins with the shape of a Quantus address inside them.
QZ_TAIL = "qz" + "8gf2tvdw0s3jn54khce6mua7l" + "qpzry9x8gf2tvdw0s3jn54"
BITCOIN_WITH_QZ = "bc1qw508d6qej" + QZ_TAIL
MONERO_WITH_QZ = "4" + "A" * 45 + QZ_TAIL.replace("0", "9")


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("endpoint", "address"),
    [
        ("https://api.ocean.xyz/v1/statsnap/", BITCOIN_WITH_QZ),
        ("https://mempool.space/api/address/", BITCOIN_WITH_QZ),
        ("https://api.unminable.com/v4/address/", MONERO_WITH_QZ),
        # The path rule of unMineable ends at a colon.
        ("https://api.unminable.com/v4/address/", HEROMINERS_POOLS[0][1]),
        ("https://api.unminable.com/v4/address/", HEROMINERS_POOLS[1][1]),
        ("https://api.unminable.com/v4/address/", HEROMINERS_POOLS[2][1]),
    ],
)
async def test_no_part_of_an_address_is_left_when_two_rules_match_it(redacting, caplog, endpoint, address):
    reason = f"Unknown {address}".encode()
    transport = httpx.MockTransport(lambda _: httpx.Response(502, extensions={"reason_phrase": reason}))
    with caplog.at_level(logging.INFO, logger="httpx"):
        async with httpx.AsyncClient(transport=transport) as client:
            await client.get(f"{endpoint}{address}")

    assert f'{endpoint}<redacted> "HTTP/1.1 502 Unknown <redacted>"' in caplog.text


def test_an_ocean_path_without_an_address_stays_readable(redacting, caplog):
    line = 'HTTP Request: GET https://api.ocean.xyz/v1/blocks/1 "HTTP/1.1 200 OK" took 1.21s'
    with caplog.at_level(logging.INFO):
        logging.getLogger("httpx").info(line)
    assert line in caplog.text


@pytest.mark.asyncio
async def test_2miners_request_logs_omit_the_payout_address(redacting, caplog):
    address = "0x00109777bdc6d6a658097ed6b6167569ee1f4ec1"
    endpoint = "https://etc.2miners.com/api/accounts"
    with caplog.at_level(logging.INFO, logger="httpx"):
        async with _MockedClient() as client:
            await client.get(f"{endpoint}/{address}")

    assert address not in caplog.text
    assert f"{endpoint}/<redacted>" in caplog.text


@pytest.mark.asyncio
async def test_2miners_refusal_keeps_the_payout_address_out_of_logs_and_alerts(redacting, caplog, monkeypatch):
    address = "0x" + "ab" * 20
    echoed_address = "0x" + address[2:].upper()
    reason = f"Refused account {echoed_address}".encode()
    transport = httpx.MockTransport(lambda _: httpx.Response(403, extensions={"reason_phrase": reason}))
    collector = twominers.TwoMinersETCCollector(address)

    with caplog.at_level(logging.INFO):
        async with httpx.AsyncClient(transport=transport) as client:
            monkeypatch.setattr(collector, "_get_client", lambda **kwargs: client)
            result = await collector.collect()

    assert result.error_kind == base.KIND_TRANSIENT
    assert result.error and "HTTP 403" in result.error
    assert address not in result.error.lower()
    assert address not in caplog.text.lower()
    assert "https://etc.2miners.com/api/accounts/<redacted>" in caplog.text


FAKE_NODE_TOKEN = "fake-node-access-token-not-real-0000"
ONCHAIN_BTC = "bc1q0pp74ghs25vpn2ah6auz4vkehvzy8z8ddyzts7"
ONCHAIN_KAS = "kaspa:qz0efmwpt789garsw290g47865tz73pwdm3fufqxymchvun9u8tjxlc3ue4s5"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("chain", "address"),
    [("bitcoin", ONCHAIN_BTC), ("kaspa", ONCHAIN_KAS), ("ethereum", "0x" + "ab" * 20)],
)
@pytest.mark.parametrize(
    "override",
    [
        f"https://node.example/v3/{FAKE_NODE_TOKEN}",
        # endpoint() strips the trailing slash before the request is built.
        f"https://node.example/v3/{FAKE_NODE_TOKEN}/",
        # httpx lowercases the host, drops a default port and percent-encodes a space.
        f"https://Node.Example:443/v3/{FAKE_NODE_TOKEN} x",
    ],
)
async def test_a_token_in_an_onchain_endpoint_path_is_not_logged(
    redacting, caplog, monkeypatch, chain, address, override
):
    """CASHPILOT_ONCHAIN_URL_<CHAIN> may be a private node URL with its access token in the path."""
    sent = []

    def answer(request):
        sent.append(str(request.url))
        return httpx.Response(503)

    onchain.reset_state()
    monkeypatch.setenv(onchain.CHAINS[chain].endpoint_variable, override)
    with caplog.at_level(logging.INFO):
        async with httpx.AsyncClient(transport=httpx.MockTransport(answer)) as client:
            result = await onchain.balance(chain, address, client=client)
    onchain.reset_state()

    assert result["state"] == onchain.UNREACHABLE
    # The endpoint still works: the request went to the configured path.
    assert sent and FAKE_NODE_TOKEN in sent[0]
    assert "HTTP Request:" in caplog.text
    assert FAKE_NODE_TOKEN not in caplog.text
    assert "https://node.example/<redacted>" in caplog.text


@pytest.mark.asyncio
async def test_a_token_in_the_bitcoin_endpoint_is_not_logged_by_the_network_stats_read(redacting, caplog, monkeypatch):
    """The expected-earnings read uses the same Bitcoin endpoint, so the same redaction must cover it."""
    sent = []

    def answer(request):
        sent.append(str(request.url))
        return httpx.Response(503)

    network_stats.reset_state()
    monkeypatch.setenv("CASHPILOT_ONCHAIN_URL_BITCOIN", f"https://node.example/v3/{FAKE_NODE_TOKEN}")
    with caplog.at_level(logging.INFO):
        async with httpx.AsyncClient(transport=httpx.MockTransport(answer)) as client:
            result = await network_stats.bitcoin(client=client)
    network_stats.reset_state()

    assert result["state"] == network_stats.UNREACHABLE
    assert sent and FAKE_NODE_TOKEN in sent[0]
    assert "HTTP Request:" in caplog.text
    assert FAKE_NODE_TOKEN not in caplog.text
    assert "https://node.example/<redacted>/v1/mining/hashrate/3d" in caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("path", "address", "echoed"),
    [
        ("/api/address/{}", ONCHAIN_BTC, ONCHAIN_BTC.upper()),
        ("/addresses/{}/balance", ONCHAIN_KAS, ONCHAIN_KAS),
        ("/addresses/{}/balance", ONCHAIN_KAS.replace(":", "%3A"), ONCHAIN_KAS),
        ("/addresses/{}/balance", ONCHAIN_KAS, ONCHAIN_KAS.replace(":", "%3a")),
    ],
)
async def test_an_onchain_address_echoed_in_the_reason_phrase_is_not_logged(redacting, caplog, path, address, echoed):
    reason = f"Refused address {echoed}".encode()
    transport = httpx.MockTransport(lambda _: httpx.Response(403, extensions={"reason_phrase": reason}))
    with caplog.at_level(logging.INFO, logger="httpx"):
        async with httpx.AsyncClient(transport=transport) as client:
            await client.get(f"https://node.local{path.format(address)}")

    payload = ONCHAIN_KAS[6:] if "kaspa" in address else address
    assert payload.lower() not in caplog.text.lower()
    assert f"https://node.local{path.format('<redacted>')}" in caplog.text
    assert 'Refused address <redacted>"' in caplog.text


@pytest.mark.asyncio
@pytest.mark.parametrize("address", ["0x" + "cd" * 20, "4" + "B" * 94])
async def test_unmineable_request_logs_omit_the_payout_address(redacting, caplog, address):
    endpoint = "https://api.unminable.com/v4/address"
    with caplog.at_level(logging.INFO, logger="httpx"):
        async with _MockedClient() as client:
            await client.get(f"{endpoint}/{address}", params={"coin": "SHIB"})

    assert address not in caplog.text
    assert f"{endpoint}/<redacted>?coin=SHIB" in caplog.text


@pytest.mark.asyncio
async def test_axeos_request_logs_omit_the_lan_address_and_reason(redacting, caplog):
    transport = httpx.MockTransport(
        lambda _: httpx.Response(200, extensions={"reason_phrase": b"fixture-ssid 192.168.1.50"})
    )
    with caplog.at_level(logging.INFO, logger="httpx"):
        async with httpx.AsyncClient(transport=transport) as client:
            await client.get("http://192.168.1.50:8080/api/system/info")

    assert "192.168.1.50" not in caplog.text
    assert "fixture-ssid" not in caplog.text
    assert 'http://<redacted>/api/system/info "HTTP/1.1 200"' in caplog.text


class TestNotifierRequests:
    def test_the_telegram_bot_token_is_not_logged(self, redacting, caplog):
        log = _send_alert(caplog, CASHPILOT_TELEGRAM_BOT_TOKEN=FAKE_BOT_TOKEN, CASHPILOT_TELEGRAM_CHAT_ID="42")
        assert FAKE_BOT_TOKEN not in log
        assert "FAKE_TEST_TOKEN" not in log
        # The request is still logged, so you can see the alert went out.
        assert "HTTP Request: POST https://api.telegram.org/bot<redacted>/sendMessage" in log

    def test_a_bot_token_of_any_shape_is_not_logged(self, redacting, caplog):
        """The configured value is redacted even when it does not look like a token."""
        odd = "fake-odd-shaped-bot-token"
        log = _send_alert(caplog, CASHPILOT_TELEGRAM_BOT_TOKEN=odd, CASHPILOT_TELEGRAM_CHAT_ID="42")
        assert odd not in log
        assert "HTTP Request: POST https://api.telegram.org/bot<redacted>/sendMessage" in log

    def test_the_webhook_path_token_is_not_logged(self, redacting, caplog):
        url = f"https://discord.example/api/webhooks/1234/{FAKE_WEBHOOK_TOKEN}"
        log = _send_alert(caplog, CASHPILOT_WEBHOOK_URL=url)
        assert FAKE_WEBHOOK_TOKEN not in log
        assert "HTTP Request: POST https://discord.example/<redacted>" in log

    def test_the_ntfy_topic_and_its_password_are_not_logged(self, redacting, caplog):
        url = f"https://alerts:{FAKE_USERINFO}@ntfy.example/{FAKE_NTFY_TOPIC}"
        log = _send_alert(caplog, CASHPILOT_NTFY_URL=url)
        assert FAKE_NTFY_TOPIC not in log
        assert FAKE_USERINFO not in log
        assert "ntfy.example/<redacted>" in log

    def test_a_webhook_token_in_the_query_is_not_logged(self, redacting, caplog):
        url = f"https://hooks.example/notify?token={FAKE_WEBHOOK_TOKEN}"
        log = _send_alert(caplog, CASHPILOT_WEBHOOK_URL=url)
        assert FAKE_WEBHOOK_TOKEN not in log
        assert "HTTP Request: POST https://hooks.example/<redacted>" in log

    @pytest.mark.parametrize(
        ("env", "url", "logged_host", "secrets"),
        [
            # httpx lowercases the host in its log line.
            (
                "CASHPILOT_WEBHOOK_URL",
                f"https://Hooks.Example/T0/B0/{FAKE_WEBHOOK_TOKEN}",
                "hooks.example",
                [FAKE_WEBHOOK_TOKEN],
            ),
            # ... drops an explicit default port ...
            ("CASHPILOT_NTFY_URL", f"https://ntfy.example:443/{FAKE_NTFY_TOPIC}", "ntfy.example", [FAKE_NTFY_TOPIC]),
            # ... and percent-encodes a space in the path or the query.
            ("CASHPILOT_NTFY_URL", f"https://ntfy.example/{FAKE_NTFY_TOPIC} x", "ntfy.example", [FAKE_NTFY_TOPIC]),
            (
                "CASHPILOT_WEBHOOK_URL",
                f"https://hooks.example/a/{FAKE_WEBHOOK_TOKEN}?x=1&y=fake words",
                "hooks.example",
                [FAKE_WEBHOOK_TOKEN, "fake%20words"],
            ),
        ],
    )
    def test_a_url_httpx_normalizes_is_still_redacted(self, redacting, caplog, env, url, logged_host, secrets):
        log = _send_alert(caplog, **{env: url})
        for secret in secrets:
            assert secret not in log
        assert f"HTTP Request: POST https://{logged_host}/<redacted>" in log


class TestAnyClientRequest:
    """Collectors and the worker log through the same httpx and urllib3 loggers."""

    def test_an_api_key_in_a_collector_query_string_is_not_logged(self, redacting, caplog):
        async def go():
            async with _MockedClient() as client:
                await client.get("https://earn.example/api/balance", params={"api_key": FAKE_API_KEY})

        with caplog.at_level(logging.DEBUG):
            asyncio.run(go())
        assert FAKE_API_KEY not in caplog.text
        assert "https://earn.example/api/balance?api_key=<redacted>" in caplog.text

    @pytest.mark.parametrize("logger_name", ["httpcore.http11", "urllib3.connectionpool", "app.worker_api"])
    def test_other_loggers_are_covered_too(self, redacting, caplog, logger_name):
        with caplog.at_level(logging.DEBUG):
            logging.getLogger(logger_name).warning(
                "GET %s failed", f"https://user:{FAKE_USERINFO}@ui.example/bot{FAKE_BOT_TOKEN}/x"
            )
        assert FAKE_USERINFO not in caplog.text
        assert FAKE_BOT_TOKEN not in caplog.text
        assert "https://<redacted>@ui.example/bot<redacted>/x" in caplog.text

    @pytest.mark.parametrize(
        "url",
        [
            "https://ui.example?next=a@b",
            "https://ui.example#section@top",
            "https://ui.example/people/a@b",
        ],
    )
    def test_an_at_sign_after_the_host_is_not_userinfo(self, redacting, caplog, url):
        with caplog.at_level(logging.INFO):
            logging.getLogger("httpx").info("HTTP Request: GET %s", url)
        assert url in caplog.text

    def test_a_traceback_is_redacted(self, redacting, caplog):
        with caplog.at_level(logging.DEBUG):
            try:
                raise httpx.ConnectError(f"cannot reach https://api.telegram.org/bot{FAKE_BOT_TOKEN}/sendMessage")
            except httpx.ConnectError:
                logging.getLogger("app.notify").exception("send failed")
        assert FAKE_BOT_TOKEN not in caplog.text
        assert "ConnectError" in caplog.text

    def test_a_secret_inside_the_printed_stack_is_redacted(self, redacting, caplog):
        record = logging.getLogRecordFactory()(
            "app.notify",
            logging.WARNING,
            __file__,
            1,
            "slow send",
            (),
            None,
            "f",
            f'Stack (most recent call last):\n  url = "https://api.telegram.org/bot{FAKE_BOT_TOKEN}/sendMessage"',
        )
        assert FAKE_BOT_TOKEN not in record.stack_info
        assert "bot<redacted>/sendMessage" in record.stack_info

    @pytest.mark.parametrize(
        ("path", "address"),
        [
            ("/api/address/{}", "bc1q0pp74ghs25vpn2ah6auz4vkehvzy8z8ddyzts7"),
            ("/api/address/{}", "bc1sw50qgdz25j"),
            ("/addresses/{}/balance", "kaspa:qz0efmwpt789garsw290g47865tz73pwdm3fufqxymchvun9u8tjxlc3ue4s5"),
        ],
    )
    def test_onchain_addresses_are_redacted_on_public_or_local_explorers(self, redacting, caplog, path, address):
        with caplog.at_level(logging.INFO):
            logging.getLogger("httpx").info("HTTP Request: GET %s", f"http://node.local{path.format(address)}")
        assert address not in caplog.text
        assert f"http://node.local{path.format('<redacted>')}" in caplog.text

    def test_an_ordinary_line_is_left_alone(self, redacting, caplog):
        with caplog.at_level(logging.INFO):
            logging.getLogger("httpx").info(
                'HTTP Request: %s %s "%s %d %s"',
                "GET",
                "https://api.honeygain.example/v2/earnings",
                "HTTP/1.1",
                200,
                "OK",
            )
        assert 'HTTP Request: GET https://api.honeygain.example/v2/earnings "HTTP/1.1 200 OK"' in caplog.text

    def test_a_broken_log_call_does_not_raise_in_the_caller(self, redacting):
        """A bad format string is the handler's to report; making the record must not raise."""
        record = logging.getLogRecordFactory()("x", logging.INFO, __file__, 1, "%s %s", ("only one arg",), None)
        assert record.msg == "%s %s"

    def test_a_broken_log_call_does_not_print_its_secret_on_stderr(self, redacting, capsys):
        """logging reports a bad format string on stderr, with the message and the arguments."""
        url = httpx.URL(f"https://api.telegram.org/bot{FAKE_BOT_TOKEN}/sendMessage")
        handler = logging.StreamHandler()
        logger = logging.getLogger("app.broken-call")
        logger.addHandler(handler)
        logger.propagate = False  # pytest's own handler raises on a broken call
        try:
            logger.warning("%s %s", f"bot{FAKE_BOT_TOKEN}")
            logger.warning("%d", url)
            logger.warning("%(a)s %(b)s", {"a": f"bot{FAKE_BOT_TOKEN}"})
        finally:
            logger.removeHandler(handler)
            logger.propagate = True
        err = capsys.readouterr().err
        assert err.count("--- Logging error ---") == 3, "the broken calls are still reported"
        assert FAKE_BOT_TOKEN not in err


@pytest.mark.parametrize("module", ["app.main", "app.worker_api"])
def test_both_containers_install_it(module, tmp_path):
    """Each image's entry module installs the redaction when it is imported."""
    code = (
        f"import logging, {module}\n"
        "logging.getLogger('httpx').info('HTTP Request: POST %s', "
        f"'https://api.telegram.org/bot{FAKE_BOT_TOKEN}/sendMessage')\n"
    )
    env = {**os.environ, "CASHPILOT_DATA_DIR": str(tmp_path), "CASHPILOT_API_KEY": "test-fleet-key"}
    result = subprocess.run(
        [sys.executable, "-c", code], cwd=ROOT, env=env, capture_output=True, text=True, timeout=120
    )
    assert result.returncode == 0, result.stderr
    assert "HTTP Request: POST https://api.telegram.org/bot<redacted>/sendMessage" in result.stderr
    assert FAKE_BOT_TOKEN not in result.stderr + result.stdout

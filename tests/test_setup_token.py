"""Tests for the first-run setup-token gate (app/setup_token.py + app/deps)."""

from unittest.mock import MagicMock, patch

import pytest
from fastapi import HTTPException
from starlette.datastructures import Headers

from app import deps, setup_token


def _req(host="127.0.0.1", xff=None, query=None, headers=None):
    """A minimal fake Request. ``xff``: one X-Forwarded-For line, or a list of them."""
    req = MagicMock()
    if host is None:
        req.client = None
    else:
        req.client.host = host
    lines = [xff] if isinstance(xff, str) else xff or []
    req.headers = Headers(
        raw=[(k.encode(), v.encode()) for k, v in [("x-forwarded-for", x) for x in lines] + [*(headers or {}).items()]]
    )
    req.query_params = query or {}
    return req


class TestSetupTokenModule:
    def test_verify_no_active_refuses_everything(self):
        # Fails closed (issue #721): no active token means nothing can match.
        setup_token.clear()
        assert setup_token.verify(None) is False
        assert setup_token.verify("whatever") is False

    def test_verify_active_requires_exact_match(self):
        setup_token.set_active("s3cret")
        assert setup_token.verify("s3cret") is True
        assert setup_token.verify("wrong") is False
        assert setup_token.verify(None) is False
        assert setup_token.verify("") is False

    def test_generate_is_unique_and_long(self):
        a, b = setup_token.generate(), setup_token.generate()
        assert a != b
        assert len(a) >= 20

    def test_set_active_empty_string_deactivates(self):
        setup_token.set_active("")
        assert setup_token.active() is None


class TestClientIp:
    def test_ignores_xff_without_trusted_proxy(self):
        with patch.object(deps, "_TRUST_PROXY", False):
            assert deps.client_ip(_req("10.0.0.1", xff="1.2.3.4")) == "10.0.0.1"

    def test_uses_rightmost_xff_with_trusted_proxy(self):
        # The trusted proxy appends the real peer on the right; a client can only
        # forge entries on the left, so the right-most value is authoritative.
        with patch.object(deps, "_TRUST_PROXY", True):
            req = _req("10.0.0.1", xff="9.9.9.9, 8.8.8.8, 203.0.113.5")
            assert deps.client_ip(req) == "203.0.113.5"

    def test_trusted_proxy_falls_back_to_peer_without_xff(self):
        with patch.object(deps, "_TRUST_PROXY", True):
            assert deps.client_ip(_req("10.0.0.1")) == "10.0.0.1"

    @pytest.mark.parametrize(
        ("lines", "want"),
        [
            # Caddy, Traefik and nginx $remote_addr send one entry; nginx
            # $proxy_add_x_forwarded_for adds one to the line it received.
            (["203.0.113.5"], "203.0.113.5"),
            (["192.168.1.9, 203.0.113.5"], "203.0.113.5"),
            # HAProxy forwardfor: its own line after the ones it received.
            (["192.168.1.9", "203.0.113.5"], "203.0.113.5"),
            (["192.168.1.9", "10.0.0.1", "203.0.113.5"], "203.0.113.5"),
            (["2001:db8::5"], "2001:db8::5"),
            # Proxies that add the port, and an IPv6 zone.
            (["192.168.1.9, 203.0.113.5:51234"], "203.0.113.5"),
            (["[2001:db8::5]"], "2001:db8::5"),
            (["192.168.1.9", "[2001:db8::5]:51234"], "2001:db8::5"),
            (["fe80::1%eth0"], "fe80::1"),
            # Not an address: kept as it is, never an earlier entry or the proxy.
            (["192.168.1.9, unknown"], "unknown"),
            (["192.168.1.9:port"], "192.168.1.9:port"),
            (["192.168.1.9, "], "unknown"),
            (["192.168.1.9", ""], "unknown"),
        ],
    )
    def test_the_entry_the_trusted_proxy_added_is_the_client(self, lines, want):
        with patch.object(deps, "_TRUST_PROXY", True):
            assert deps.client_ip(_req("172.18.0.2", xff=lines)) == want

    @pytest.mark.parametrize(
        ("lines", "allowed"),
        [
            (["192.168.1.20"], True),
            (["192.168.1.20:51234"], True),
            (["fe80::1%eth0"], True),
            (["8.8.8.8:51234"], False),
            (["192.168.1.9", "8.8.8.8"], False),
            (["unknown"], False),
        ],
    )
    def test_first_run_setup_needs_a_private_address(self, lines, allowed):
        with patch.object(deps, "_TRUST_PROXY", True):
            if allowed:
                deps._require_private_network(_req("172.18.0.2", xff=lines))
                return
            with pytest.raises(HTTPException) as ei:
                deps._require_private_network(_req("172.18.0.2", xff=lines))
        assert ei.value.status_code == 403

    def test_no_client_returns_none(self):
        with patch.object(deps, "_TRUST_PROXY", False):
            assert deps.client_ip(_req(host=None)) is None


class TestRequireFirstRunAccess:
    def test_blocks_when_token_active_and_missing(self):
        setup_token.set_active("tok")
        with patch.object(deps, "_TRUST_PROXY", False), pytest.raises(HTTPException) as ei:
            deps._require_first_run_access(_req("127.0.0.1"))
        assert ei.value.status_code == 403

    def test_allows_with_correct_token_arg(self):
        setup_token.set_active("tok")
        with patch.object(deps, "_TRUST_PROXY", False):
            assert deps._require_first_run_access(_req("127.0.0.1"), "tok") is None

    def test_query_param_token_is_rejected(self):
        # Query-param tokens are intentionally NOT accepted — a ?setup_token= URL
        # would leak the secret into proxy access logs / browser history. Even a
        # correct token in the query string must be refused.
        setup_token.set_active("tok")
        with patch.object(deps, "_TRUST_PROXY", False), pytest.raises(HTTPException) as ei:
            deps._require_first_run_access(_req("127.0.0.1", query={"setup_token": "tok"}))
        assert ei.value.status_code == 403

    def test_token_from_header(self):
        setup_token.set_active("tok")
        with patch.object(deps, "_TRUST_PROXY", False):
            assert deps._require_first_run_access(_req("127.0.0.1", headers={"x-setup-token": "tok"})) is None

    def test_public_ip_blocked_even_with_correct_token(self):
        # The network check runs first: a public client is refused regardless of token.
        setup_token.set_active("tok")
        with patch.object(deps, "_TRUST_PROXY", False), pytest.raises(HTTPException) as ei:
            deps._require_first_run_access(_req("8.8.8.8"), "tok")
        assert ei.value.status_code == 403

    def test_no_active_token_refuses_even_a_private_client(self):
        # Fails closed (issue #721): the network check alone never creates an owner.
        setup_token.clear()
        with patch.object(deps, "_TRUST_PROXY", False), pytest.raises(HTTPException) as ei:
            deps._require_first_run_access(_req("192.168.1.5"))
        assert ei.value.status_code == 403

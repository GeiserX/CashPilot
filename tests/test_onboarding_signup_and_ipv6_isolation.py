"""Tests for onboarding provider sign-up step and IPv6 ULA/link-local isolation checks."""

from __future__ import annotations

import errno
import json
from html import unescape
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

import pytest
from fastapi.testclient import TestClient
from jinja2 import ChoiceLoader, DictLoader, Environment, FileSystemLoader

from app import catalog, isolation_check, ratings, setup_token
from app.main import app
from app.routers import auth as auth_router

ROOT = Path(__file__).resolve().parents[1]


def _make_rating(grade_verdict: str) -> dict:
    rules = ratings.load_rules()
    keys = ratings.criteria_keys(rules)
    verdicts = dict.fromkeys(keys, grade_verdict)
    items = [
        {
            "text": "Cited fact.",
            "criterion": k,
            "kind": "terms",
            "source": "https://example.com/terms",
            "checked_on": "2026-11-04",
        }
        for k in keys
    ]
    return {
        "reviewed_on": "2026-11-04",
        "verdicts": verdicts,
        "notes": {},
        "cons": items if grade_verdict in ("fair", "poor") else [],
        "pros": items if grade_verdict == "good" else [],
    }


class TestOnboardingSignupProviders:
    def test_lists_providers_in_the_catalog_order_not_by_grade(self):
        """The sign-up step lists providers in the same order as the Catalog page.

        It used to sort by rating grade, so a low-graded service with priority 1
        sat below an unprioritised one graded A, unlike the Catalog page, the
        setup wizard and Desktop's first-run step.
        """
        services = [
            {
                "slug": "zeta-graded-a",
                "name": "Zeta",
                "category": "bandwidth",
                "status": "active",
                "website": "https://zeta.example.com",
                "referral": {"signup_url": "https://zeta.example.com/signup", "program": False},
                "rating": _make_rating("good"),
            },
            {
                "slug": "storage-graded-a",
                "name": "Alpha Storage",
                "category": "storage",
                "status": "active",
                "website": "https://alpha.example.com",
                "referral": {"signup_url": "https://alpha.example.com/signup", "program": False},
                "rating": _make_rating("good"),
            },
            {
                "slug": "first-graded-d",
                "name": "First",
                "category": "storage",
                "status": "active",
                "priority": 1,
                "website": "https://first.example.com",
                "referral": {
                    "code": "REF1",
                    "signup_url": "https://first.example.com/r/REF1",
                    "bonus": {"referee": "$5 bonus", "referrer": "25%"},
                },
                "rating": _make_rating("fair"),
            },
            {
                "slug": "beta-not-rated",
                "name": "beta",
                "category": "bandwidth",
                "status": "beta",
                "website": "https://beta.example.com",
                "referral": {"signup_url": "https://beta.example.com/signup", "program": False},
            },
            {
                "slug": "prohibited-svc",
                "name": "Prohibited",
                "category": "bandwidth",
                "status": "active",
                "website": "https://prohibited.example.com",
                "requirements": {"container_prohibited": True},
                "referral": {"signup_url": "https://prohibited.example.com/signup"},
                "rating": _make_rating("good"),
            },
            {
                "slug": "wallet-only-svc",
                "name": "WalletOnly",
                "category": "depin",
                "status": "active",
                "website": "https://wallet.example.com",
                "referral": {"account": False, "signup_url": "https://wallet.example.com"},
                "rating": _make_rating("good"),
            },
        ]

        with patch("app.catalog.get_services", return_value=services):
            result = auth_router.onboarding_signup_providers()

        # Priority first, then category, then name without case: the Catalog page order.
        assert [p["slug"] for p in result] == ["first-graded-d", "beta-not-rated", "zeta-graded-a", "storage-graded-a"]
        assert result[0]["grade"] == "D"
        assert result[0]["signup_url"] == "https://first.example.com/r/REF1"
        assert result[0]["referee_bonus"] == "$5 bonus"
        assert result[1]["grade"] == ""
        assert result[2]["grade"] == "A"
        assert result[3]["signup_url"] == "https://alpha.example.com/signup"

    def test_the_real_catalog_lists_in_the_catalog_page_order(self):
        slugs = [p["slug"] for p in auth_router.onboarding_signup_providers()]
        assert slugs, "the real catalog offers no sign-up provider"
        listed = set(slugs)
        page_order = [s["slug"] for s in sorted(catalog.get_services(), key=catalog.catalog_order_key)]
        assert slugs == [slug for slug in page_order if slug in listed]

    @pytest.mark.parametrize("has_translation", [True, False], ids=["translated", "english-fallback"])
    def test_onboarding_referee_bonus_uses_request_locale(self, monkeypatch, has_translation):
        monkeypatch.setattr("app.database.has_any_users", AsyncMock(return_value=False))
        key = "titan.referral.bonus.referee"
        english = catalog.get_service("titan")["referral"]["bonus"]["referee"]
        japanese_table = catalog._i18n_table("ja")
        japanese = japanese_table[key][0]
        assert japanese != english
        if not has_translation:
            monkeypatch.setitem(catalog._i18n_tables, "ja", {k: v for k, v in japanese_table.items() if k != key})

        response = TestClient(app).get("/onboarding", headers={"Accept-Language": "ja"}, follow_redirects=False)

        assert response.status_code == 200
        assert '<html lang="ja"' in response.text
        assert (japanese if has_translation else english) in unescape(response.text)

    def test_onboarding_template_renders_provider_bonus(self):
        env = Environment(
            loader=ChoiceLoader(
                [
                    DictLoader(
                        {
                            "_theme_prepaint.html": "",
                            "_language_picker.html": "",
                            "_i18n_scripts.html": "",
                        }
                    ),
                    FileSystemLoader(str(ROOT / "app" / "templates")),
                ]
            ),
            autoescape=True,
        )
        en = json.loads((ROOT / "app" / "i18n" / "en.json").read_text(encoding="utf-8"))

        def _t(key: str, **kwargs: object) -> str:
            text = en[key]
            for k, v in kwargs.items():
                text = text.replace("{" + k + "}", str(v))
            return text

        env.globals["t"] = _t
        env.globals["lang"] = lambda: "en"
        env.globals["lang_dir"] = lambda: "ltr"
        env.globals["theme_default"] = "classic"
        env.globals["csp_nonce"] = lambda _req: "nonce"
        env.globals["setup_token_marker"] = setup_token.LOG_MARKER

        tmpl = env.get_template("onboarding.html")
        providers = [
            {
                "slug": "honeygain",
                "name": "Honeygain",
                "category": "bandwidth",
                "grade": "B",
                "signup_url": "https://join.honeygain.com/CODE",
                "referee_bonus": "$3 welcome bonus",
                "code_entry": "",
            }
        ]
        html = tmpl.render(request=None, providers=providers)
        assert "Sign up for providers" in html
        assert "$3 welcome bonus" in html


class TestIPv6UlaAndLinkLocalIsolation:
    def _probe_ns(self) -> dict:
        ns: dict = {}
        exec(compile(isolation_check.PROBE_SCRIPT, "<probe>", "exec"), ns)  # noqa: S102
        return ns

    def test_ipv6_disabled_host_returns_no_ipv6_candidates(self):
        ns = self._probe_ns()
        # Only loopback ::1 present -> IPv6 disabled/not-applicable
        loopback_only = "00000000000000000000000000000001 01 80 10 80       lo\n"
        assert ns["ipv6_candidates"]("", "") == []
        assert ns["ipv6_candidates"](loopback_only, "nameserver 1.1.1.1\n") == []

    def test_discovers_ula_and_link_local_targets_when_ipv6_present(self):
        ns = self._probe_ns()
        if_inet6 = (
            "fd000000000000000000000000000010 02 40 00 80     eth0\n"
            "fe800000000000000000000000000001 02 40 20 80     eth0\n"
            "00000000000000000000000000000001 01 80 10 80       lo\n"
        )
        resolv = "nameserver fd00::53\nnameserver fe80::53%eth0\n"
        found = ns["ipv6_candidates"](if_inet6, resolv)
        hosts = {t["host"] for t in found}
        assert "fd00::1" in hosts
        assert "fd00::10" in hosts
        assert "fe80::1%eth0" in hosts
        assert "fd00::53" in hosts
        assert "fe80::53%eth0" in hosts
        assert all(t["ipv6"] is True for t in found)

    def test_probe_ipv6_reachability_handles_ipv6_disabled_gracefully(self):
        def disabled_connect(host, port, timeout):
            raise OSError(errno.EAFNOSUPPORT, "Address family not supported by protocol")

        res = isolation_check.probe_ipv6_reachability(connect_fn=disabled_connect)
        assert res["status"] == "not_applicable"
        assert res["reachable"] == []

    def test_probe_ipv6_reachability_reports_isolated_when_blocked(self):
        def blocked_connect(host, port, timeout):
            raise TimeoutError("timed out")

        res = isolation_check.probe_ipv6_reachability(
            isolation_check.ipv6_ula_link_local_targets(ula_hosts=["fd00::1"], link_local_hosts=["fe80::1%eth0"]),
            connect_fn=blocked_connect,
        )
        assert res["status"] == "isolated"
        assert res["reachable"] == []

    def test_probe_ipv6_reachability_reports_exposed_when_ula_or_link_local_answers(self):
        def open_ula(host, port, timeout):
            if host == "fd00::1" and port == 80:
                return MagicMock()
            raise TimeoutError("timed out")

        res = isolation_check.probe_ipv6_reachability(
            isolation_check.ipv6_ula_link_local_targets(ula_hosts=["fd00::1"], link_local_hosts=["fe80::1%eth0"]),
            connect_fn=open_ula,
        )
        assert res["status"] == "exposed"
        assert res["reachable"] == ["[fd00::1]:80"]

    def test_is_ipv6_ula_or_link_local(self):
        assert isolation_check.is_ipv6_ula_or_link_local("fd00::1") is True
        assert isolation_check.is_ipv6_ula_or_link_local("fc12:3456::1") is True
        assert isolation_check.is_ipv6_ula_or_link_local("fe80::1%eth0") is True
        assert isolation_check.is_ipv6_ula_or_link_local("2001:4860:4860::8888") is False
        assert isolation_check.is_ipv6_ula_or_link_local("192.168.1.1") is False


def test_onboarding_step_labels_count_all_four_steps():
    for path in sorted((ROOT / "app/i18n").glob("*.json")):
        messages = json.loads(path.read_text(encoding="utf-8"))
        for step in range(1, 5):
            entry = messages[f"onboarding.step{step}.aria"]
            label = entry if isinstance(entry, str) else entry["text"]
            # Some languages put the total before the ordinal.
            assert sorted(c for c in label if c.isdecimal()) == [str(step), "4"], (path.stem, label)

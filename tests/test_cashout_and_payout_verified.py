"""Tests for cash-out links, payout_verified schema/rendering, and check_referral_terms.py."""

from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path

import httpx
import pytest
from jinja2 import ChoiceLoader, DictLoader, Environment, FileSystemLoader

from app import catalog, ratings

ROOT = Path(__file__).resolve().parents[1]

_crt_spec = importlib.util.spec_from_file_location("check_referral_terms", ROOT / "scripts" / "check_referral_terms.py")
crt = importlib.util.module_from_spec(_crt_spec)
sys.modules["check_referral_terms"] = crt
_crt_spec.loader.exec_module(crt)

_grp_spec = importlib.util.spec_from_file_location(
    "generate_ratings_page", ROOT / "scripts" / "generate_ratings_page.py"
)
grp = importlib.util.module_from_spec(_grp_spec)
sys.modules["generate_ratings_page"] = grp
_grp_spec.loader.exec_module(grp)


class TestPayoutVerifiedValidation:
    @pytest.mark.parametrize(
        "value",
        [
            {"quarter": "2026-Q1", "method": "crypto"},
            {"quarter": "2026-Q4", "method": "fiat"},
            {"quarter": "2027-Q2", "method": "crypto"},
        ],
    )
    def test_valid_payout_verified(self, value):
        assert catalog.validate_payout_verified(value, "example.yml") == []

    @pytest.mark.parametrize(
        "bad",
        [
            "2026-Q4",
            None,
            {"quarter": "2026-Q4"},
            {"method": "crypto"},
            {"quarter": "2026-Q5", "method": "crypto"},
            {"quarter": "2026-11", "method": "crypto"},
            {"quarter": "2026-Q4", "method": "paypal"},
            {"quarter": "2026-Q4", "method": "crypto", "amount": "$20"},
            {"quarter": "2026-Q4", "method": "crypto", "tx_hash": "0xdeadbeef"},
            {"quarter": "2026-Q4", "method": "fiat", "usd": 15.5},
        ],
    )
    def test_rejects_invalid_or_sensitive_fields(self, bad):
        errors = catalog.validate_payout_verified(bad, "example.yml")
        assert errors, f"Expected validation error for {bad!r}"


class TestPayoutVerifiedRendering:
    def test_service_detail_renders_last_confirmed_payout(self):
        env = Environment(
            loader=ChoiceLoader(
                [
                    DictLoader({"base.html": "{% block content %}{% endblock %}"}),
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
        env.globals["csp_nonce"] = lambda _req: "test-nonce"

        tmpl = env.get_template("service_detail.html")
        svc = {
            "name": "ExampleNet",
            "slug": "examplenet",
            "category": "bandwidth",
            "status": "active",
            "description": "Test service",
            "payment": {"methods": ["crypto"], "minimum_payout": "$5", "frequency": "On request"},
            "payout_verified": {"quarter": "2026-Q4", "method": "crypto"},
            "platforms": ["docker"],
        }
        html = tmpl.render(service=svc, request=None)
        assert "Last confirmed payout" in html
        assert "2026-Q4 (crypto)" in html

    def test_service_detail_modal_shows_last_confirmed_payout(self):
        # The live detail view is the catalog modal renderServiceDetail builds;
        # service_detail.html has no route yet, so the modal must carry the row.
        app_js = (ROOT / "app" / "static" / "js" / "app.js").read_text(encoding="utf-8")
        modal = app_js.split("function renderServiceDetail", 1)[1].split("\n  function ", 1)[0]
        assert "svc.payout_verified" in modal
        assert "service_detail.payout_verified_label" in modal
        assert "service_detail.payout_method." in modal

    def test_ratings_page_renders_last_confirmed_payout(self):
        rules = ratings.load_rules()
        keys = ratings.criteria_keys(rules)
        verdicts = dict.fromkeys(keys, "good")
        pros = [
            {
                "text": "Good.",
                "criterion": k,
                "kind": "terms",
                "source": "https://example.com/terms",
                "checked_on": "2026-11-04",
            }
            for k in keys
        ]
        svc = {
            "slug": "examplenet",
            "name": "ExampleNet",
            "requirements": {},
            "payout_verified": {"quarter": "2026-Q4", "method": "fiat"},
            "rating": {"reviewed_on": "2026-11-04", "verdicts": verdicts, "notes": {}, "cons": [], "pros": pros},
        }
        r = ratings.for_service(svc, rules=rules)
        lines = "\n".join(grp._provider(svc, r))
        assert "**Last confirmed payout:** 2026-Q4 (fiat)." in lines


class TestCashOutGuideLinks:
    def test_app_js_and_payouts_html_target_cashpilot_club_anchors(self):
        app_js = (ROOT / "app" / "static" / "js" / "app.js").read_text(encoding="utf-8")
        payouts_html = (ROOT / "app" / "templates" / "payouts.html").read_text(encoding="utf-8")
        assert "https://cashpilot.club/cash-out/#token-" in app_js
        assert "https://cashpilot.club/cash-out/#token-" in payouts_html
        # Only the rows the deployed guide has (id="token-<lowercase>"): a
        # link to a missing anchor opens the page without reaching a row.
        for token in ("BTC", "GRASS", "KAS", "MYST", "SC", "STORJ", "XMR"):
            assert f"'{token}'" in app_js
            assert f"{token}: 1" in payouts_html
        for token in ("ETH", "SOL", "USDT", "USDC", "TON"):
            assert f"'{token}'" not in app_js.split("CASHOUT_TOKENS")[1].split("])")[0]
            assert f"{token}: 1" not in payouts_html


class TestCheckReferralTerms:
    def test_rate_limit_and_5xx_are_transient_not_gone(self):
        for code in (401, 403, 408, 429, 500, 502, 503):
            assert crt.classify_http_status(code) == crt.TRANSIENT
        assert crt.classify_http_status(404) == crt.GONE
        assert crt.classify_http_status(410) == crt.GONE
        assert crt.classify_http_status(200) == crt.OK
        assert crt.classify_http_status(302) == crt.TRANSIENT

    def test_detects_content_change_against_baseline(self):
        def handler(request: httpx.Request) -> httpx.Response:
            return httpx.Response(200, text="<html><body>New terms v2</body></html>")

        target = crt.Target(slug="demo", kind="terms", url="https://example.com/terms")
        old_digest = crt.content_digest("<html><body>Old terms v1</body></html>")
        baseline = {target.url: {"final_url": target.url, "digest": old_digest}}

        with httpx.Client(transport=httpx.MockTransport(handler)) as client:
            res = crt.check_target(client, target, baseline=baseline)

        assert res.status == crt.CHANGED
        assert "content hash changed" in res.detail

    def test_transient_429_does_not_fail_main(self, tmp_path):
        def handler(request: httpx.Request) -> httpx.Response:
            return httpx.Response(429, text="Too Many Requests")

        target = crt.Target(slug="demo", kind="referral_signup", url="https://example.com/signup?ref=abc")
        with httpx.Client(transport=httpx.MockTransport(handler)) as client:
            res = crt.check_target(client, target)

        assert res.status == crt.TRANSIENT
        report = crt.format_report([res])
        assert "1 transient/rate-limited" in report
        assert "non-failing" in report
        # An all-inconclusive run must not claim every URL is reachable.
        assert "are reachable with no detected removals or changes" not in report
        assert "inconclusive" in report

    def test_baseline_keeps_the_old_fingerprint_of_an_inconclusive_check(self):
        ok = crt.CheckResult(
            slug="demo",
            kind="terms",
            url="https://example.com/terms",
            status=crt.OK,
            http_status=200,
            final_url="https://example.com/terms",
            digest="new-digest",
            detail="",
        )
        limited = crt.CheckResult(
            slug="demo",
            kind="referral_signup",
            url="https://example.com/signup",
            status=crt.TRANSIENT,
            http_status=429,
            final_url="https://example.com/signup",
            digest="",
            detail="429",
        )
        previous = {
            "https://example.com/terms": {
                "slug": "demo",
                "kind": "terms",
                "final_url": "https://example.com/terms",
                "digest": "old-digest",
            },
            "https://example.com/signup": {
                "slug": "demo",
                "kind": "referral_signup",
                "final_url": "https://example.com/signup",
                "digest": "kept-digest",
            },
        }
        merged = crt.merge_baseline(previous, [ok, limited])
        assert merged["https://example.com/terms"]["digest"] == "new-digest"
        assert merged["https://example.com/signup"]["digest"] == "kept-digest"

    def test_a_run_without_its_baseline_says_so(self, tmp_path):
        # The cache that carries the baseline can expire between runs: a run
        # that finds none cannot see changes and must not read as all clear.
        out = tmp_path / "report.md"
        args = ["--services-dir", str(tmp_path), "--output", str(out)]
        crt.main([*args, "--baseline", str(tmp_path / "missing.json")])
        report = out.read_text(encoding="utf-8")
        assert "No baseline from an earlier run" in report
        assert "no detected removals or changes" not in report
        # An empty one (every check of the run that wrote it was inconclusive)
        # holds nothing to compare either.
        (tmp_path / "baseline.json").write_text("{}", encoding="utf-8")
        crt.main([*args, "--baseline", str(tmp_path / "baseline.json")])
        assert "No baseline from an earlier run" in out.read_text(encoding="utf-8")
        fingerprint = {"slug": "demo", "kind": "terms", "final_url": "https://example.com/t", "digest": "d"}
        (tmp_path / "baseline.json").write_text(json.dumps({"https://example.com/t": fingerprint}), encoding="utf-8")
        crt.main([*args, "--baseline", str(tmp_path / "baseline.json")])
        assert "No baseline" not in out.read_text(encoding="utf-8")

    def test_a_services_dir_that_does_not_exist_is_an_argument_error(self, tmp_path):
        import pytest

        with pytest.raises(SystemExit) as exc:
            crt.main(["--services-dir", str(tmp_path / "missing")])
        assert exc.value.code == 2

    def test_collect_targets_reads_real_catalog(self):
        targets = crt.collect_targets(ROOT / "services")
        assert len(targets) > 10
        assert any(t.kind == "referral_signup" for t in targets)
        assert any(t.kind == "terms" for t in targets)

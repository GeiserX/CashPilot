"""Offline checks for check_referral_terms.py."""

from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path

import httpx

ROOT = Path(__file__).resolve().parents[1]

_crt_spec = importlib.util.spec_from_file_location("check_referral_terms", ROOT / "scripts" / "check_referral_terms.py")
crt = importlib.util.module_from_spec(_crt_spec)
sys.modules["check_referral_terms"] = crt
_crt_spec.loader.exec_module(crt)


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

"""README service lists generated from the catalog (CashPilot-9q1).

"YAML is the single source of truth" is the rule this project is built on, and
the README service tables were the one place it was violated. They drifted: the
README kept publishing a per-IP device limit for weeks after the catalog dropped
it for being unsourced — the same wrong number, in the more visible place.

The tests that matter are the ones about what generation must NOT destroy: a
referral link is revenue, and a warning that a provider forbids the way
CashPilot runs it is the most consequential sentence in the file.
"""

from __future__ import annotations

import re
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import generate_readme_tables as gen  # noqa: E402  (a script, not a package module)

from app import catalog  # noqa: E402

README = ROOT / "README.md"
REFERRAL_HINT = re.compile(r"(ref|psr=|aff=|/i/|\?r=|code=)")
URL = re.compile(r"https://[^\s)\]]+")


def _referral_urls(text: str) -> set[str]:
    return {u for u in URL.findall(text) if REFERRAL_HINT.search(u)}


# A referral URL that left the README on purpose, mapped to the URL that took its
# place. Add an entry only when the provider moved us to a new referral link that
# is still ours. The guard below forgives the old URL only while its replacement
# is in the README, so an entry here can never hide a plain loss.
REPLACED_REFERRAL_URLS = {
    # ProxyBase Markets: the proxybase.xyz buyer console code replaced the
    # proxybase.org code, which earns nothing on proxybase.xyz.
    "https://proxybase.xyz?referral=nXzS3c6iTO": "https://proxybase.xyz/console?ref=cashpilot",
    # Teneo: the Expedition Hub referral replaced the old dashboard signup.
    "https://dashboard.teneo.pro/auth/signup?referralCode=CAqef": "https://hub.teneo.pro/signup?ref=PSA3BHPJ",
}


class TestTheReadmeCannotDriftFromTheCatalog:
    def test_the_checked_in_readme_is_up_to_date(self):
        """The whole point: this fails if someone edits the lists by hand."""
        current = README.read_text(encoding="utf-8")
        assert gen.render(current) == current, (
            "README service lists are out of date with the catalog. Run: python scripts/generate_readme_tables.py"
        )

    def test_generation_is_idempotent(self):
        once = gen.render(README.read_text(encoding="utf-8"))
        assert gen.render(once) == once

    def test_it_refuses_to_run_against_a_readme_without_markers(self):
        with pytest.raises(SystemExit, match="markers"):
            gen.render("# CashPilot\n\nNo markers here.\n")

    @pytest.mark.parametrize("indent", ["", " ", "   "])
    def test_it_refuses_a_line_that_starts_with_a_count_marker(self, indent):
        # GitHub renders such a line as raw HTML, so its links show as text.
        with pytest.raises(SystemExit, match="must not start with a count marker"):
            gen.render_counts(
                f"{indent}<!-- n:active -->1<!-- /n --> services. See [guide](x).\n", {"active": 1}, "README.md"
            )

    def test_a_marker_indented_as_code_is_allowed(self):
        # Four spaces make an indented code block, not an HTML block.
        assert (
            gen.render_counts("    <!-- n:active -->0<!-- /n -->\n", {"active": 1}, "x.md")
            == "    <!-- n:active -->1<!-- /n -->\n"
        )

    def test_prose_outside_the_markers_is_untouched(self):
        current = README.read_text(encoding="utf-8")
        rendered = gen.render(current)
        for sentinel in ("## Quick Start", "## License", "## FAQ"):
            assert sentinel in rendered


class TestGenerationNeverDestroysRevenue:
    """A referral link is income. Losing one to a formatting change is silent."""

    def test_every_active_service_referral_url_appears_in_the_readme(self):
        readme = README.read_text(encoding="utf-8")
        missing = []
        for svc in catalog.get_services():
            if str(svc.get("status")) not in {"active", "beta"}:
                continue
            url = (svc.get("referral") or {}).get("signup_url")
            if url and url not in readme:
                missing.append((svc["slug"], url))
        assert not missing, f"referral URLs missing from the README: {missing}"

    def test_no_referral_url_was_lost_relative_to_the_committed_readme(self):
        committed = subprocess.run(["git", "show", "HEAD:README.md"], capture_output=True, text=True, cwd=ROOT).stdout
        if not committed:
            pytest.skip("README not committed yet")
        current = README.read_text(encoding="utf-8")
        lost = _referral_urls(committed) - _referral_urls(current)
        present = set(URL.findall(current))
        lost -= {old for old, new in REPLACED_REFERRAL_URLS.items() if new in present}
        assert not lost, f"generation dropped referral URLs: {lost}"

    def test_every_replaced_referral_url_has_its_replacement_in_the_readme(self):
        """A replacement entry forgives one URL, and only for its successor."""
        current = README.read_text(encoding="utf-8")
        present = set(URL.findall(current))
        missing = {old: new for old, new in REPLACED_REFERRAL_URLS.items() if new not in present}
        assert not missing, f"replacement referral URLs missing from the README: {missing}"

    def test_the_generator_prefers_the_referral_url_over_the_bare_website(self):
        """A bare website link in the lists is lost revenue on every signup."""
        svc = {
            "slug": "x",
            "name": "X",
            "website": "https://example.com",
            "referral": {"signup_url": "https://example.com/?ref=CODE"},
        }
        assert "ref=CODE" in gen._link(svc)


class TestWarningsSurviveRegeneration:
    def test_a_container_prohibited_service_keeps_its_footnote_marker(self):
        """Hand-placed markers vanish on the first regeneration.

        EarnApp's marker points at the warning that it forbids Docker
        containers, VMs and home servers — which is exactly how CashPilot
        deploys it. Deriving the marker from the catalog is what keeps it.
        """
        svc = {"slug": "earnapp", "requirements": {"container_prohibited": True}}
        assert gen._markers(svc).strip()
        assert gen._markers({"slug": "x", "requirements": {}}) == ""

    def test_the_real_earnapp_row_still_carries_the_marker(self):
        readme = README.read_text(encoding="utf-8")
        row = next(line for line in readme.splitlines() if "[EarnApp](" in line)
        assert "\\*" in row

    def test_a_payout_unverified_service_carries_the_dagger(self):
        """The catalog text, the wizard and the guide say a service is not verified yet; the
        README list is where a reader meets it first, so the marker is derived too."""
        svc = {"slug": "x", "payout_unverified": True}
        assert gen._markers(svc) == " †"
        assert gen._markers({"slug": "x"}) == ""
        both = {"slug": "x", "payout_unverified": True, "requirements": {"container_prohibited": True}}
        assert gen._markers(both) == " \\* †"

    def test_the_real_idlepay_row_carries_the_dagger_and_the_footnote_explains_it(self):
        readme = README.read_text(encoding="utf-8")
        row = next(line for line in readme.splitlines() if "[IdlePay](" in line)
        assert "†" in row
        assert any(line.startswith("> †") for line in readme.splitlines())


class TestEveryServiceHasAGuide:
    def test_no_catalogued_service_is_missing_its_guide(self):
        missing = [
            s["slug"] for s in catalog.get_services() if not (ROOT / "docs" / "guides" / f"{s['slug']}.md").exists()
        ]
        assert not missing, f"no guide for: {missing}. Generate a stub with: python scripts/new_service_stub.py <slug>"


class TestTheGuideStubGenerator:
    def _render(self, slug):
        sys.path.insert(0, str(ROOT / "scripts"))
        import new_service_stub

        return new_service_stub.render(slug)

    def test_it_renders_a_real_service_from_the_catalog(self):
        out = self._render("honeygain")
        assert "# Honeygain" in out
        assert "Devices per IP" in out

    def test_it_uses_the_referral_link_in_the_setup_step(self):
        out = self._render("honeygain")
        signup = (catalog.get_service("honeygain").get("referral") or {}).get("signup_url")
        assert signup and signup in out

    def test_it_says_not_documented_rather_than_inventing_a_value(self):
        import new_service_stub

        assert new_service_stub._fmt(None) == "Not documented"
        assert new_service_stub._fmt(0) == "Unlimited"
        assert new_service_stub._fmt(True) == "Yes"
        assert new_service_stub._fmt(False) == "No"

    def test_a_service_that_also_pays_a_vps_prefers_a_home_ip_instead_of_requiring_one(self):
        import new_service_stub

        both = new_service_stub.residential_row({"residential_ip": True, "vps_ip": True})
        assert both == {"residential_label": "Residential IP", "residential": "Preferred; VPS/datacenter allowed"}
        home_only = new_service_stub.residential_row({"residential_ip": True, "vps_ip": False})
        assert home_only == {"residential_label": "Residential IP required", "residential": "Yes"}
        assert new_service_stub.residential_row({})["residential"] == "Not documented"
        assert "| Residential IP | Preferred; VPS/datacenter allowed |" in self._render("idlepay")

    def test_no_guide_requires_a_home_ip_for_a_service_that_also_pays_a_vps(self):
        # residential_ip and vps_ip both true: the guide's row is the generator's
        # "Preferred" row, never "required: Yes" beside "VPS allowed: Yes".
        want = "| Residential IP | Preferred; VPS/datacenter allowed |"
        both = [
            s["slug"]
            for s in catalog.get_services()
            if (s.get("requirements") or {}).get("residential_ip") is True
            and (s.get("requirements") or {}).get("vps_ip") is True
        ]
        assert both
        for slug in both:
            assert want in self._render(slug), slug
            rows = [
                line
                for line in (ROOT / "docs" / "guides" / f"{slug}.md").read_text(encoding="utf-8").splitlines()
                if line.startswith("| Residential IP")
            ]
            assert rows == [want], slug

    def test_an_unknown_slug_fails_loudly(self):
        with pytest.raises(SystemExit, match="No catalog entry"):
            self._render("no-such-service")


class TestGeneratedCounts:
    """Service counts in the docs come from the catalog, never typed by hand."""

    def test_a_count_is_filled_even_when_empty_or_wrong(self):
        values = {"docker": 17}
        text = "run <!-- n:docker -->3<!-- /n --> and <!-- n:docker --><!-- /n -->"
        assert gen.render_counts(text, values, "x.md") == (
            "run <!-- n:docker -->17<!-- /n --> and <!-- n:docker -->17<!-- /n -->"
        )

    def test_an_unknown_marker_fails_rather_than_staying_stale(self):
        with pytest.raises(SystemExit, match="unknown count marker n:dockr"):
            gen.render_counts("Runs <!-- n:dockr -->17<!-- /n -->", {"docker": 17}, "x.md")

    def test_the_counts_add_up(self):
        c = gen.counts()
        assert c["active"] + c["beta"] + c["retired"] == c["catalogued"]
        assert c["docker"] + c["tracked"] + c["manual_miners"] == c["live"]
        assert c["bandwidth"] + c["depin"] + c["compute"] + c["storage"] + c["mining"] + c["sensors"] == c["live"]
        assert 0 <= c["pinned"] <= c["docker"]
        assert 0 <= c["noproxy"] <= c["docker"]
        assert 0 < c["collectors_live"] <= c["collectors"]
        assert 0 < c["digest_pinned"] <= c["pinned"] <= c["docker"]
        assert c["groups"] == len({s.get("category") for s in gen._live()})

    def test_a_collector_for_a_dead_provider_is_not_counted_as_live(self, monkeypatch):
        from app.collectors import COLLECTOR_MAP

        live = {s["slug"] for s in gen._live()}
        monkeypatch.setitem(COLLECTOR_MAP, "no-such-provider", object)
        c = gen.counts()
        assert "no-such-provider" not in live
        assert c["collectors"] == len(COLLECTOR_MAP)
        assert c["collectors_live"] == len(COLLECTOR_MAP.keys() & live)
        assert c["collectors_live"] < c["collectors"]

    @pytest.mark.parametrize(
        ("image", "pinned"),
        [
            ("honeygain/honeygain", False),
            ("bringyour/community-provider:g4-latest", False),
            ("repocket/repocket:latest", False),
            ("drumsergio/cashpilot-earnapp:1.665.73-r3", True),
            ("ghcr.io/proxybaseorg/peer-cli@sha256:" + "b" * 64, True),
            ("registry.local:5000/team/app", False),
            ("registry.local:5000/team/app:2.1", True),
        ],
    )
    def test_an_image_is_pinned_only_by_a_version_or_a_digest(self, image, pinned):
        assert gen._is_pinned(image) is pinned

    def test_every_counted_doc_uses_markers_and_is_current(self):
        values = gen.counts()
        for name in gen.COUNTED_FILES:
            text = (ROOT / name).read_text(encoding="utf-8")
            assert gen._COUNT.search(text), f"{name} has no count markers"
            assert gen.render_counts(text, values, name) == text, f"{name} is stale"

    def test_the_site_description_types_no_count(self):
        """zensical.toml cannot hold count markers, and its typed "39 active
        services (50 catalogued)" went stale. It names no number at all."""
        conf = tomllib.loads((ROOT / "zensical.toml").read_text(encoding="utf-8"))
        description = conf["project"]["site_description"]
        assert not re.search(r"\d", description), description

    def test_the_portfolio_blurb_types_no_count(self):
        """.ghost-portfolio.yml cannot hold count markers either: the portfolio
        tool escapes the description, so a marker would show as text. Its typed
        "16+" and "40+" went stale, so it names no number at all."""
        blurb = (ROOT / ".ghost-portfolio.yml").read_text(encoding="utf-8")
        assert not re.search(r"\d", blurb), blurb


class TestTheEarnerCountsShownFirst:
    """The README badge and docs/catalog-stats.json come from the catalog."""

    def _values(self, **over):
        values = dict(gen.counts())
        values.update(over)
        return values

    def test_the_badge_bakes_in_the_live_count(self):
        out = gen.badge(self._values(live=71))
        assert "https://img.shields.io/badge/earners-71-" in out
        assert 'alt="71 earners"' in out

    def test_the_readme_carries_the_real_badge(self):
        assert gen.badge(gen.counts()) in README.read_text(encoding="utf-8")

    def test_the_published_stats_file_is_current(self):
        published = (ROOT / gen.STATS_FILE).read_text(encoding="utf-8")
        assert published == gen.stats(gen.counts())
        import json

        data = json.loads(published)
        assert data["earners"] == gen.counts()["live"]
        assert sum(data["categories"].values()) == data["earners"]

    def test_the_drift_check_fails_on_a_stale_stats_file(self, tmp_path, monkeypatch, capsys):
        monkeypatch.setattr(gen, "ROOT", tmp_path)
        for name in gen.COUNTED_FILES:
            (tmp_path / name).parent.mkdir(parents=True, exist_ok=True)
            (tmp_path / name).write_text((ROOT / name).read_text(encoding="utf-8"), encoding="utf-8")
        (tmp_path / gen.STATS_FILE).write_text('{"earners": 1}\n', encoding="utf-8")
        monkeypatch.setattr(sys, "argv", ["generate_readme_tables.py", "--check"])
        assert gen.main() == 1
        assert gen.STATS_FILE in capsys.readouterr().err

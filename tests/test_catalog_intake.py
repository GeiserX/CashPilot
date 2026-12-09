"""The catalog intake check and the new-entry scaffold.

scripts/check_catalog_intake.py holds every new provider to the facts that
cost us before when they were missing: a floating image, a bare sign-up link
while a referral programme ran, no record of whether the terms ban VMs. These
tests prove each rule goes red on the shape it exists for, that a filled
scaffold goes green, and that the real catalog passes.
"""

from __future__ import annotations

import copy
import importlib.util
import pathlib
import subprocess
import sys

import pytest
import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]


def _load(name: str):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


intake = _load("check_catalog_intake")
scaffold = _load("new_service")

DIGEST = "sha256:" + "a" * 64

GOOD = {
    "name": "Example",
    "slug": "example",
    "category": "bandwidth",
    "status": "beta",
    "website": "https://example.com",
    "description": "Pays for bandwidth.",
    "referral": {"program": True, "signup_url": "https://example.com/?ref=CODE1", "code": "CODE1"},
    "terms": {"url": "https://example.com/terms", "checked": "2026-12-09", "vm": "allowed"},
    "docker": {"image": f"example/node:1.2.3@{DIGEST}", "platforms": ["linux/amd64"]},
    "cashout": {"method": "redirect"},
    "payout": {"model": "internal"},
    "disclosure": {"sells": "Bandwidth.", "third_party_traffic": "Yes. Buyers route traffic through you."},
    "platforms": ["docker"],
    "rating": {"reviewed_on": "2026-12-09", "verdicts": {}},
}


@pytest.fixture
def guides(tmp_path: pathlib.Path) -> pathlib.Path:
    d = tmp_path / "guides"
    d.mkdir()
    (d / "example.md").write_text("# Example\n", encoding="utf-8")
    return d


def _with(**changes) -> dict:
    entry = copy.deepcopy(GOOD)
    for dotted, value in changes.items():
        node = entry
        *parents, leaf = dotted.split("__")
        for key in parents:
            node = node[key]
        if value is None:
            node.pop(leaf, None)
        else:
            node[leaf] = value
    return entry


def test_a_complete_entry_has_no_findings(guides):
    """Control: every red test below starts from this green one."""
    assert intake.intake_findings(GOOD, guides) == []


@pytest.mark.parametrize(
    ("ref", "wanted"),
    [
        ("example/node:latest", ":latest"),
        (f"example/node:latest@{DIGEST}", ":latest"),
        ("example/node:1.2.3", "not pinned"),
        ("example/node", "not pinned"),
    ],
)
def test_an_unpinned_or_latest_image_is_refused(guides, ref, wanted):
    findings = intake.intake_findings(_with(docker__image=ref), guides)
    assert any(wanted in f for f in findings), findings


def test_a_bare_digest_and_a_registry_port_are_pinned(guides):
    for ref in (f"example/node@{DIGEST}", f"registry.local:5000/example/node:2.0.1@{DIGEST}"):
        assert intake.intake_findings(_with(docker__image=ref), guides) == [], ref


def test_an_unpinned_per_arch_image_is_refused(guides):
    entry = _with(docker__image_by_arch={"arm64": "example/node:arm64"})
    assert any("image_by_arch.arm64" in f for f in intake.intake_findings(entry, guides))


def test_an_image_without_platforms_is_refused(guides):
    assert any("docker.platforms" in f for f in intake.intake_findings(_with(docker__platforms=None), guides))


def test_an_app_entry_needs_no_image(guides):
    entry = _with(docker={"image": "", "platforms": []})
    assert intake.intake_findings(entry, guides) == []


def test_an_unresearched_referral_programme_is_refused(guides):
    findings = intake.intake_findings(_with(referral__program=None), guides)
    assert any("referral.program must say true or false" in f for f in findings)


def test_a_programme_without_a_code_is_refused(guides):
    """The revenue rule: a bare sign-up link while a programme runs pays nobody."""
    findings = intake.intake_findings(_with(referral__code=None), guides)
    assert any("bare sign-up link pays nobody" in f for f in findings)


def test_no_programme_needs_no_code(guides):
    entry = _with(referral={"program": False, "signup_url": "https://example.com/signup"})
    assert intake.intake_findings(entry, guides) == []


def test_missing_terms_are_refused(guides):
    findings = intake.intake_findings(_with(terms=None), guides)
    assert any("terms is missing" in f for f in findings)


@pytest.mark.parametrize(
    ("terms", "wanted"),
    [
        ({"url": "http://example.com/terms", "checked": "2026-12-09", "vm": "allowed"}, "terms.url"),
        ({"url": "https://example.com/terms", "checked": "9 Dec 2026", "vm": "allowed"}, "terms.checked"),
        ({"url": "https://example.com/terms", "checked": "2026-12-09", "vm": "maybe"}, "terms.vm must be"),
        ({"url": "https://example.com/terms", "checked": "2026-12-09", "vm": "refused"}, "vm_quote"),
        ({"url": "https://example.com/terms", "checked": "2026-12-09", "vm": "ambiguous"}, "vm_quote"),
    ],
)
def test_a_malformed_terms_block_is_refused(guides, terms, wanted):
    findings = intake.intake_findings(_with(terms=terms), guides)
    assert any(wanted in f for f in findings), findings


def test_a_quoted_vm_ban_passes(guides):
    terms = {
        "url": "https://example.com/terms",
        "checked": "2026-12-09",
        "vm": "refused",
        "vm_quote": "You may not run the app on a virtual machine.",
    }
    assert intake.intake_findings(_with(terms=terms), guides) == []


@pytest.mark.parametrize(
    ("field", "wanted"),
    [
        ("cashout", "cashout.method"),
        ("payout", "payout.model"),
        ("disclosure", "disclosure"),
        ("platforms", "platforms"),
        ("rating", "rating block"),
    ],
)
def test_each_missing_fact_is_refused(guides, field, wanted):
    findings = intake.intake_findings(_with(**{field: None}), guides)
    assert any(wanted in f for f in findings), findings


def test_a_missing_guide_is_refused(tmp_path):
    findings = intake.intake_findings(GOOD, tmp_path)
    assert any("no guide" in f for f in findings)


def _catalog(tmp_path: pathlib.Path, entries: dict[str, dict]) -> pathlib.Path:
    services = tmp_path / "services"
    for slug, data in entries.items():
        path = services / data["category"] / f"{slug}.yml"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(yaml.safe_dump(data), encoding="utf-8")
    return services


def test_the_baseline_only_shrinks(tmp_path, guides):
    """An entry on the baseline that now passes must come off it."""
    services = _catalog(tmp_path, {"example": GOOD})
    findings = intake.check(services, guides, {"example"})
    assert any("take example off" in f for f in findings)


def test_the_baseline_names_only_real_entries(tmp_path, guides):
    services = _catalog(tmp_path, {"example": GOOD})
    findings = intake.check(services, guides, {"gone"})
    assert any("gone has no catalog entry" in f for f in findings)


def test_a_baseline_entry_still_needs_a_pinned_live_image(tmp_path, guides):
    old = _with(terms=None, docker__image="example/node:9.9.9")
    findings = intake.check(_catalog(tmp_path, {"example": old}), guides, {"example"})
    assert any("not pinned" in f for f in findings)
    assert not any("terms is missing" in f for f in findings), "the baseline excuses the missing facts"


def test_a_baseline_entry_with_a_terms_block_gets_its_shape_checked(tmp_path, guides):
    old = _with(cashout=None, terms={"url": "https://example.com/terms", "checked": "2026-12-09", "vm": "nope"})
    findings = intake.check(_catalog(tmp_path, {"example": old}), guides, {"example"})
    assert any("terms.vm must be" in f for f in findings)


def test_a_new_entry_off_the_baseline_gets_every_rule(tmp_path, guides):
    findings = intake.check(_catalog(tmp_path, {"example": _with(terms=None)}), guides, set())
    assert any("terms is missing" in f for f in findings)


def test_the_real_catalog_passes():
    result = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "check_catalog_intake.py")], capture_output=True, text=True
    )
    assert result.returncode == 0, result.stdout + result.stderr


def test_the_baseline_has_no_entry_added_after_the_rules():
    """The baseline is the catalog as it stood when the rules arrived. A provider
    added later fills in its facts instead of joining the list."""
    assert len(intake.load_baseline(intake.BASELINE)) <= 75


class TestScaffold:
    def _make(self, tmp_path: pathlib.Path, *extra: str) -> pathlib.Path:
        (tmp_path / "services").mkdir()
        (tmp_path / "tests").mkdir()
        (tmp_path / "docs" / "guides").mkdir(parents=True)
        rc = scaffold.main(["bandwidth", "new-earner", "--name", "New Earner", "--root", str(tmp_path), *extra])
        assert rc == 0
        return tmp_path

    def test_it_writes_the_entry_and_the_test(self, tmp_path):
        root = self._make(tmp_path, "--image", f"example/node:1.0.0@{DIGEST}")
        entry = root / "services" / "bandwidth" / "new-earner.yml"
        data = yaml.safe_load(entry.read_text(encoding="utf-8"))
        assert data["slug"] == "new-earner" and data["docker"]["image"].endswith(DIGEST)
        assert (root / "tests" / "test_service_new_earner.py").exists()

    def test_the_fresh_entry_fails_intake_until_it_is_filled(self, tmp_path):
        root = self._make(tmp_path)
        findings = intake.check(root / "services", root / "docs" / "guides", set())
        assert any("TODO(scaffold)" in f for f in findings)

    def test_a_filled_entry_passes(self, tmp_path):
        """Every field the template asks for is one the intake rules accept."""
        root = self._make(tmp_path, "--image", f"example/node:1.0.0@{DIGEST}")
        entry = root / "services" / "bandwidth" / "new-earner.yml"
        filled = entry.read_text(encoding="utf-8").replace("TODO(scaffold)", "filled")
        filled = filled.replace('code: "filled"', 'code: "CODE"')
        entry.write_text(filled, encoding="utf-8")
        (root / "docs" / "guides" / "new-earner.md").write_text("# New Earner\n", encoding="utf-8")
        assert intake.check(root / "services", root / "docs" / "guides", set()) == []

    def test_a_latest_image_is_refused_before_anything_is_written(self, tmp_path):
        (tmp_path / "services").mkdir()
        with pytest.raises(SystemExit):
            scaffold.main(["bandwidth", "x", "--name", "X", "--image", "a/b:latest", "--root", str(tmp_path)])
        assert not list((tmp_path / "services").rglob("*.yml"))

    def test_a_bad_slug_or_an_existing_entry_is_refused(self, tmp_path):
        root = self._make(tmp_path)
        for slug in ("Bad_Slug", "new-earner"):
            with pytest.raises(SystemExit):
                scaffold.main(["depin", slug, "--name", "X", "--root", str(root)])

    def test_the_template_entry_loads_in_the_app(self, tmp_path):
        """The guide stub is drawn through app.catalog, so the template must pass
        the app's own validator, rating block included."""
        sys.path.insert(0, str(ROOT))
        from app import catalog, ratings

        data = yaml.safe_load(scaffold.render_yaml("bandwidth", "new-earner", "New Earner", "", "2026-12-09"))
        path = tmp_path / "new-earner.yml"
        assert catalog._validate(copy.deepcopy(data), path) == []
        assert ratings.validate(data["rating"], data, check_future=False) == []

    @pytest.mark.parametrize("image", ["", f"example/miner:1.0.0@{DIGEST}"])
    def test_a_mining_template_loads_in_the_app(self, tmp_path, image):
        """A miner needs its fee block, and a deployable one its hosting note:
        without them the guide stub cannot load the entry and the scaffold stops."""
        sys.path.insert(0, str(ROOT))
        from app import catalog

        data = yaml.safe_load(scaffold.render_yaml("mining", "new-pool", "New Pool", image, "2026-12-09"))
        assert catalog._validate(copy.deepcopy(data), tmp_path / "new-pool.yml") == []
        assert ("hosting_note" in data["requirements"]) == bool(image)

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
import re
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


@pytest.mark.parametrize(
    "platforms", [["linux/amd64, linux/arm64"], ["filled: linux/amd64 or both"], ["amd64"], [7], ["linux/arm64", ""]]
)
def test_each_platform_is_one_os_arch(guides, platforms):
    findings = intake.intake_findings(_with(docker__platforms=platforms), guides)
    assert any("one platform per item" in f for f in findings), findings


@pytest.mark.parametrize("platforms", [True, 7, "linux/amd64", {"linux/amd64": 1}])
def test_a_platforms_value_that_is_not_a_list_is_a_finding(guides, platforms):
    findings = intake.intake_findings(_with(docker__platforms=platforms), guides)
    assert "docker.platforms must be a list, one platform per item" in findings, findings


def test_real_platform_lists_pass(guides):
    platforms = ["linux/amd64", "linux/arm64/v8", "linux/arm/v7", "linux/386", "linux/riscv64"]
    assert intake.intake_findings(_with(docker__platforms=platforms), guides) == []


def test_a_bad_base_is_a_message_not_a_traceback(tmp_path, capsys):
    for argv in (["--base", "no-such-ref-f3"], ["--base", "HEAD", "--services", str(tmp_path)]):
        with pytest.raises(SystemExit) as exc:
            intake.main(argv)
        assert exc.value.code == 2
        assert "--base" in capsys.readouterr().err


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


#: The catalog as it stood when the rules arrived (2026-12-09). The baseline may
#: lose entries, never gain one: a count alone would let a new provider take the
#: place of one that was fixed or removed.
FROZEN_BASELINE = frozenset(
    {
        "2miners-etc",
        "anyone-protocol",
        "bitping",
        "blockcast",
        "blockmesh",
        "bytebenefit",
        "bytelixir",
        "clore-ai",
        "dawn",
        "deeper-network",
        "earnapp",
        "earncc",
        "earnfm",
        "ebesucher",
        "flux",
        "gaganode",
        "golem",
        "gradient",
        "grass",
        "helium",
        "herominers-kas",
        "honeygain",
        "idlepay",
        "ionet",
        "iproyal",
        "koii",
        "kryptex-conflux",
        "kryptex-ergo",
        "kryptex-nexa",
        "kryptex-pearl",
        "kryptex-quai",
        "kryptex-quantus",
        "kryptex-ravencoin",
        "kryptex-tari-cuckaroo29",
        "kryptex-tari-randomx",
        "kryptex-xelis",
        "kryptex-xmr",
        "mysterium",
        "network3",
        "nodepay",
        "noderr",
        "nodle",
        "nosana",
        "ocean",
        "onocoy",
        "packetshare",
        "packetstream",
        "passiveapp",
        "peer2profit",
        "presearch",
        "proxybase",
        "proxybase-xyz",
        "proxylite",
        "proxyrack",
        "repocket",
        "salad",
        "sentinel-dvpn",
        "sia-hostd",
        "speedshare",
        "spide",
        "srbminer-multi",
        "storj",
        "supportxmr",
        "swarm-bee",
        "teneo",
        "theta-edge",
        "titan",
        "traffmonetizer",
        "unmineable",
        "uprock",
        "urnetwork",
        "vast-ai",
        "wipter",
        "wizardgain",
        "xmrig",
    }
)


def test_the_baseline_has_no_entry_added_after_the_rules():
    """A provider added later fills in its facts instead of joining the list."""
    assert intake.load_baseline(intake.BASELINE) <= FROZEN_BASELINE


@pytest.mark.parametrize(
    ("ref", "wanted"),
    [(f"example/node:LATEST@{DIGEST}", ":latest"), (123, "not an image reference"), (["a"], "not an image reference")],
)
def test_odd_image_values_are_refused(guides, ref, wanted):
    findings = intake.intake_findings(_with(docker__image=ref), guides)
    assert any(wanted in f for f in findings), findings


@pytest.mark.parametrize("status", ["dead", "dropped", "broken", None])
def test_a_dead_provider_is_never_added(guides, status):
    findings = intake.intake_findings(_with(status=status), guides)
    assert any("never added" in f for f in findings), findings


def _catalog_with(tmp_path: pathlib.Path, entry: dict) -> pathlib.Path:
    services = tmp_path / "services"
    (services / "bandwidth").mkdir(parents=True)
    (services / "bandwidth" / "example.yml").write_text(yaml.safe_dump(entry), encoding="utf-8")
    return services


@pytest.mark.parametrize("status", ["dead", "dropped", "broken"])
def test_an_admitted_provider_may_be_retired(tmp_path, guides, status):
    """It was in the catalog at the base commit, so it is not being added."""
    services = _catalog_with(tmp_path, _with(status=status))
    assert intake.check(services, guides, set(), before={"example"}) == []
    # Run without a base commit (by hand), a retired entry counts as retired.
    assert intake.check(services, guides, set()) == []


def test_a_provider_added_as_dead_is_refused_against_the_base(tmp_path, guides):
    services = _catalog_with(tmp_path, _with(status="dead"))
    findings = intake.check(services, guides, set(), before={"honeygain"})
    assert any("never added" in f for f in findings), findings


def test_a_retired_entry_keeps_the_rest_of_its_record(tmp_path, guides):
    services = _catalog_with(tmp_path, _with(status="dead", terms=None))
    findings = intake.check(services, guides, set(), before={"example"})
    assert any("terms is missing" in f for f in findings), findings


def test_the_base_commit_lists_the_catalog_it_had():
    slugs = intake.slugs_at("HEAD", ROOT / "services")
    assert "honeygain" in slugs
    assert not any(s.startswith("_") for s in slugs)


@pytest.mark.parametrize(
    ("referral", "wanted"),
    [
        ({"program": True, "signup_url": "http://example.com/?ref=CODE1", "code": "CODE1"}, "https"),
        ({"program": True, "signup_url": "https://999.999.999.999/?ref=CODE1", "code": "CODE1"}, "https"),
        ({"program": True, "signup_url": "https://example.123/?ref=CODE1", "code": "CODE1"}, "https"),
        ({"program": True, "signup_url": "https://example.com/?ref=TODO", "code": "TODO"}, "is a placeholder"),
        ({"program": True, "signup_url": "https://example.com/signup", "code": "CODE1"}, "must sit in"),
        ({"program": True, "signup_url": "https://example.com/?ref=CODE10", "code": "CODE1"}, "must sit in"),
        ({"program": False, "signup_url": "https://example.com/", "code": "CODE1"}, "program is false"),
    ],
)
def test_a_referral_code_must_be_in_its_link(guides, referral, wanted):
    findings = intake.intake_findings(_with(referral=referral), guides)
    assert any(wanted in f for f in findings), findings


@pytest.mark.parametrize(
    ("field", "value", "wanted"),
    [
        ("cashout__method", "anything", "cashout.method must be"),
        ("payout__model", "anything", "payout.model must be"),
        ("terms__quote", "a typo for vm_quote", "unknown keys"),
    ],
)
def test_values_outside_the_schema_are_refused(guides, field, value, wanted):
    findings = intake.intake_findings(_with(**{field: value}), guides)
    assert any(wanted in f for f in findings), findings


def test_a_yaml_extension_or_a_subfolder_is_still_checked(tmp_path, guides):
    """The app loads .yaml files and walks subfolders; the check must see them too."""
    services = tmp_path / "services"
    for rel in ("bandwidth/example.yaml", "bandwidth/extra/example.yml"):
        path = services / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(yaml.safe_dump(_with(terms=None)), encoding="utf-8")
    findings = intake.check(services, guides, set())
    assert any(f.startswith("bandwidth/example.yaml: terms is missing") for f in findings), findings
    assert any(f.startswith("bandwidth/extra/example.yml: terms is missing") for f in findings), findings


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
        filled = entry.read_text(encoding="utf-8")
        filled = re.sub(r'platforms: \["TODO\(scaffold\)[^"]*"\]', 'platforms: ["linux/amd64"]', filled)
        filled = filled.replace("TODO(scaffold)", "filled")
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

    @pytest.mark.parametrize("slug", ["123", "on", "no", "1-0"])
    def test_a_slug_yaml_would_retype_stays_a_string(self, slug):
        data = yaml.safe_load(scaffold.render_yaml("bandwidth", slug, "X", "", "2026-12-09"))
        assert data["slug"] == slug

    def test_an_image_platform_list_waits_for_the_manifest(self, tmp_path):
        """The scaffold cannot know what the image publishes, so it never claims both."""
        image = f"example/node:1.0.0@{DIGEST}"
        data = yaml.safe_load(scaffold.render_yaml("bandwidth", "x", "X", image, "2026-12-09"))
        assert len(data["docker"]["platforms"]) == 1
        assert data["docker"]["platforms"][0].startswith("TODO(scaffold)")

    def test_a_name_with_yaml_syntax_stays_one_value(self, tmp_path):
        data = yaml.safe_load(scaffold.render_yaml("bandwidth", "x", 'Foo: Bar # "Pro"', "", "2026-12-09"))
        assert data["name"] == 'Foo: Bar # "Pro"'
        compile(scaffold.render_test("bandwidth", "x", 'Say """hi""" \\'), "test_x.py", "exec")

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


BLOCK = {
    "chrome_id": "flemjfpeajijmofcpgfgckfbmomdflck",
    "terms": {"state": "not_addressed", "source": "https://example.com/terms", "checked_on": "2027-01-01"},
    "one_per_household": True,
    "home_connection_only": False,
    "sign_in": {"key": "agentcfg", "field": "token"},
}


@pytest.mark.parametrize(
    ("path", "value", "wanted"),
    [
        ("chrome_id", "FLEMJFPE", "chrome_id"),
        ("chrome_id", None, "chrome_id"),
        ("terms", None, "terms must say"),
        ("terms", "not_addressed", "terms must say"),
        ("terms.state", "allow_servers", "terms.state"),
        ("terms.state", None, "terms.state"),
        ("terms.source", "", "terms.source"),
        ("terms.source", "http://example.com/terms", "terms.source"),
        ("terms.checked_on", None, "terms.checked_on"),
        ("terms.checked_on", "01.01.2027", "terms.checked_on"),
        ("terms.note", "x", "unknown keys"),
        ("one_per_household", "true", "one_per_household must be true or false"),
        ("one_per_household", False, "do not allow servers"),
        ("one_per_household", None, "do not allow servers"),
        ("home_connection_only", "true", "home_connection_only must be true or false"),
        ("home_conection_only", True, "unknown keys"),
        ("sign_in.key", None, "sign_in must name the key"),
        ("sign_in.field", 7, "sign_in.field"),
    ],
)
def test_a_browser_extension_block_with_a_wrong_value_never_ships(path, value, wanted):
    """The app takes each of these as the strict case, and the file is still wrong."""
    entry = _with(platforms=["docker", "browser-extension"], browser_extension=copy.deepcopy(BLOCK))
    assert intake.extension_findings(entry) == []
    node = entry["browser_extension"]
    *parents, leaf = path.split(".")
    for key in parents:
        node = node[key]
    if value is None:
        del node[leaf]
    else:
        node[leaf] = value
    found = intake.extension_findings(entry)
    assert any(wanted in f for f in found), found


def test_a_browser_extension_block_needs_a_live_entry_and_its_platform(tmp_path, guides):
    good = _with(platforms=["docker", "browser-extension"], browser_extension=copy.deepcopy(BLOCK))
    assert intake.extension_findings(_with()) == []
    assert intake.extension_findings({**good, "browser_extension": None}) == ["browser_extension must be a mapping"]
    assert any("active or beta" in f for f in intake.extension_findings({**good, "status": "dead"}))
    assert any("platforms" in f for f in intake.extension_findings({**good, "platforms": ["docker"]}))
    # The whole check reads it, also for an entry on the baseline.
    services = tmp_path / "services" / "depin"
    services.mkdir(parents=True)
    good["browser_extension"]["one_per_household"] = "true"
    (services / "example.yml").write_text(yaml.safe_dump(good), encoding="utf-8")
    for baseline in (set(), {"example"}):
        findings = intake.check(tmp_path / "services", guides, baseline)
        assert any("one_per_household must be true or false" in f for f in findings), findings

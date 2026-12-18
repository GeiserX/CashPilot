"""Tests for renovate.json, .github/dependabot.yml handoff, and scripts/renovate_check.py."""

from __future__ import annotations

import json
import pathlib
import sys
from typing import Any

import pytest
import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
if str(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, str(ROOT / "scripts"))

import renovate_check  # noqa: E402

SAMPLE_DIGEST = "sha256:" + "a" * 64


def _make_minimal_repo(tmp_path: pathlib.Path) -> pathlib.Path:
    """Create a minimal valid CashPilot-like tree for planted-fault unit tests."""
    (tmp_path / ".github").mkdir(parents=True)
    (tmp_path / "services" / "bandwidth").mkdir(parents=True)
    (tmp_path / "services" / "depin").mkdir(parents=True)
    (tmp_path / "services" / "mining").mkdir(parents=True)

    (tmp_path / ".github" / "dependabot.yml").write_text(
        yaml.safe_dump(
            {
                "version": 2,
                "updates": [
                    {"package-ecosystem": "uv", "directory": "/", "schedule": {"interval": "weekly"}},
                    {"package-ecosystem": "github-actions", "directory": "/", "schedule": {"interval": "monthly"}},
                ],
            }
        ),
        encoding="utf-8",
    )

    (tmp_path / "services" / "bandwidth" / "mysterium.yml").write_text(
        yaml.safe_dump(
            {
                "name": "Mysterium",
                "slug": "mysterium",
                "status": "active",
                "docker": {
                    "image": f"mysteriumnetwork/myst:1.39.9-alpine@{SAMPLE_DIGEST}",
                    "cap_add": ["NET_ADMIN"],
                    "runtime": "runc",
                },
            }
        ),
        encoding="utf-8",
    )
    (tmp_path / "services" / "bandwidth" / "iproyal.yml").write_text(
        yaml.safe_dump(
            {
                "name": "IPRoyal",
                "slug": "iproyal",
                "status": "dead",
                "docker": {"image": f"iproyal/pawns-cli:0.36.6@{SAMPLE_DIGEST}"},
            }
        ),
        encoding="utf-8",
    )
    (tmp_path / "services" / "mining" / "xmrig.yml").write_text(
        yaml.safe_dump(
            {
                "name": "XMRig",
                "slug": "xmrig",
                "status": "active",
                "docker": {"image": f"drumsergio/cashpilot-xmrig:6.27.0-r1@{SAMPLE_DIGEST}"},
            }
        ),
        encoding="utf-8",
    )
    (tmp_path / "services" / "depin" / "anyone-protocol.yml").write_text(
        yaml.safe_dump(
            {
                "name": "Anyone Protocol",
                "slug": "anyone-protocol",
                "status": "active",
                "docker": {"image": f"drumsergio/cashpilot-anyone:0.4.11.0-r1@{SAMPLE_DIGEST}"},
            }
        ),
        encoding="utf-8",
    )

    renovate_cfg = {
        "$schema": "https://docs.renovatebot.com/renovate-schema.json",
        "enabledManagers": ["dockerfile", "custom.regex"],
        "ignorePaths": ["tests/**"],
        "schedule": ["* 0-5 * * 3"],
        "prHourlyLimit": 1,
        "rebaseWhen": "conflicted",
        "customManagers": [
            {
                "customType": "regex",
                "managerFilePatterns": ["/^services/.+\\.yml$/"],
                "matchStrings": [
                    r"(?:^|[\s\"'`(=>])(?<depName>[a-z0-9][a-z0-9._-]*(?:/[a-z0-9][a-z0-9._-]*)*)"
                    r"(?::(?<currentValue>[A-Za-z0-9][A-Za-z0-9._-]{0,127}))?"
                    r"@(?<currentDigest>sha256:[a-f0-9]{64})"
                ],
                "datasourceTemplate": "docker",
            }
        ],
        "packageRules": [
            {
                "matchDatasources": ["docker"],
                "matchUpdateTypes": ["major", "minor", "patch"],
                "matchPackageNames": ["!/^drumsergio\\//"],
                "minimumReleaseAge": "3 days",
                "minimumReleaseAgeBehaviour": "timestamp-optional",
            },
            {
                "matchPackageNames": [],
                "groupName": "privileged earner images",
                "groupSlug": "privileged-earner-images",
                "addLabels": ["security-review"],
            },
            {
                "matchPackageNames": ["mysteriumnetwork/myst"],
                "groupName": "mysterium",
                "groupSlug": "mysterium",
                "addLabels": ["security-review"],
                "dependencyDashboardApproval": True,
            },
            {
                "matchPackageNames": ["codeswhat/sockguard"],
                "groupName": "socket proxy",
                "groupSlug": "sockguard",
                "addLabels": ["security-review"],
            },
            {
                "matchPackageNames": [r"/^drumsergio\/cashpilot-(xmrig)$/"],
                "versioning": r"regex:^(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)-r(?<build>\d+)$",
            },
            {
                "matchPackageNames": ["drumsergio/cashpilot-anyone"],
                "versioning": r"regex:^(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)\.(?<build>\d+)-r(?<revision>\d+)$",
            },
            {
                "matchPackageNames": ["drumsergio/cashpilot", "drumsergio/cashpilot-worker"],
                "enabled": False,
            },
            {
                "matchFileNames": ["services/bandwidth/iproyal.yml"],
                "enabled": False,
            },
        ],
    }
    (tmp_path / "renovate.json").write_text(json.dumps(renovate_cfg, indent=2), encoding="utf-8")
    return tmp_path


def _find_rule(cfg: dict[str, Any], predicate) -> dict[str, Any]:
    for rule in cfg["packageRules"]:
        if predicate(rule):
            return rule
    raise AssertionError("Expected packageRule not found")


def test_real_repo_passes_renovate_check():
    result = renovate_check.check_repo(ROOT)
    assert result.errors == [], "renovate_check failed:\n" + "\n".join(f"  - {e}" for e in result.errors)
    pins = [pin for pin in renovate_check.inventory(ROOT)["expected"] if pin[3]]
    assert result.matched_pins == len(pins)
    assert result.unique_images == {f"{repo}:{tag}" for _, repo, tag, _ in pins}


def test_minimal_fixture_passes_cleanly(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    result = renovate_check.check_repo(repo)
    assert result.errors == []
    assert result.matched_pins == 3


def test_planted_fault_missing_privileged_image(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    _find_rule(cfg, lambda r: r.get("groupSlug") == "mysterium")["matchPackageNames"] = []
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("privileged-earner-images" in e and "mysteriumnetwork/myst" in e for e in result.errors)


def test_planted_fault_mysterium_back_in_the_shared_privileged_group(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    _find_rule(cfg, lambda r: r.get("groupSlug") == "privileged-earner-images")["matchPackageNames"] = [
        "mysteriumnetwork/myst"
    ]
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("repeats images" in e and "mysteriumnetwork/myst" in e for e in result.errors)


def test_planted_fault_mysterium_group_missing(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    cfg["packageRules"] = [r for r in cfg["packageRules"] if r.get("groupSlug") != "mysterium"]
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("exactly one mysterium packageRule" in e for e in result.errors)


def test_real_renovate_json_gives_mysterium_its_own_group():
    cfg = json.loads((ROOT / "renovate.json").read_text(encoding="utf-8"))
    shared = _find_rule(cfg, lambda r: r.get("groupSlug") == "privileged-earner-images")
    own = _find_rule(cfg, lambda r: r.get("groupSlug") == "mysterium")
    assert "mysteriumnetwork/myst" not in shared["matchPackageNames"]
    assert own["matchPackageNames"] == ["mysteriumnetwork/myst"]
    assert own["dependencyDashboardApproval"] is True
    assert "security-review" in own["addLabels"]


@pytest.mark.parametrize("repo_name", ["example/foo__bar", "example/foo--bar", "example/a---b"])
def test_pin_regex_keeps_oci_repeated_separators(repo_name: str):
    digest = "sha256:" + "a" * 64
    line = f"image: {repo_name}:1.2.3@{digest}"
    found = [m.groups() for m in renovate_check.PIN_RE.finditer(line)]
    assert found == [(repo_name, "1.2.3", digest)]


def test_planted_fault_missing_retired_file(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    _find_rule(cfg, lambda r: r.get("enabled") is False and "matchFileNames" in r)["matchFileNames"] = []
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("retired catalog entries" in e and "services/bandwidth/iproyal.yml" in e for e in result.errors)


def test_planted_fault_docker_ecosystem_readded_to_dependabot(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    dep = yaml.safe_load((repo / ".github" / "dependabot.yml").read_text(encoding="utf-8"))
    dep["updates"].append({"package-ecosystem": "docker", "directory": "/", "schedule": {"interval": "weekly"}})
    (repo / ".github" / "dependabot.yml").write_text(yaml.safe_dump(dep), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("dependabot.yml" in e and "'docker'" in e for e in result.errors)


def test_planted_fault_unmatched_pinned_image_file(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    (repo / "scripts").mkdir()
    (repo / "scripts" / "stray.sh").write_text(f"IMAGE=alpine:3.22@{SAMPLE_DIGEST}\n", encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("scripts/stray.sh:1" in e and "not matched" in e for e in result.errors)


def test_planted_fault_unsafe_pr_hourly_limit(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    cfg["prHourlyLimit"] = 2
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("prHourlyLimit" in e for e in result.errors)


def test_planted_fault_wrong_rebase_when(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    cfg["rebaseWhen"] = "auto"
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("rebaseWhen" in e for e in result.errors)


def test_planted_fault_wrong_enabled_managers(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    cfg["enabledManagers"] = ["dockerfile", "custom.regex", "github-actions"]
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("enabledManagers" in e for e in result.errors)


@pytest.mark.parametrize("bad_behaviour", [None, "timestamp-required"])
def test_planted_fault_missing_timestamp_optional(tmp_path: pathlib.Path, bad_behaviour: str | None):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    mra_rule = _find_rule(cfg, lambda r: "minimumReleaseAge" in r)
    if bad_behaviour is None:
        mra_rule.pop("minimumReleaseAgeBehaviour", None)
    else:
        mra_rule["minimumReleaseAgeBehaviour"] = bad_behaviour
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("minimumReleaseAgeBehaviour" in e and "timestamp-optional" in e for e in result.errors)


def test_planted_fault_missing_security_review_label_privileged(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    _find_rule(cfg, lambda r: r.get("groupSlug") == "privileged-earner-images")["addLabels"] = []
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("privileged-earner-images" in e and "security-review" in e for e in result.errors)


def test_planted_fault_missing_security_review_label_mysterium(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    _find_rule(cfg, lambda r: r.get("groupSlug") == "mysterium")["addLabels"] = []
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("mysterium rule" in e and "security-review" in e for e in result.errors)


def test_planted_fault_missing_security_review_label_sockguard(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    _find_rule(cfg, lambda r: r.get("groupSlug") == "sockguard")["addLabels"] = []
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("sockguard" in e and "security-review" in e for e in result.errors)


def test_planted_fault_untagged_pin_in_service(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    (repo / "services" / "bandwidth" / "untagged.yml").write_text(
        yaml.safe_dump(
            {
                "name": "Untagged",
                "slug": "untagged",
                "status": "active",
                "docker": {"image": f"example/untagged@{SAMPLE_DIGEST}"},
            }
        ),
        encoding="utf-8",
    )

    result = renovate_check.check_repo(repo)
    assert any("untagged.yml" in e and "untagged pin" in e for e in result.errors)


def test_planted_fault_tag_mismatch_in_custom_manager(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    # Break currentValue capture so it truncates the tag before the hyphen.
    cfg["customManagers"][0]["matchStrings"] = [
        r"(?:^|[\s\"'`(=>])(?<depName>[a-z0-9][a-z0-9._-]*(?:/[a-z0-9][a-z0-9._-]*)*)"
        r":(?<currentValue>[0-9.]+)[^@\s]*@(?<currentDigest>sha256:[a-f0-9]{64})"
    ]
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("extracted tag" in e and "!=" in e for e in result.errors)


def test_planted_fault_optional_build_before_revision_on_3part(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    three_part_rule = _find_rule(cfg, lambda r: "xmrig" in str(r.get("matchPackageNames", "")))
    three_part_rule["versioning"] = (
        r"regex:^(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)(?:\.(?<build>\d+))?-r(?<revision>\d+)$"
    )
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("optional 'build' before 'revision'" in e for e in result.errors)
    assert any("does not order" in e and "6.27.0-r2" in e for e in result.errors)


def test_planted_fault_optional_build_before_revision_on_4part(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    four_part_rule = _find_rule(cfg, lambda r: "anyone" in str(r.get("matchPackageNames", "")))
    four_part_rule["versioning"] = (
        r"regex:^(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)(?:\.(?<build>\d+))?-r(?<revision>\d+)$"
    )
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("optional 'build' before 'revision'" in e for e in result.errors)


def test_planted_fault_revision_not_in_active_comparison_slot(tmp_path: pathlib.Path):
    repo = _make_minimal_repo(tmp_path)
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    three_part_rule = _find_rule(cfg, lambda r: "xmrig" in str(r.get("matchPackageNames", "")))
    # Revision suffix matched anonymously (not captured into build), so -r2 == -r1.
    three_part_rule["versioning"] = r"regex:^(?<major>\d+)\.(?<minor>\d+)\.(?<patch>\d+)-r\d+$"
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result = renovate_check.check_repo(repo)
    assert any("does not order" in e and "6.27.0-r2" in e for e in result.errors)


@pytest.mark.parametrize(
    ("trigger_name", "docker_extra", "reqs_extra"),
    [
        ("cap_net_admin", {"cap_add": ["NET_ADMIN"]}, {}),
        ("cap_sys_admin", {"cap_add": ["CAP_SYS_ADMIN"]}, {}),
        ("privileged_true", {"privileged": True}, {}),
        ("runtime_runc", {"runtime": "runc"}, {}),
        ("docker_gpu", {"gpu": True}, {}),
        ("requirements_gpu", {}, {"gpu": True}),
        ("docker_devices", {"devices": ["/dev/net/tun"]}, {}),
        ("docker_serial_devices", {"serial_devices": True}, {}),
        ("requirements_serial_devices", {}, {"serial_devices": True}),
        ("network_mode_host", {"network_mode": "host"}, {}),
        ("docker_sock_str", {"volumes": ["/var/run/docker.sock:/var/run/docker.sock:ro"]}, {}),
        (
            "docker_sock_dict",
            {"volumes": [{"source": "/var/run/docker.sock", "target": "/var/run/docker.sock"}]},
            {},
        ),
    ],
)
def test_isolated_single_privileged_trigger_detected(
    tmp_path: pathlib.Path,
    trigger_name: str,
    docker_extra: dict[str, Any],
    reqs_extra: dict[str, Any],
):
    repo = _make_minimal_repo(tmp_path)
    img_repo = f"example/priv-{trigger_name.replace('_', '-')}"
    docker_cfg: dict[str, Any] = {"image": f"{img_repo}:1.0.0@{SAMPLE_DIGEST}"}
    docker_cfg.update(docker_extra)
    service_doc: dict[str, Any] = {
        "name": f"Priv {trigger_name}",
        "slug": f"priv-{trigger_name}",
        "status": "active",
        "docker": docker_cfg,
    }
    if reqs_extra:
        service_doc["requirements"] = reqs_extra

    (repo / "services" / "bandwidth" / f"priv_{trigger_name}.yml").write_text(
        yaml.safe_dump(service_doc),
        encoding="utf-8",
    )

    # Not listed in renovate.json privileged-earner-images -> check_repo MUST report it missing.
    result = renovate_check.check_repo(repo)
    assert any("privileged-earner-images" in e and img_repo in e for e in result.errors), (
        f"Trigger {trigger_name!r} was not detected as privileged; errors={result.errors!r}"
    )

    # Adding it to privileged-earner-images resolves the error cleanly.
    cfg = json.loads((repo / "renovate.json").read_text(encoding="utf-8"))
    _find_rule(cfg, lambda r: r.get("groupSlug") == "privileged-earner-images")["matchPackageNames"].append(img_repo)
    (repo / "renovate.json").write_text(json.dumps(cfg), encoding="utf-8")

    result_fixed = renovate_check.check_repo(repo)
    assert result_fixed.errors == []


@pytest.mark.parametrize("fault", ["ignore", "disable", "datasource", "prose", "age", "window"])
def test_invalid_coverage_and_scheduling_are_rejected(tmp_path, fault):
    root = _make_minimal_repo(tmp_path)
    cfg = json.loads((root / "renovate.json").read_text())
    if fault == "ignore":
        cfg["ignorePaths"].append("services/**")
    elif fault == "disable":
        cfg["packageRules"].append({"matchPackageNames": ["drumsergio/cashpilot-xmrig"], "enabled": False})
    elif fault == "datasource":
        cfg["customManagers"][0]["datasourceTemplate"] = "npm"
    elif fault == "prose":
        (root / "SECURITY.md").write_text("`codeswhat/sockguard:3.0.0`")
    elif fault == "age":
        cfg["packageRules"][0]["minimumReleaseAge"] = "0 days"
    else:
        cfg["schedule"] = ["* * * * *"]
    (root / "renovate.json").write_text(json.dumps(cfg))
    assert renovate_check.check_repo(root).errors


def test_overlay_checks_held_privileges_hash_and_upstream_tag(tmp_path):
    import hashlib

    root = _make_minimal_repo(tmp_path)
    rel = "services/mining/xmrig.yml"
    web = root / rel
    desktop = root / "services/_desktop"
    held = desktop / "hold" / rel
    held.parent.mkdir(parents=True)
    data = yaml.safe_load(web.read_text())
    data["docker"]["privileged"] = True
    held.write_text(yaml.safe_dump(data))
    holds = {"holds": {rel: {"web_sha256": hashlib.sha256(web.read_bytes()).hexdigest()}}}
    (desktop / "holds.yml").write_text(yaml.safe_dump(holds))
    errors = renovate_check.check_repo(root).errors
    assert any("privileged-earner-images" in e and "cashpilot-xmrig" in e for e in errors)
    web.write_text(web.read_text() + "\n")
    assert any("reconcile" in e for e in renovate_check.check_repo(root).errors)
    held.unlink()
    (desktop / "holds.yml").unlink()
    data["docker"]["image"] = "example/widget:1"
    web.write_text(yaml.safe_dump(data))
    overlay = desktop / "image-pins.yml"
    overlay.write_text(yaml.safe_dump({"pins": {"xmrig": {"image": f"example/widget:2@{SAMPLE_DIGEST}"}}}))
    assert any("upstream" in e for e in renovate_check.check_repo(root).errors)
    overlay.write_text(yaml.safe_dump({"pins": {"xmrig": {"image": f"example/widget:1@{SAMPLE_DIGEST}"}}}))
    assert any(
        "privileged-earner-images" in e and "example/widget" in e for e in renovate_check.check_repo(root).errors
    )


def test_real_ci_helpers_and_registry_port_yaml_are_managed():
    cfg = json.loads((ROOT / "renovate.json").read_text())
    manager = cfg["customManagers"][0]
    for path in ("services/new.yaml", "services/_desktop/image-pins.yml", "tests/test_proxy_tunnel_real_docker.py"):
        assert not renovate_check._matches_ignore_path(path, cfg["ignorePaths"])
        assert any(renovate_check._compile_renovate_pattern(p).search(path) for p in manager["managerFilePatterns"])
    pattern = renovate_check._js_to_py_regex(manager["matchStrings"][0])
    assert (
        pattern.search(f"image: registry.local:5000/ns/helper:v1@{SAMPLE_DIGEST}")["depName"]
        == "registry.local:5000/ns/helper"
    )
    for file in ["owner_migration_live_test.sh", "socket_proxy_live_test.sh"]:
        names = [m["depName"] for m in pattern.finditer((ROOT / "scripts" / file).read_text())]
        assert "registry" in names and "docker" in names

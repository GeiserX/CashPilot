"""AntGain meets the catalog intake rules (scripts/check_catalog_intake.py).

Written by scripts/new_service.py. Add the facts this entry must keep below:
a pinned image, a referral code anchored in its link, a VM verdict.
"""

import importlib.util
import pathlib
import subprocess

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
ENTRY = ROOT / "services" / "bandwidth" / "antgain.yml"

_spec = importlib.util.spec_from_file_location("check_catalog_intake", ROOT / "scripts" / "check_catalog_intake.py")
intake = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(intake)


def _entry() -> dict:
    return yaml.safe_load(ENTRY.read_text(encoding="utf-8"))


def test_antgain_passes_every_intake_rule():
    assert "TODO(scaffold)" not in ENTRY.read_text(encoding="utf-8")
    # new=False: once admitted, the entry may be retired (CI's --base run
    # refuses a provider added as dead).
    assert intake.intake_findings(_entry(), ROOT / "docs" / "guides", new=False) == []


def test_antgain_is_not_on_the_intake_baseline():
    assert "antgain" not in intake.load_baseline(intake.BASELINE)


def test_antgain_pins_the_1_1_5_image_for_every_published_arch():
    docker = _entry()["docker"]
    assert docker["image"] == (
        "pinors/antgain-cli:1.1.5@sha256:2d4e6d746693374aa33a8029a91095cf1b96928559953b2315fea24697bf0f50"
    )
    assert docker["platforms"] == ["linux/amd64", "linux/arm64", "linux/arm/v7"]
    assert docker["volumes"] == ["antgain-data:/data/.antgain"]
    assert docker["ports"] == []


def test_antgain_keeps_the_pinned_client_at_start():
    env = {var["key"]: var for var in _entry()["docker"]["env"]}
    assert env["ANTGAIN_API_KEY"]["required"] is True
    assert env["ANTGAIN_API_KEY"]["secret"] is True
    assert env["ANTGAIN_DOCKER_AUTO_UPDATE"]["default"] == "0"


def test_antgain_can_drop_from_root_to_its_own_user():
    # The entrypoint ends in setpriv --reuid/--regid/--init-groups; with
    # cap_drop ALL and no SETUID/SETGID that call fails and the node never starts.
    assert set(_entry()["docker"]["cap_add"]) == {"SETUID", "SETGID"}


IMAGE_ENTRYPOINT = "/usr/local/bin/docker-cli-entrypoint.sh"


def test_antgain_wrapper_only_sets_umask_and_execs_the_image_entrypoint():
    # The image's HEALTHCHECK runs `antgain health` as root without
    # CAP_DAC_OVERRIDE; it can reach the node's socket only if the node made it
    # with umask 0000 (srwxrwxrwx instead of srwxr-xr-x).
    entrypoint = _entry()["docker"]["entrypoint"]
    assert entrypoint[:2] == ["/bin/sh", "-c"]
    assert entrypoint[2] == f'umask 0000; exec {IMAGE_ENTRYPOINT} "$@"'
    assert entrypoint[3:] == ["sh"]


def test_antgain_wrapper_hands_the_image_entrypoint_umask_0000_and_its_arguments(tmp_path):
    fake = tmp_path / "docker-cli-entrypoint.sh"
    fake.write_text('#!/bin/sh\necho "umask=$(umask)"\nprintf "arg=%s\\n" "$@"\n', encoding="utf-8")
    fake.chmod(0o755)
    entrypoint = _entry()["docker"]["entrypoint"]
    argv = [entrypoint[0], entrypoint[1], entrypoint[2].replace(IMAGE_ENTRYPOINT, str(fake)), *entrypoint[3:]]
    out = subprocess.run([*argv, "run", "a b"], capture_output=True, text=True, check=True).stdout
    assert out.splitlines() == ["umask=0000", "arg=run", "arg=a b"]


def test_antgain_referral_code_is_in_its_link():
    ref = _entry()["referral"]
    assert ref["program"] is True
    assert ref["code"] == "L3R06636"
    assert ref["signup_url"] == "https://link.antgain.app/L3R06636"


def test_antgain_allows_vms_and_marks_payouts_unverified():
    entry = _entry()
    assert entry["terms"]["vm"] == "allowed"
    assert entry["terms"]["url"] == "https://antgain.app/terms"
    reqs = entry["requirements"]
    assert "proxy_prohibited" not in reqs and "proxy_risk" not in reqs
    assert entry.get("payout_unverified") is True

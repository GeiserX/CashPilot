#!/usr/bin/env python3
"""Validate renovate.json against the CashPilot repository and .github/dependabot.yml.

Checks that:
1. renovate.json parses cleanly and keeps CodeRabbit-safe rate limits, schedule,
   rebase policy, restricted manager set, and minimumReleaseAgeBehaviour: timestamp-optional.
2. .github/dependabot.yml has no docker or docker-compose ecosystems so Dependabot
   and Renovate never compete over Docker image pins.
3. The privileged earner images packageRule matches the exact set of catalog images
   with NET_ADMIN/SYS_ADMIN, privileged: true, runtime: runc, GPU access, host
   devices/serial_devices, network_mode: host, or a docker.sock mount, and both
   privileged and sockguard rules carry the security-review label.
4. The retired catalog entries packageRule matches the exact set of dead/dropped
   catalog entries that carry a digest pin.
5. Every tracked digest-pinned Docker image outside ignorePaths, retired files, and
   release-owned packages is matched by either Renovate's dockerfile manager or a
   custom.regex manager, with explicit tag (currentValue) and digest (currentDigest).
6. Both drumsergio/cashpilot-* earner image versioning rules (3-part and 4-part)
   match every catalog earner image unambiguously, never place an optional build
   group before revision, and order -r(N+1) strictly greater than -rN under
   Renovate's regex versioning comparison.
"""

from __future__ import annotations

import dataclasses
import fnmatch
import json
import pathlib
import re
import subprocess
import sys
from typing import Any

import yaml
from catalog_deployments import DESKTOP, RETIRED, deployments, service_yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]

SKIP_EXACT = frozenset({"CHANGELOG.md", "UPGRADING.md"})
SKIP_PREFIXES = ("changelog.d/", "rust/compat/")

PIN_RE = re.compile(
    r"(?:(?<![A-Za-z0-9._/@:-])|:-)"
    r"((?:[a-z0-9](?:[a-z0-9._-]*[a-z0-9])?(?::[0-9]+)?/)*[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*)"
    r"(?::([A-Za-z0-9_][A-Za-z0-9_.-]{0,127}))?"
    r"@(sha256:[0-9a-f]{64})"
    r"(?![0-9a-f])"
)

DOCKERFILE_NAME_RE = re.compile(r"(?:^|/)(?:[Dd]ocker|[Cc]ontainer)file(?:\.[^/]+)?$")
DOCKERFILE_INSTRUCTION_RE = re.compile(r"^\s*(?:FROM\s+|COPY\s+.*--from=)", re.IGNORECASE)
NETNS_CAPS = frozenset({"NET_ADMIN", "SYS_ADMIN"})
PRIVILEGED_GROUPS = {"privileged-earner-images": "privileged earner images", "mysterium": "mysterium"}
FORBIDDEN_DEPENDABOT_ECOSYSTEMS = frozenset({"docker", "docker-compose"})
REQUIRED_MANAGERS = frozenset({"dockerfile", "custom.regex"})
RENOVATE_VERSION_SLOTS = ("major", "minor", "patch", "build", "revision")
REV_SUFFIX_RE = re.compile(r"-r(\d+)$")


@dataclasses.dataclass(frozen=True)
class PinOccurrence:
    repo: str
    tag: str
    digest: str
    file: str
    line: int
    text: str

    @property
    def location(self) -> str:
        return f"{self.file}:{self.line}"


@dataclasses.dataclass(frozen=True)
class CheckResult:
    errors: list[str]
    matched_pins: int
    unique_images: set[str]


def _js_to_py_regex(pattern: str) -> re.Pattern[str]:
    converted = re.sub(r"\(\?<([A-Za-z_][A-Za-z0-9_]*)>", r"(?P<\1>", pattern)
    return re.compile(converted)


def _compile_renovate_pattern(pattern: str) -> re.Pattern[str]:
    if len(pattern) >= 2 and pattern.startswith("/") and pattern.endswith("/"):
        return _js_to_py_regex(pattern[1:-1])
    return re.compile(fnmatch.translate(pattern))


def _matches_ignore_path(rel_path: str, patterns: list[str]) -> bool:
    for pat in patterns:
        if pat == rel_path:
            return True
        # Convert glob patterns (** matches across directories, * matches within a segment).
        regex_parts: list[str] = ["^"]
        i = 0
        while i < len(pat):
            if pat[i : i + 3] == "**/":
                regex_parts.append("(?:.+/)?")
                i += 3
            elif pat[i : i + 2] == "**":
                regex_parts.append(".*")
                i += 2
            elif pat[i] == "*":
                regex_parts.append("[^/]*")
                i += 1
            elif pat[i] == "?":
                regex_parts.append("[^/]")
                i += 1
            else:
                regex_parts.append(re.escape(pat[i]))
                i += 1
        regex_parts.append("$")
        if re.match("".join(regex_parts), rel_path):
            return True
    return False


def _is_skipped(rel_path: str) -> bool:
    return rel_path in SKIP_EXACT or rel_path.startswith(SKIP_PREFIXES)


def _tracked_files(root: pathlib.Path) -> list[str]:
    if (root / ".git").exists():
        out = subprocess.check_output(["git", "ls-files", "-z"], cwd=root)
        return [p for p in out.decode("utf-8").split("\0") if p and not _is_skipped(p)]
    files: list[str] = []
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(root).as_posix()
        if rel.startswith(".git/") or _is_skipped(rel):
            continue
        files.append(rel)
    return files


def _scan_repo_pins(root: pathlib.Path) -> list[PinOccurrence]:
    occurrences: list[PinOccurrence] = []
    for rel_path in _tracked_files(root):
        path = root / rel_path
        if not path.is_file():
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        for lineno, line in enumerate(text.splitlines(), 1):
            for match in PIN_RE.finditer(line):
                occurrences.append(
                    PinOccurrence(
                        repo=match.group(1),
                        tag=match.group(2) or "",
                        digest=match.group(3),
                        file=rel_path,
                        line=lineno,
                        text=line,
                    )
                )
    return occurrences


def _iter_service_files(root: pathlib.Path) -> list[tuple[str, dict[str, Any]]]:
    services_dir = root / "services"
    if not services_dir.is_dir():
        return []
    files = {}
    for path in services_dir.rglob("*.y*ml"):
        rel = path.relative_to(root).as_posix()
        if service_yaml(rel) or rel.startswith(DESKTOP):
            files[rel] = path.read_text(encoding="utf-8")
    return [(path, data) for path, data in deployments(files).values() if isinstance(data.get("docker"), dict)]


# Keep the expected inventory independent of Renovate's own exclusion rules.
FIXTURES = {"images/anyone-protocol/smoke.sh", "scripts/fleet_overflow_check.mjs"}
RELEASE_OWNED = {"drumsergio/cashpilot", "drumsergio/cashpilot-worker", "drumsergio/cashpilot-tunnel"}


def inventory(root: pathlib.Path) -> dict:
    retired = _expected_retired_files(_iter_service_files(root))
    expected = [
        [occ.file, occ.repo, occ.tag, occ.digest]
        for occ in _scan_repo_pins(root)
        if occ.file not in FIXTURES | retired and occ.repo not in RELEASE_OWNED
    ]
    policy = (root / "SECURITY.md").read_text()
    tag = re.search(r"`codeswhat/sockguard:([0-9.]+)`", policy)
    if not tag:
        raise ValueError("missing SECURITY.md sockguard policy version")
    expected.append(["SECURITY.md", "codeswhat/sockguard", tag[1], ""])
    return {"files": _tracked_files(root), "expected": expected}


def _service_images(docker: dict[str, Any]) -> list[str]:
    images: list[str] = []
    if isinstance(docker.get("image"), str) and docker["image"].strip():
        images.append(docker["image"].strip())
    image_by_arch = docker.get("image_by_arch")
    if isinstance(image_by_arch, dict):
        for val in image_by_arch.values():
            if isinstance(val, str) and val.strip():
                images.append(val.strip())
    return images


def _image_repo(ref: str) -> str:
    without_digest = ref.split("@", 1)[0]
    # Keep registry port if present (e.g. localhost:5000/foo:tag), split only on tag colon after last slash.
    last_slash = without_digest.rfind("/")
    tag_colon = without_digest.find(":", last_slash + 1)
    return without_digest[:tag_colon] if tag_colon != -1 else without_digest


def _image_tag(ref: str) -> str:
    without_digest = ref.split("@", 1)[0]
    last_slash = without_digest.rfind("/")
    tag_colon = without_digest.find(":", last_slash + 1)
    return without_digest[tag_colon + 1 :] if tag_colon != -1 else ""


def _mounts_docker_sock(volumes: Any) -> bool:
    if not isinstance(volumes, list):
        return False
    for vol in volumes:
        if isinstance(vol, str) and "docker.sock" in vol:
            return True
        if isinstance(vol, dict) and any(isinstance(val, str) and "docker.sock" in val for val in vol.values()):
            return True
    return False


def _renovate_regex_version_key(ver_re: re.Pattern[str], version: str) -> tuple[int, ...] | None:
    """Return the active numeric comparison tuple Renovate's regex versioning uses.

    Renovate compares (major, minor, patch, build, revision) in order and stops
    numeric comparison at the first undefined slot — so an optional `build` that
    did not match causes `revision` to be ignored.
    """
    match = ver_re.fullmatch(version)
    if match is None:
        return None
    gd = match.groupdict()
    key: list[int] = []
    for slot in RENOVATE_VERSION_SLOTS:
        val = gd.get(slot)
        if val is None or val == "":
            break
        key.append(int(val))
    return tuple(key)


def _bump_revision_tag(tag: str) -> str | None:
    match = REV_SUFFIX_RE.search(tag)
    if match is None:
        return None
    return f"{tag[: match.start()]}-r{int(match.group(1)) + 1}"


def _expected_privileged_images(entries: list[tuple[str, dict[str, Any]]]) -> set[str]:
    privileged: set[str] = set()
    for _rel, data in entries:
        docker = data["docker"]
        images = _service_images(docker)
        if not images:
            continue
        caps = {str(c).upper().removeprefix("CAP_") for c in (docker.get("cap_add") or [])}
        reqs = data.get("requirements") if isinstance(data.get("requirements"), dict) else {}
        is_priv = bool(
            (caps & NETNS_CAPS)
            or docker.get("privileged") is True
            or str(docker.get("runtime") or "").strip() == "runc"
            or bool(docker.get("gpu"))
            or bool(reqs.get("gpu"))
            or bool(docker.get("devices"))
            or bool(docker.get("serial_devices"))
            or bool(reqs.get("serial_devices"))
            or str(docker.get("network_mode") or "").strip().lower() == "host"
            or _mounts_docker_sock(docker.get("volumes"))
        )
        if is_priv:
            for img in images:
                privileged.add(_image_repo(img))
    return privileged


def _expected_retired_files(entries: list[tuple[str, dict[str, Any]]]) -> set[str]:
    retired: set[str] = set()
    for rel, data in entries:
        status = str(data.get("status") or "").strip().lower()
        if status not in RETIRED:
            continue
        images = _service_images(data["docker"])
        if any("@sha256:" in img for img in images):
            retired.add(rel)
    return retired


def check_repo(root: pathlib.Path = ROOT) -> CheckResult:
    errors: list[str] = []

    renovate_path = root / "renovate.json"
    if not renovate_path.is_file():
        return CheckResult(errors=["renovate.json is missing"], matched_pins=0, unique_images=set())

    try:
        config = json.loads(renovate_path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        return CheckResult(errors=[f"renovate.json is invalid JSON: {exc}"], matched_pins=0, unique_images=set())

    if not isinstance(config, dict):
        return CheckResult(errors=["renovate.json root must be a JSON object"], matched_pins=0, unique_images=set())

    # 1. CodeRabbit-safe limits and manager restrictions.
    pr_hourly = config.get("prHourlyLimit")
    if isinstance(pr_hourly, bool) or pr_hourly != 1:
        errors.append(f"renovate.json must set prHourlyLimit to 1 (got {pr_hourly!r})")

    rebase_when = config.get("rebaseWhen")
    if rebase_when != "conflicted":
        errors.append(f"renovate.json must set rebaseWhen to 'conflicted' (got {rebase_when!r})")

    schedule = config.get("schedule")
    if schedule != ["* 0-5 * * 3"] or config.get("timezone", "UTC") != "UTC":
        errors.append(f"renovate.json must keep the Wednesday UTC schedule (got {schedule!r})")

    enabled_managers = config.get("enabledManagers")
    if not isinstance(enabled_managers, list) or set(enabled_managers) != REQUIRED_MANAGERS:
        errors.append(f"renovate.json enabledManagers must be {sorted(REQUIRED_MANAGERS)} (got {enabled_managers!r})")

    # 2. Dependabot must not manage docker or docker-compose.
    dependabot_path = root / ".github" / "dependabot.yml"
    if not dependabot_path.is_file():
        errors.append(".github/dependabot.yml is missing")
    else:
        dep_cfg = yaml.safe_load(dependabot_path.read_text(encoding="utf-8")) or {}
        updates = dep_cfg.get("updates") if isinstance(dep_cfg, dict) else None
        if not isinstance(updates, list):
            errors.append(".github/dependabot.yml must contain an updates list")
        else:
            for idx, entry in enumerate(updates):
                if not isinstance(entry, dict):
                    continue
                eco = str(entry.get("package-ecosystem") or "").strip().lower()
                if eco in FORBIDDEN_DEPENDABOT_ECOSYSTEMS:
                    errors.append(
                        f".github/dependabot.yml updates[{idx}] still configures package-ecosystem '{eco}'; "
                        "Renovate owns all Docker images"
                    )

    package_rules = config.get("packageRules")
    if not isinstance(package_rules, list):
        errors.append("renovate.json packageRules must be a list")
        package_rules = []

    # 1b. minimumReleaseAge rules must set minimumReleaseAgeBehaviour to timestamp-optional
    # so registries that omit release timestamps (e.g. GHCR) are not silently dropped.
    mra_rules = [r for r in package_rules if isinstance(r, dict) and "minimumReleaseAge" in r]
    if not mra_rules:
        errors.append("renovate.json must configure a minimumReleaseAge packageRule with timestamp-optional")
    else:
        for idx, rule in enumerate(mra_rules):
            if rule.get("minimumReleaseAge") != "3 days":
                errors.append("third-party versions must keep minimumReleaseAge of 3 days")
            behaviour = rule.get("minimumReleaseAgeBehaviour")
            if behaviour != "timestamp-optional":
                errors.append(
                    f"minimumReleaseAge packageRule[{idx}] must set minimumReleaseAgeBehaviour to "
                    f"'timestamp-optional' (got {behaviour!r})"
                )

    try:
        service_entries = _iter_service_files(root)
    except (ValueError, KeyError, TypeError, yaml.YAMLError) as exc:
        return CheckResult([f"invalid Desktop or web catalog: {exc}"], 0, set())

    # 3. Privileged earner images rule matches catalog.
    expected_priv = _expected_privileged_images(service_entries)
    # Mysterium is privileged but has its own group (dashboard approval for the
    # held file), so the privileged set is the union of both groups.
    priv_rules = {
        slug: [
            r
            for r in package_rules
            if isinstance(r, dict) and (r.get("groupSlug") == slug or r.get("groupName") == name)
        ]
        for slug, name in PRIVILEGED_GROUPS.items()
    }
    configured_priv: set[str] = set()
    for slug, rules in priv_rules.items():
        if len(rules) != 1:
            errors.append(f"renovate.json must have exactly one {slug} packageRule (found {len(rules)})")
            continue
        names = set(rules[0].get("matchPackageNames") or [])
        overlap = sorted(configured_priv & names)
        if overlap:
            errors.append(f"{slug} rule repeats images from another privileged group: {overlap}")
        configured_priv |= names
        if "security-review" not in (rules[0].get("addLabels") or []):
            errors.append(f"{slug} rule must add the 'security-review' label")
    if all(len(rules) == 1 for rules in priv_rules.values()) and configured_priv != expected_priv:
        missing = sorted(expected_priv - configured_priv)
        extra = sorted(configured_priv - expected_priv)
        errors.append(
            f"privileged-earner-images and mysterium rules disagree with services/: missing={missing}, extra={extra}"
        )

    # 3b. Socket proxy rule must carry the security-review label.
    sockguard_rules = [
        r
        for r in package_rules
        if isinstance(r, dict)
        and (
            r.get("groupSlug") == "sockguard"
            or r.get("groupName") == "socket proxy"
            or "codeswhat/sockguard" in (r.get("matchPackageNames") or [])
        )
    ]
    if len(sockguard_rules) != 1:
        errors.append(f"renovate.json must have exactly one sockguard packageRule (found {len(sockguard_rules)})")
    elif "security-review" not in (sockguard_rules[0].get("addLabels") or []):
        errors.append("sockguard packageRule must add the 'security-review' label")

    # 4. Retired catalog entries rule matches dead/dropped digest-pinned entries.
    expected_retired = _expected_retired_files(service_entries)
    retired_rules = [
        r
        for r in package_rules
        if isinstance(r, dict) and r.get("enabled") is False and "matchFileNames" in r and "matchUpdateTypes" not in r
    ]
    if len(retired_rules) != 1:
        errors.append(
            f"renovate.json must have exactly one disabled matchFileNames packageRule for retired entries "
            f"(found {len(retired_rules)})"
        )
        configured_retired: set[str] = set()
    else:
        configured_retired = set(retired_rules[0].get("matchFileNames") or [])
        if configured_retired != expected_retired:
            missing = sorted(expected_retired - configured_retired)
            extra = sorted(configured_retired - expected_retired)
            errors.append(f"retired catalog entries rule disagrees with services/: missing={missing}, extra={extra}")

    # Collect disabled package names (e.g., release-owned drumsergio/cashpilot{,-worker,-tunnel}).
    disabled_packages: set[str] = set()
    for rule in package_rules:
        if isinstance(rule, dict) and rule.get("enabled") is False and isinstance(rule.get("matchPackageNames"), list):
            for pkg in rule["matchPackageNames"]:
                if isinstance(pkg, str):
                    disabled_packages.add(pkg)

    # 5. Every tracked pinned Docker image is matched by dockerfile or customManagers.
    ignore_paths = [p for p in (config.get("ignorePaths") or []) if isinstance(p, str)]
    compiled_managers: list[tuple[list[re.Pattern[str]], list[re.Pattern[str]]]] = []
    for mgr in config.get("customManagers") or []:
        if not isinstance(mgr, dict) or mgr.get("customType") != "regex":
            continue
        if mgr.get("datasourceTemplate") != "docker":
            errors.append("image customManager must use the docker datasource")
        file_pats = [_compile_renovate_pattern(p) for p in (mgr.get("managerFilePatterns") or []) if isinstance(p, str)]
        str_pats = [_js_to_py_regex(p) for p in (mgr.get("matchStrings") or []) if isinstance(p, str)]
        compiled_managers.append((file_pats, str_pats))

    if (root / "SECURITY.md").exists():
        policy = (root / "SECURITY.md").read_text()
        if not any(
            match.groupdict().get("depName") == "codeswhat/sockguard"
            for paths, patterns in compiled_managers
            if any(path.search("SECURITY.md") for path in paths)
            for pattern in patterns
            for match in pattern.finditer(policy)
        ):
            errors.append("SECURITY.md sockguard version is not extracted")
    matched_pins = 0
    unique_images: set[str] = set()
    for occ in _scan_repo_pins(root):
        if occ.file in FIXTURES | expected_retired or occ.repo in RELEASE_OWNED:
            continue
        if _matches_ignore_path(occ.file, ignore_paths) or occ.repo in disabled_packages:
            errors.append(f"{occ.location}: managed image {occ.repo} ignored or disabled")
            continue

        if DOCKERFILE_NAME_RE.search(occ.file):
            if not DOCKERFILE_INSTRUCTION_RE.search(occ.text):
                errors.append(f"{occ.location}: pin in Dockerfile is not on a FROM/COPY --from line")
                continue
            if not occ.tag:
                errors.append(f"{occ.location}: untagged digest pin '{occ.repo}@{occ.digest}' in Dockerfile")
                continue
            matched_pins += 1
            unique_images.add(f"{occ.repo}:{occ.tag}")
            continue

        file_matched_mgrs = [
            str_pats for file_pats, str_pats in compiled_managers if any(fp.search(occ.file) for fp in file_pats)
        ]
        if not file_matched_mgrs:
            errors.append(
                f"{occ.location}: pinned image '{occ.repo}:{occ.tag}@{occ.digest}' is not matched by "
                "dockerfile manager or any customManager managerFilePatterns"
            )
            continue

        extracted = False
        for str_pats in file_matched_mgrs:
            for sp in str_pats:
                for m in sp.finditer(occ.text):
                    gd = m.groupdict()
                    if gd.get("depName") == occ.repo and gd.get("currentDigest") == occ.digest:
                        current_val = gd.get("currentValue") or ""
                        if not current_val:
                            errors.append(
                                f"{occ.location}: customManager matched untagged pin '{occ.repo}@{occ.digest}'"
                            )
                        elif current_val != occ.tag:
                            errors.append(f"{occ.location}: customManager extracted tag '{current_val}' != '{occ.tag}'")
                        extracted = True
                        break
                if extracted:
                    break
            if extracted:
                break

        if not extracted:
            errors.append(
                f"{occ.location}: file matched managerFilePatterns, but no matchStrings extracted "
                f"'{occ.repo}:{occ.tag}@{occ.digest}'"
            )
            continue

        matched_pins += 1
        unique_images.add(f"{occ.repo}:{occ.tag}")

    # 6. Validate BOTH drumsergio/cashpilot-* earner image versioning rules (3-part and 4-part)
    #    and verify that Renovate's regex captures order -r(N+1) > -rN (no optional build before revision).
    cp_versioning_rules = [
        r
        for r in package_rules
        if isinstance(r, dict)
        and isinstance(r.get("versioning"), str)
        and r["versioning"].startswith("regex:")
        and any("cashpilot-" in str(p) for p in (r.get("matchPackageNames") or []))
    ]
    if len(cp_versioning_rules) != 2:
        errors.append(
            f"renovate.json must have exactly two custom regex versioning rules for drumsergio/cashpilot-* "
            f"(3-part and 4-part; found {len(cp_versioning_rules)})"
        )
    compiled_cp_rules: list[tuple[dict[str, Any], list[re.Pattern[str]], re.Pattern[str]]] = []
    for idx, v_rule in enumerate(cp_versioning_rules):
        pkg_pats = [_compile_renovate_pattern(p) for p in (v_rule.get("matchPackageNames") or []) if isinstance(p, str)]
        ver_str = v_rule["versioning"]
        ver_re = _js_to_py_regex(ver_str[len("regex:") :])
        compiled_cp_rules.append((v_rule, pkg_pats, ver_re))

        # Reject optional `build` before `revision` (Renovate ignores `revision` when `build` is unmatched).
        if "revision" in ver_re.groupindex:
            if "build" not in ver_re.groupindex:
                errors.append(
                    f"cashpilot-* versioning rule[{idx}] ({ver_str!r}) uses 'revision' without 'build', "
                    "so Renovate ignores revision comparisons"
                )
            elif ver_re.fullmatch("1.2.3-r1") is not None:
                errors.append(
                    f"cashpilot-* versioning rule[{idx}] ({ver_str!r}) has optional 'build' before 'revision'; "
                    "split 3-part (-r<build>) and 4-part (.<build>-r<revision>) rules"
                )

        # Verify the rule's own regex strictly orders -r2 > -r1 on its target format.
        probe_pairs = (("1.2.3-r1", "1.2.3-r2"), ("1.2.3.4-r1", "1.2.3.4-r2"))
        matched_any_probe = False
        for v1, v2 in probe_pairs:
            k1 = _renovate_regex_version_key(ver_re, v1)
            k2 = _renovate_regex_version_key(ver_re, v2)
            if k1 is not None and k2 is not None:
                matched_any_probe = True
                if not (k2 > k1):
                    errors.append(
                        f"cashpilot-* versioning rule[{idx}] ({ver_str!r}) does not order {v2!r} > {v1!r} "
                        f"under Renovate regex comparison ({k2} <= {k1})"
                    )
        if not matched_any_probe:
            errors.append(
                f"cashpilot-* versioning rule[{idx}] ({ver_str!r}) did not match either 3-part or 4-part -rN probe"
            )

    if compiled_cp_rules:
        for rel, data in service_entries:
            for img in _service_images(data["docker"]):
                repo = _image_repo(img)
                if not repo.startswith("drumsergio/cashpilot-"):
                    continue
                if repo in disabled_packages:
                    continue
                matching = [
                    (v_rule, ver_re)
                    for v_rule, pkg_pats, ver_re in compiled_cp_rules
                    if any(pp.search(repo) for pp in pkg_pats)
                ]
                if len(matching) == 0:
                    errors.append(f"{rel}: '{repo}' is not matched by any cashpilot-* versioning rule")
                    continue
                if len(matching) > 1:
                    errors.append(f"{rel}: '{repo}' matches multiple cashpilot-* versioning rules ({len(matching)})")
                    continue
                v_rule, ver_re = matching[0]
                tag = _image_tag(img)
                cur_key = _renovate_regex_version_key(ver_re, tag)
                if cur_key is None:
                    errors.append(
                        f"{rel}: '{repo}:{tag}' does not match custom versioning regex {v_rule['versioning']!r}"
                    )
                    continue
                next_tag = _bump_revision_tag(tag)
                if next_tag is None:
                    errors.append(f"{rel}: '{repo}:{tag}' does not end with -r<N>")
                    continue
                next_key = _renovate_regex_version_key(ver_re, next_tag)
                if next_key is None or not (next_key > cur_key):
                    errors.append(
                        f"{rel}: '{repo}' versioning regex {v_rule['versioning']!r} does not order "
                        f"{next_tag!r} > {tag!r} ({next_key} <= {cur_key})"
                    )

    return CheckResult(errors=errors, matched_pins=matched_pins, unique_images=unique_images)


def main() -> int:
    if sys.argv[1:] == ["--inventory"]:
        print(json.dumps(inventory(ROOT)))
        return 0
    result = check_repo(ROOT)
    if result.errors:
        print("Renovate configuration check failed:", file=sys.stderr)
        for err in result.errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    print(
        f"Renovate configuration valid: {result.matched_pins} pinned occurrences across "
        f"{len(result.unique_images)} unique image tags matched cleanly."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

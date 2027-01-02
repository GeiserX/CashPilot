"""Every Docker image pin in the repository must agree on one digest.

When a service image or base image is bumped in one place, a forgotten copy in a
Rust fallback, a test literal, or a lab script silently drifts behind.
Dependabot moves the Dockerfiles; the other copies are moved by hand, and this
test names each one that was left.

Rules enforced across all tracked files (skipping historical changelogs and the
frozen ``rust/compat/`` parity fixtures):

1. No ``(repo, tag)`` may map to more than one ``@sha256:<64 hex>`` digest.
2. No ``repo`` may carry more than one ``(tag, digest)`` pin unless that repo is
   explicitly listed in ``ALLOWED_MULTI_TAG_REPOS`` (e.g. multi-arch tags or
   distinct OS base releases).
"""

from __future__ import annotations

import collections
import dataclasses
import fnmatch
import pathlib
import re
import subprocess

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]

# fleet_way_back.py and released-programs.sh test against a released version, so their pins stay.
SKIP_EXACT = frozenset(
    {"CHANGELOG.md", "UPGRADING.md", ".github/scripts/released-programs.sh", "tests/e2e/fleet_way_back.py"}
)
SKIP_PREFIXES = ("changelog.d/", "rust/compat/")

# Repos intentionally pinned to more than one tag across the repo.
# Rule 1 still applies to every (repo, tag) pair inside these repos.
ALLOWED_MULTI_TAG_REPOS: dict[str, str] = {
    "alpine": "lab/test scripts pin 3.22 while images/xmrig/Dockerfile pins 3.25",
    "debian": "the Desktop install tests run on Debian 12 and 13 (test_desktop_build.py) while images pin trixie-slim",
    "mysteriumnetwork/myst": "earlier_images keeps the pins of earlier releases (gated_images.rs checks the list)",
    "traffmonetizer/cli_v2": "separate per-architecture tags (latest, arm64v8, arm32v7)",
}

# One pin in one file may stay behind: the Secure VM script still runs the Python helper of this
# worker. Another file, another tag or another digest is a drift as before.
ALLOWED_PINS: frozenset[tuple[str, str, str]] = frozenset(
    {
        (
            "scripts/cashpilot-vm",
            "drumsergio/cashpilot-worker:3.7.0",
            "sha256:19a4f7df51e4f6ae5acb0a9c5156a7ee0a8c6c607312d03b4d7e5318f907719d",
        ),
    }
)

PIN_RE = re.compile(
    r"(?<![A-Za-z0-9._/@:-])"
    r"((?:[a-z0-9](?:[a-z0-9._-]*[a-z0-9])?(?::[0-9]+)?/)*[a-z0-9]+(?:[._-][a-z0-9]+)*(?:/[a-z0-9]+(?:[._-][a-z0-9]+)*)*)"
    r"(?::([A-Za-z0-9_][A-Za-z0-9_.-]{0,127}))?"
    r"@(sha256:[0-9a-f]{64})"
    r"(?![0-9a-f])"
)


@dataclasses.dataclass(frozen=True)
class PinOccurrence:
    repo: str
    tag: str
    digest: str
    file: str
    line: int

    @property
    def location(self) -> str:
        return f"{self.file}:{self.line}"


def _is_skipped(rel_path: str) -> bool:
    return rel_path in SKIP_EXACT or rel_path.startswith(SKIP_PREFIXES)


def scan_text(text: str, rel_path: str) -> list[PinOccurrence]:
    occurrences: list[PinOccurrence] = []
    for lineno, line in enumerate(text.splitlines(), 1):
        for match in PIN_RE.finditer(line):
            occurrences.append(
                PinOccurrence(
                    repo=match.group(1),
                    tag=match.group(2) or "",
                    digest=match.group(3),
                    file=rel_path,
                    line=lineno,
                )
            )
    return occurrences


def tracked_files(root: pathlib.Path = ROOT) -> list[str]:
    out = subprocess.check_output(["git", "ls-files", "-z"], cwd=root)
    return [p for p in out.decode("utf-8").split("\0") if p and not _is_skipped(p)]


def scan_repo(root: pathlib.Path = ROOT) -> list[PinOccurrence]:
    occurrences: list[PinOccurrence] = []
    for rel_path in tracked_files(root):
        path = root / rel_path
        if not path.is_file():
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        occurrences.extend(scan_text(text, rel_path))
    return occurrences


def find_pin_drifts(
    occurrences: list[PinOccurrence],
    *,
    allowed_multi_tag: dict[str, str] | None = None,
) -> list[str]:
    if allowed_multi_tag is None:
        allowed_multi_tag = ALLOWED_MULTI_TAG_REPOS

    by_repo_tag: dict[tuple[str, str], dict[str, list[str]]] = collections.defaultdict(
        lambda: collections.defaultdict(list)
    )
    by_repo: dict[str, dict[tuple[str, str], list[str]]] = collections.defaultdict(
        lambda: collections.defaultdict(list)
    )

    for occ in occurrences:
        if (occ.file, f"{occ.repo}:{occ.tag}", occ.digest) in ALLOWED_PINS:
            continue
        by_repo_tag[(occ.repo, occ.tag)][occ.digest].append(occ.location)
        by_repo[occ.repo][(occ.tag, occ.digest)].append(occ.location)

    drifts: list[str] = []

    for (repo, tag), digests in sorted(by_repo_tag.items()):
        if len(digests) > 1:
            ref = f"{repo}:{tag}" if tag else repo
            details = "; ".join(f"{digest} at {', '.join(locs)}" for digest, locs in sorted(digests.items()))
            drifts.append(f"digest drift for {ref}: {details}")

    for repo, pins in sorted(by_repo.items()):
        if repo in allowed_multi_tag or len(pins) <= 1:
            continue
        # Avoid duplicating errors already reported as same-(repo, tag) digest drift.
        distinct_tags = {tag for tag, _ in pins}
        if len(distinct_tags) <= 1:
            continue
        details = "; ".join(
            f"{(f':{tag}' if tag else '<untagged>')}@{digest} at {', '.join(locs)}"
            for (tag, digest), locs in sorted(pins.items())
        )
        drifts.append(f"tag/digest drift for {repo}: {details}")

    return drifts


def test_every_tracked_image_pin_is_consistent():
    drifts = find_pin_drifts(scan_repo())
    assert drifts == [], "Drifted Docker image pins found:\n" + "\n".join(f"  - {d}" for d in drifts)


def test_planted_fault_catches_disagreeing_digests():
    digest_a = "sha256:" + "a" * 64
    digest_b = "sha256:" + "b" * 64
    occurrences = [
        *scan_text(f"image: example/widget:1.2.3@{digest_a}\n", "services/example/widget.yml"),
        *scan_text(f"WIDGET = 'example/widget:1.2.3@{digest_b}'\n", "scripts/lab.sh"),
    ]
    drifts = find_pin_drifts(occurrences)
    assert len(drifts) == 1
    assert "example/widget:1.2.3" in drifts[0]
    assert digest_a in drifts[0]
    assert digest_b in drifts[0]


def test_planted_fault_catches_stale_tag_copy():
    digest_old = "sha256:" + "1" * 64
    digest_new = "sha256:" + "2" * 64
    occurrences = [
        *scan_text(f"FROM example/daemon:1.0.0@{digest_old}\n", "scripts/old.sh"),
        *scan_text(f"FROM example/daemon:1.0.1@{digest_new}\n", "Dockerfile.daemon"),
    ]
    drifts = find_pin_drifts(occurrences)
    assert len(drifts) == 1
    assert "example/daemon" in drifts[0]
    assert ":1.0.0@" in drifts[0]
    assert ":1.0.1@" in drifts[0]


def test_only_the_named_file_and_digest_may_stay_behind():
    ((file, image, digest),) = ALLOWED_PINS
    old = f"{image}@{digest}"
    now = scan_text(f"image: drumsergio/cashpilot-worker:9.9.9@sha256:{'a' * 64}\n", "rust/helper.rs")
    other = old[:-1] + ("0" if old[-1] != "0" else "1")
    assert find_pin_drifts([*now, *scan_text(f"X={old}\n", file)]) == []
    for where, pin in [("scripts/other.sh", old), (file, other), (file, old.replace(":3.7.0@", ":3.7.1@"))]:
        assert len(find_pin_drifts([*now, *scan_text(f"X={pin}\n", where)])) == 1, (where, pin)
    # An exception that nobody needs any more goes.
    assert any(f"{o.repo}:{o.tag}@{o.digest}" == old for o in scan_repo() if o.file == file)


def test_matching_digests_pass_cleanly():
    digest = "sha256:" + "c" * 64
    occurrences = [
        *scan_text(f"image: example/widget:1.2.3@{digest}\n", "services/example/widget.yml"),
        *scan_text(f"WIDGET = 'example/widget:1.2.3@{digest}'\n", "scripts/lab.sh"),
    ]
    assert find_pin_drifts(occurrences) == []


def test_mixed_version_restore_requires_the_identical_repository_and_digest(monkeypatch):
    from app import orchestrator

    digest = "sha256:" + "1" * 64
    old = f"example/agent@{digest}"
    new = f"example/agent:v1@{digest}"
    for pin, request in [(old, new), (new, old), (new, new)]:
        service = {"docker": {"image": pin}}
        monkeypatch.setattr(orchestrator, "get_service", lambda _slug, service=service: service)
        assert orchestrator.critical_spec_deviations("agent", f"docker.io/{request}", None, {}, {}) == []
        for bad in (request + "0", f"other/agent@{digest}", "example/agent:v1"):
            assert not orchestrator.catalog_image_matches("agent", bad)
    assert not orchestrator.catalog_image_matches("agent", f"example/agent:v2@{digest}")
    assert not orchestrator.catalog_image_matches("agent", f"example/agent:@{digest}")
    service["docker"]["image"] = "example/agent:v1"
    assert not orchestrator.catalog_image_matches("agent", old)


def test_storj_pin_refresh_keeps_translations_and_inserts_the_current_command():
    import yaml

    from app import catalog

    service = yaml.safe_load((ROOT / "services/storage/storj.yml").read_text())
    docker = service["docker"]
    refreshed = "storjlabs/storagenode:latest@sha256:" + "0" * 64
    assert docker["image"] in docker["setup"]
    docker["setup"] = docker["setup"].replace(docker["image"], refreshed)
    for locale in catalog.LOCALES:
        if locale == "en":
            continue
        translated = catalog.translate("storj.docker.setup", docker["setup"], locale)
        assert translated != docker["setup"], locale
        assert translated.split("docker run ")[1] == docker["setup"].split("docker run ")[1]


def unwatched_dockerfiles(files: list[str], watched: list[str]) -> list[str]:
    """The Dockerfiles in no directory that Dependabot's docker entry names."""
    return [
        f
        for f in files
        if "dockerfile" in pathlib.PurePosixPath(f).name.lower()
        and not any(fnmatch.fnmatchcase("/" + f.rpartition("/")[0], w) for w in watched)
    ]


def test_dependabot_watches_every_dockerfile_and_moves_all_copies_together():
    """The 4.0 images sat in a folder nothing watched, and one base image got one PR per folder."""
    updates = yaml.safe_load((ROOT / ".github" / "dependabot.yml").read_text(encoding="utf-8"))["updates"]
    docker = [u for u in updates if u["package-ecosystem"] == "docker"]
    assert len(docker) == 1
    files = tracked_files()
    assert "rust/packaging/docker/Dockerfile.socket-proxy" in files
    assert unwatched_dockerfiles(files, docker[0]["directories"]) == []
    assert unwatched_dockerfiles(files, ["/", "/images/*"]), "the check no longer sees a missing folder"
    versions = [g for g in docker[0]["groups"].values() if g.get("applies-to") != "security-updates"]
    assert versions == [{"group-by": "dependency-name", "patterns": ["*"]}]


def test_the_docs_name_the_sockguard_version_we_ship():
    """A bump changes what guards the Docker socket, so it must pass by the pages that describe it."""
    dockerfile = (ROOT / "rust" / "packaging" / "docker" / "Dockerfile.socket-proxy").read_text(encoding="utf-8")
    (version,) = re.findall(r"^FROM codeswhat/sockguard:([0-9.]+)@", dockerfile, re.M)
    for page in ("SECURITY.md", "docs/security-defaults.md"):
        named = re.findall(
            r"\[sockguard\]\([^)]+\) ([0-9]+\.[0-9]+\.[0-9]+)", (ROOT / page).read_text(encoding="utf-8")
        )
        assert named == [version], f"{page} names sockguard {named}, the image ships {version}"

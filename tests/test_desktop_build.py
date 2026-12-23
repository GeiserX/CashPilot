"""desktop-build.yml may build and check Desktop files, and nothing else.

A run of that workflow must never change anything outside itself: no tag, no public
file, no image, no attestation. The checks below read the workflow and the scripts it
runs. Each rule has one changed copy that must be refused.
"""

from __future__ import annotations

import re
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/desktop-build.yml"

ACTIONS = {
    "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
    "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9",
    "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333",
}
RUNNERS = {"ubuntu-24.04", "ubuntu-24.04-arm", "windows-latest", "macos-latest", "macos-26-intel"}
WORKFLOW_KEYS = {"name", "on", "permissions", "defaults", "env", "jobs"}
JOB_KEYS = {"name", "needs", "permissions", "runs-on", "timeout-minutes", "strategy", "env", "steps"}
STEP_KEYS = {"name", "if", "uses", "with", "env", "shell", "working-directory", "run"}
DOWNLOAD_KEYS = {"name", "pattern", "path", "merge-multiple"}  # no run or repository of its own
SHELLS = {"bash", "pwsh"}
CONDITIONS = {f"runner.os == '{system}'" for system in ("Linux", "macOS", "Windows")}
EXPRESSIONS = {
    "inputs.version || format('0.0.{0}', github.run_number)",
    "matrix.name",
    "matrix.os",
    "matrix.target",
    "runner.environment",
    "runner.temp",
}
# Words that rust/apps/desktop/tests/release_gate.rs reads as "this workflow publishes".
GATE_WORDS = ("release:", "tags:", "gh release", "softprops/action-gh-release")
# Refused in every command and in every script a step runs.
COMMANDS = {
    "a container tool": r"\b(docker|podman|buildah|buildx|skopeo|crane|oras|regctl)\b",
    "git": r"\bgit\b",
    "the GitHub command line": r"\bgh\b",
    "a GitHub address": r"\bgithub(usercontent)?\.com\b",
    "an attestation": r"\b(cosign|attest\w*|sigstore|rekor)\b",
    "a package upload": r"\b(cargo|npm|bun|pnpm|yarn|uv|twine|choco|gem)\s+(publish|push|upload)\b",
    "signing": r"\b(codesign|notarytool|stapler|signtool|APPLE_\w+|WINDOWS_SIGN\w*)\b",
    "a token": r"\b(GITHUB_TOKEN|GH_TOKEN|ACTIONS_RUNTIME_TOKEN|ACTIONS_ID_TOKEN\w*)\b",
    "an HTTP write": r"\bcurl\b[^\n]*\s(-X|--request|-d|--data\S*|-F|--form\S*|-T|--upload-file)\b|-Method\s+(Post|Put|Patch|Delete)\b",
}
SCRIPT = re.compile(r"[\w./-]+\.(?:sh|py|ps1)\b")
# These two hold publishing code or public addresses, so their use is fixed instead.
RELEASE_ASSETS = ".github/scripts/release-assets.sh"
RENDER_MANIFESTS = "rust/packaging/desktop/manifests/render.sh"


def _code(name: str, text: str) -> str:
    """The text of a script without its comments."""
    if name.endswith(".ps1"):
        text = re.sub(r"<#.*?#>", "", text, flags=re.S)
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def _command_problems(where: str, text: str) -> list[str]:
    return [f"{where}: {what}" for what, pattern in COMMANDS.items() if re.search(pattern, text, re.I)]


def _script_problems(where: str, step: dict) -> list[str]:
    run, found = step["run"], []
    for name in SCRIPT.findall(run):
        path = next((p for p in (ROOT / name, ROOT / "rust" / name) if p.is_file()), None)
        if path is None:
            found.append(f"{where}: unknown script {name}")
            continue
        path = path.resolve().relative_to(ROOT).as_posix()
        if path == RELEASE_ASSETS:
            verbs = set(re.findall(r"release-assets\.sh\s+(\S+)", run))
            if not verbs or not verbs <= {"render", "check"}:
                found.append(f"{where}: release-assets.sh {sorted(verbs)}")
        elif path == RENDER_MANIFESTS:
            if "DESKTOP_RENDER_ASSETS" not in step.get("env", {}):
                found.append(f"{where}: render.sh without local files")
        else:
            found += _command_problems(f"{where}: {name}", _code(name, (ROOT / path).read_text()))
    return found


def _step_problems(where: str, step: dict) -> list[str]:
    found = [f"{where}: step key {key}" for key in step.keys() - STEP_KEYS]
    if "if" in step and step["if"] not in CONDITIONS:
        found.append(f"{where}: condition {step['if']}")
    if step.get("shell", "bash") not in SHELLS:
        found.append(f"{where}: shell {step['shell']}")
    if "run" in step:
        found += _command_problems(where, _code("run.sh", step["run"])) + _script_problems(where, step)
    uses, options = step.get("uses"), step.get("with", {})
    if uses is None:
        return found
    if uses not in ACTIONS:
        found.append(f"{where}: action {uses}")
    elif uses.startswith("actions/checkout@") and options != {"persist-credentials": False}:
        found.append(f"{where}: checkout must not keep its token")
    elif uses.startswith("actions/upload-artifact@") and options.get("retention-days") != 1:
        found.append(f"{where}: files must be kept 1 day")
    elif uses.startswith("actions/download-artifact@") and options.keys() - DOWNLOAD_KEYS:
        found.append(f"{where}: files of another run")
    return found


def problems(text: str) -> list[str]:
    """Everything in a workflow text that desktop-build.yml may not do."""
    found = [f"gate word {word}" for word in GATE_WORDS if word in text]
    if re.search(r"\bsecrets\b", text, re.I):
        found.append("secrets")
    found += [
        f"expression {expression}"
        for expression in re.findall(r"\$\{\{\s*(.*?)\s*\}\}", text, re.S)
        if expression not in EXPRESSIONS
    ]
    # YAML 1.1 reads the bare key `on` as true.
    flow = {"on" if key is True else key: value for key, value in yaml.safe_load(text).items()}
    found += [f"workflow key {key}" for key in flow.keys() - WORKFLOW_KEYS]
    if flow["on"] != {
        "workflow_dispatch": None,
        "workflow_call": {"inputs": {"version": {"type": "string", "required": True}}},
        "push": {"branches": ["desktop-trial/**"]},
    }:
        found.append(f"triggers {flow['on']}")
    if flow.get("permissions") != {"contents": "read"}:
        found.append("workflow permissions")
    if flow.get("defaults", {}).get("run", {}).get("shell") != "bash":
        found.append("default shell")
    for name, job in flow["jobs"].items():
        found += [f"{name}: job key {key}" for key in job.keys() - JOB_KEYS]
        if job.get("permissions") != {"contents": "read"}:
            found.append(f"{name}: permissions")
        matrix = job.get("strategy", {}).get("matrix", {})
        if matrix.keys() - {"include"}:
            found.append(f"{name}: matrix must list every leg")
        runners = {job.get("runs-on")}
        if runners == {"${{ matrix.os }}"}:
            runners = {leg["os"] for leg in matrix["include"]}
        if not runners <= RUNNERS:
            found.append(f"{name}: runner {sorted(map(str, runners - RUNNERS))}")
        for number, step in enumerate(job.get("steps", []), 1):
            found += _step_problems(f"{name}, step {number}", step)
    return found


def test_the_workflow_only_builds_and_checks():
    assert problems(WORKFLOW.read_text()) == []


def test_the_desktop_build_is_visible_to_the_release_gate():
    # The gate reads workflow files, not scripts: a build moved into a script hides from it.
    assert "cargo build --locked --release -p cashpilot-desktop --features gui" in WORKFLOW.read_text()


CHECKOUT = "      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n"
JOB = "  frontend:\n"
READ = "    permissions:\n      contents: read\n"


def _step(command: str) -> tuple[str, str]:
    return CHECKOUT, f"      - run: {command}\n{CHECKOUT}"


CHANGES = {
    "tag trigger": ('    branches: ["desktop-trial/**"]\n', '    tags: ["v*"]\n', "triggers"),
    "main trigger": ('["desktop-trial/**"]', '["main"]', "triggers"),
    "pull request trigger": ("  workflow_dispatch:\n", "  workflow_dispatch:\n  pull_request_target:\n", "triggers"),
    "write permission for the workflow": (
        "permissions:\n  contents: read\n",
        "permissions:\n  contents: write\n",
        "workflow permissions",
    ),
    "write permission in a job": (READ, READ.replace("read", "write"), "frontend: permissions"),
    "a second permission in a job": (READ, f"{READ}      id-token: write\n", "frontend: permissions"),
    "a job without permissions": (READ, "", "frontend: permissions"),
    "a call of the image workflow": (
        JOB,
        f"  images:\n    uses: ./.github/workflows/build.yml\n{READ}{JOB}",
        "images: job key uses",
    ),
    "an environment": (JOB, f"{JOB}    environment: desktop-release\n", "frontend: job key environment"),
    "a job container": (JOB, f"{JOB}    container: alpine\n", "frontend: job key container"),
    "a self-hosted runner": ("runs-on: ubuntu-24.04\n", "runs-on: self-hosted\n", "frontend: runner"),
    "an unknown action": (CHECKOUT, f"      - uses: actions/cache@{'0' * 40}\n{CHECKOUT}", "action actions/cache"),
    "an action by tag": (CHECKOUT, "      - uses: actions/checkout@v7\n", "action actions/checkout@v7"),
    "a checkout that keeps its token": ("persist-credentials: false", "persist-credentials: true", "keep its token"),
    "files kept longer": ("retention-days: 1\n", "retention-days: 30\n", "kept 1 day"),
    "files of another run": (
        "          name: desktop-frontend\n          path: rust/apps/web/dist-desktop\n",
        "          name: desktop-frontend\n          run-id: 1\n",
        "files of another run",
    ),
    "a Docker Hub name": (*_step("echo ${{ secrets.DOCKERHUB_TOKEN }}"), "secrets"),
    "the job token": (*_step("echo ${{ github.token }}"), "expression github.token"),
    "a container tool": (*_step("docker push drumsergio/cashpilot:0.0.1"), "a container tool"),
    "a pushed commit": (*_step("git push origin HEAD:main"), ": git"),
    "a new tag": (*_step("git tag v0.0.1"), ": git"),
    "a new public version": (*_step("gh release create v0.0.1"), "gate word gh release"),
    "a write through the API": (*_step("gh api -X POST repos/o/r/git/refs"), "the GitHub command line"),
    "a write with curl": (*_step("curl -X POST https://example.org"), "an HTTP write"),
    "an attestation": (*_step("cosign attest-blob file"), "an attestation"),
    "an Apple name": (*_step("echo $APPLE_ID"), "signing"),
    "a package upload": (*_step("cargo publish"), "a package upload"),
    "the publishing half of a script": (
        *_step("bash .github/scripts/release-assets.sh ship v0.0.1 1 a b"),
        "release-assets.sh ['ship']",
    ),
    "a script that is not in the repository": (*_step("sh /tmp/other.sh"), "unknown script"),
    "a script that uses git": (*_step("bash .github/scripts/site-check.py"), "site-check.py: git"),
    "a word the release gate reads": (CHECKOUT, f"{CHECKOUT}          # fetch-tags: true\n", "gate word tags:"),
}


@pytest.mark.parametrize("change", CHANGES)
def test_every_rule_refuses_its_changed_copy(change):
    old, new, expected = CHANGES[change]
    text = WORKFLOW.read_text()
    assert old in text, f"the change for {change!r} no longer applies"
    found = problems(text.replace(old, new, 1))
    print(f"{change}: {found}")
    assert any(expected in problem for problem in found), found

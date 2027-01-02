"""desktop-build.yml may build and check Desktop files, and nothing else.

A run of that workflow must never change anything outside itself: no tag, no public
file, no image, no attestation. The checks below read the workflow and the scripts it
runs. Each rule has changed copies that must be refused.

A command that hides its name on purpose passes here. Against that, the protection is the
read-only token without credentials.
"""

from __future__ import annotations

import os
import re
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/desktop-build.yml"

ACTIONS = {
    "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
    "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9",
    "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333",
    "actions/setup-node@8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce",
}
RUNNERS = {
    "ubuntu-22.04",
    "ubuntu-22.04-arm",
    "ubuntu-24.04",
    "ubuntu-24.04-arm",
    "windows-latest",
    "windows-11-arm",
    "macos-latest",
    "macos-26-intel",
}
# The only job containers: the two current Debian versions, on which Raspberry Pi OS is built.
IMAGES = {
    "debian:12@sha256:b67460dbc208490b4a9bc304fbf64bdbba683ac535343686e2fe5639eeffd9e6",
    "debian:13@sha256:db311a288aef4e4e0a3c2c1de9a948150774c7a16ac449fc117c899faff8902c",
}
WORKFLOW_KEYS = {"name", "on", "permissions", "defaults", "env", "jobs"}
JOB_KEYS = {"name", "needs", "permissions", "runs-on", "container", "timeout-minutes", "strategy", "env", "steps"}
STEP_KEYS = {"name", "if", "uses", "with", "env", "shell", "working-directory", "run"}
DOWNLOAD_KEYS = {"name", "pattern", "path", "merge-multiple"}  # no run or repository of its own
SHELLS = {"bash", "pwsh"}
CONDITIONS = {f"runner.os == '{system}'" for system in ("Linux", "macOS", "Windows")}
EXPRESSIONS = {
    "inputs.version || format('0.0.{0}', github.run_number)",
    "matrix.image",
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
    "a GitHub address": r"\bgithub(usercontent)?\.com\b",
    "an attestation": r"\b(cosign|attest\w*|sigstore|rekor)\b",
    "a package upload": r"\b(cargo|npm|bun|pnpm|yarn|uv|twine|choco|gem)\s+(publish|push|upload)\b",
    "signing": r"\b(codesign|notarytool|stapler|signtool|APPLE_\w+|WINDOWS_SIGN\w*)\b",
}
# Refused in the whole workflow text, `env:` and comments included, and in every script.
CREDENTIALS = r"\b(secrets|github\.token|GITHUB_TOKEN|GH_TOKEN|ACTIONS_RUNTIME_TOKEN|ACTIONS_ID_TOKEN\w*)\b"
# A command that reaches the network is refused, whatever its options, unless its whole line is here.
NETWORK = r"\b(curl|wget|gh|ssh|scp|sftp|rsync|Invoke-RestMethod|Invoke-WebRequest|irm|iwr)\b"
NETWORK_LINES = {
    "curl.exe -fsSL --retry 5 --retry-all-errors -o $setup $url",  # nsis.ps1 checks its SHA-256
}
SCRIPT = re.compile(r"[\w./-]+\.(?:sh|py|ps1)\b")
# These two hold publishing code or public addresses, so their use is fixed instead.
RELEASE_ASSETS = ".github/scripts/release-assets.sh"
RELEASE_ASSETS_CALL = r"""\bbash (["']?)\.github/scripts/release-assets\.sh\1 (["']?)(?:render|check)\2(?=\s|$)"""
RENDER_MANIFESTS = "rust/packaging/desktop/manifests/render.sh"


def _code(text: str, powershell: bool) -> str:
    """The text of a script without its comments, each continued line joined as its shell joins it."""
    if powershell:
        text = re.sub(r"<#.*?#>", "", text, flags=re.S)
    # Comments go first: a comment that ends in a backslash does not continue.
    text = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
    return text.replace("`\n" if powershell else "\\\n", "")


def _command_problems(where: str, code: str) -> list[str]:
    found = [f"{where}: {what}" for what, pattern in COMMANDS.items() if re.search(pattern, code, re.I)]
    for line in code.splitlines():
        if re.search(NETWORK, line, re.I) and " ".join(line.split()) not in NETWORK_LINES:
            found.append(f"{where}: a network command")
    return found


def _script_problems(where: str, step: dict, run: str) -> list[str]:
    found = []
    for name in SCRIPT.findall(run):
        path = next((p for p in (ROOT / name, ROOT / "rust" / name) if p.is_file()), None)
        if path is None:
            found.append(f"{where}: unknown script {name}")
            continue
        path = path.resolve().relative_to(ROOT).as_posix()
        if path == RELEASE_ASSETS:
            continue  # problems() reads every mention of it.
        if path == RENDER_MANIFESTS:
            # render.sh reads an empty value as "download the public files".
            folder = str(step.get("env", {}).get("DESKTOP_RENDER_ASSETS") or "").strip()
            if not folder or re.search(r"\bDESKTOP_RENDER_ASSETS=|\bunset\b", run):
                found.append(f"{where}: render.sh without local files")
            continue
        code = _code((ROOT / path).read_text(), name.endswith(".ps1"))
        found += _command_problems(f"{where}: {name}", code)
        if re.search(CREDENTIALS, code, re.I):
            found.append(f"{where}: {name}: credentials")
        if "release-assets" in code:
            found.append(f"{where}: {name}: release-assets.sh")
    return found


def _step_problems(where: str, step: dict) -> list[str]:
    found = [f"{where}: step key {key}" for key in step.keys() - STEP_KEYS]
    if "if" in step and step["if"] not in CONDITIONS:
        found.append(f"{where}: condition {step['if']}")
    if step.get("shell", "bash") not in SHELLS:
        found.append(f"{where}: shell {step['shell']}")
    if "run" in step:
        code = _code(step["run"], step.get("shell") == "pwsh")
        found += _command_problems(where, code) + _script_problems(where, step, code)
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
    elif uses.startswith("actions/setup-node@") and options != {"node-version": "26", "package-manager-cache": False}:
        found.append(f"{where}: node with another version, a cache or a registry")
    return found


# What the Windows legs must run before their files are uploaded: the last lines of a step.
WINDOWS_CHECKS = {
    "the check of the portable file": [
        "./packaging/desktop/windows/check.ps1 -Candidate $exe -ExpectedVersion $env:VERSION"
        " -Arch ($env:NAME.Split('-')[1])",
        "./packaging/desktop/windows/open.ps1 -Application $exe",
    ],
    "the check of the setup": [
        "./packaging/desktop/windows/installer_check.ps1 -Installer $setup -Arch $arch -WrongInstaller $wrong",
    ],
}


def _windows_problems(steps: list[dict]) -> list[str]:
    """What lets a Windows file through without its check. Unknown step keys are refused elsewhere."""
    uploads = [n for n, step in enumerate(steps) if str(step.get("uses")).startswith("actions/upload-artifact@")]
    found = [] if len(uploads) == 1 and "if" not in steps[uploads[0]] else ["native: not one upload for every leg"]
    for what, commands in WINDOWS_CHECKS.items():
        # As the last lines, without indentation, they are in no block that can skip them or hide a failure.
        codes = [_code(step.get("run", ""), True).splitlines() for step in steps]
        places = [n for n, code in enumerate(codes) if code[-len(commands) :] == commands]
        if len(places) != 1:
            found.append(f"native: {what} is missing")
            continue
        step, code = steps[places[0]], codes[places[0]]
        if step.get("if") != "runner.os == 'Windows'":
            found.append(f"native: {what} has the condition {step.get('if')}")
        if step.get("shell") != "pwsh" or code[0] != "$ErrorActionPreference = 'Stop'":
            found.append(f"native: {what} does not stop at an error")
        if re.search(r"\b(exit|return|trap)\b|ErrorAction", "\n".join(code[1:]), re.I):
            found.append(f"native: {what} can end early")
        if any(upload < places[0] for upload in uploads):
            found.append(f"native: {what} comes after the upload")
    return found


def problems(text: str) -> list[str]:
    """Everything in a workflow text that desktop-build.yml may not do."""
    found = [f"gate word {word}" for word in GATE_WORDS if word in text]
    found += [f"credentials {name}" for name in re.findall(CREDENTIALS, text, re.I)]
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
        # As a mapping, a container can also have a login, options, ports and volumes.
        images = {str(job["container"])} if "container" in job else set()
        if images == {"${{ matrix.image }}"}:
            images = {str(leg.get("image")) for leg in matrix["include"]}
        if not images <= IMAGES:
            found.append(f"{name}: container {sorted(images - IMAGES)}")
        for number, step in enumerate(job.get("steps", []), 1):
            found += _step_problems(f"{name}, step {number}", step)
    found += _windows_problems(flow["jobs"]["native"]["steps"])
    # Counted over the whole text, so a mention in `env:` or behind a quote is seen too.
    runs = [_code(step.get("run", ""), False) for job in flow["jobs"].values() for step in job.get("steps", [])]
    calls = sum(len(re.findall(RELEASE_ASSETS_CALL, run)) for run in runs)
    if text.count("release-assets") != calls:
        found.append(f"release-assets.sh: {text.count('release-assets')} mentions, {calls} allowed calls")
    return found


def test_the_workflow_only_builds_and_checks():
    assert problems(WORKFLOW.read_text()) == []


def test_every_target_is_built_and_both_linux_files_open_in_both_debian_versions():
    jobs = yaml.safe_load(WORKFLOW.read_text())["jobs"]
    targets = [f"{system}-{arch}" for system in ("darwin", "linux", "windows") for arch in ("amd64", "arm64")]
    assert sorted(leg["name"] for leg in jobs["native"]["strategy"]["matrix"]["include"]) == targets
    opened = {(leg["name"], leg["image"]) for leg in jobs["open-debian"]["strategy"]["matrix"]["include"]}
    assert opened == {(name, image) for name in ("linux-amd64", "linux-arm64") for image in IMAGES}
    assert set(jobs["collect"]["needs"]) == {"start-program", "native", "open-debian"}


FOLDER = 'echo "CASHPILOT_START_PROGRAMS=$RUNNER_TEMP/start-programs" >> "$GITHUB_ENV"'


def start_program_problems(text: str) -> list[str]:
    """What lets an application out without both start programs in it. The build script of
    cashpilot-desktop-runtime checks the files, and a test of the application looks for them in it."""
    jobs = yaml.safe_load(text)["jobs"]
    made, native = jobs["start-program"], jobs["native"]
    found = []
    legs = {(leg["name"], leg["target"].split("-")[0]) for leg in made["strategy"]["matrix"]["include"]}
    if legs != {("linux-amd64", "x86_64"), ("linux-arm64", "aarch64")}:
        found.append(f"start programs {sorted(legs)}")
    check, upload = made["steps"][-2:]
    lines = check.get("run", "").splitlines()
    if [line.split()[:2] for line in lines] != [
        ["bash", "packaging/desktop/linux/start_program.sh"],
        ["cp", '"target/$TARGET/release/cashpilot-env"'],
    ] or not lines[1].endswith('"$RUNNER_TEMP/cashpilot-env-$NAME"'):
        found.append("not checked before it is kept")
    if upload.get("with") != {
        "name": "desktop-start-program-${{ matrix.name }}",
        "path": "${{ runner.temp }}/cashpilot-env-${{ matrix.name }}",
        "if-no-files-found": "error",
        "retention-days": 1,
    }:
        found.append("not kept")
    if "start-program" not in native["needs"]:
        found.append("built without waiting for them")
    steps = native["steps"]
    takes = {"pattern": "desktop-start-program-*", "merge-multiple": True, "path": "${{ runner.temp }}/start-programs"}
    order = [
        [n for n, step in enumerate(steps) if step.get("with") == takes and "if" not in step],
        [n for n, step in enumerate(steps) if step.get("run") == FOLDER and "if" not in step],
        [n for n, step in enumerate(steps) if step.get("run", "").startswith("cargo build --locked --release")],
        [n for n, step in enumerate(steps) if step.get("run", "").startswith("cargo test --locked --release")],
    ]
    if [len(places) for places in order] != [1, 1, 1, 1] or order != sorted(order):
        found.append(f"taken, named, built and tested in steps {order}")
    if text.count("CASHPILOT_START_PROGRAMS") != 1:
        found.append("the folder is named again")
    return found


def test_every_application_gets_both_start_programs():
    assert start_program_problems(WORKFLOW.read_text()) == []


@pytest.mark.parametrize(
    ("old", "new", "expected"),
    [
        (
            "            target: aarch64-unknown-linux-musl\n",
            "            target: x86_64-unknown-linux-musl\n",
            "programs",
        ),
        ("          bash packaging/desktop/linux/start_program.sh", "          echo", "not checked"),
        ("          name: desktop-start-program-", "          name: other-", "not kept"),
        ("needs: [frontend, start-program]", "needs: [frontend]", "without waiting"),
        ("          pattern: desktop-start-program-*", "          pattern: other-*", "taken, named"),
        (
            "      - name: Name the folder of the start programs\n",
            "      - name: Name the folder\n        if: runner.os == 'Linux'\n",
            "taken, named",
        ),
        (f"        run: {FOLDER}\n", "        run: echo\n", "taken, named"),
        ("      NAME: ${{ matrix.name }}\n", '      CASHPILOT_START_PROGRAMS: ""\n', "named again"),
    ],
)
def test_an_application_without_a_start_program_is_refused(old, new, expected):
    text = WORKFLOW.read_text()
    assert old in text
    found = start_program_problems(text.replace(old, new, 1))
    assert any(expected in problem for problem in found), found


def test_the_desktop_build_is_visible_to_the_release_gate():
    # The gate reads workflow files, not scripts: a build moved into a script hides from it.
    assert "cargo build --locked --release -p cashpilot-desktop --features gui" in WORKFLOW.read_text()


DEBIAN_12 = min(IMAGES)
CHECKOUT = "      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n"
JOB = "  frontend:\n"
READ = "    permissions:\n      contents: read\n"


RENDER_FOLDER = "          DESKTOP_RENDER_ASSETS: ${{ runner.temp }}/manifest-input\n"
CHECK_CALL = '          bash .github/scripts/release-assets.sh check "$RUNNER_TEMP/assets" desktop\n'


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
    "a job container": (JOB, f"{JOB}    container: alpine\n", "frontend: container"),
    "a job container by tag": (JOB, f"{JOB}    container: debian:12\n", "frontend: container"),
    "a job container with options": (JOB, f"{JOB}    container: {{ image: {DEBIAN_12} }}\n", "frontend: container"),
    "service containers": (
        JOB,
        f"{JOB}    services: {{ x: {{ image: {DEBIAN_12} }} }}\n",
        "frontend: job key services",
    ),
    "another image in the matrix": (
        f"            image: {DEBIAN_12}\n",
        "            image: alpine\n",
        "open-debian: container",
    ),
    "an image without its digest": (
        f"            image: {DEBIAN_12}\n",
        "            image: debian:12\n",
        "open-debian: container",
    ),
    "a leg without an image": (f"            image: {DEBIAN_12}\n", "", "open-debian: container"),
    "a larger runner": ("- os: ubuntu-22.04-arm\n", "- os: ubuntu-22.04-arm-16-cores\n", "native: runner"),
    "a self-hosted runner": ("runs-on: ubuntu-24.04\n", "runs-on: self-hosted\n", "frontend: runner"),
    "an unknown action": (CHECKOUT, f"      - uses: actions/cache@{'0' * 40}\n{CHECKOUT}", "action actions/cache"),
    "an action by tag": (CHECKOUT, "      - uses: actions/checkout@v7\n", "action actions/checkout@v7"),
    "a checkout that keeps its token": ("persist-credentials: false", "persist-credentials: true", "keep its token"),
    "files kept longer": ("retention-days: 1\n", "retention-days: 30\n", "kept 1 day"),
    "files of another run": (
        "          name: desktop-frontend\n          path: rust/apps/desktop/frontend/dist\n",
        "          name: desktop-frontend\n          run-id: 1\n",
        "files of another run",
    ),
    "node with a cache": ("package-manager-cache: false", "cache: npm", "a cache or a registry"),
    "node with a registry of its own": (
        "          package-manager-cache: false\n",
        "          package-manager-cache: false\n          registry-url: https://example.org\n",
        "a cache or a registry",
    ),
    "a Docker Hub name": (*_step("echo ${{ secrets.DOCKERHUB_TOKEN }}"), "credentials secrets"),
    "the job token": (*_step("echo ${{ github.token }}"), "credentials github.token"),
    "the job token in env": (CHECKOUT, f"{CHECKOUT}        env: {{ X: GITHUB_TOKEN }}\n", "credentials GITHUB_TOKEN"),
    "a container tool": (*_step("docker push drumsergio/cashpilot:0.0.1"), "a container tool"),
    "a pushed commit": (*_step("git push origin HEAD:main"), ": git"),
    "a new tag": (*_step("git tag v0.0.1"), ": git"),
    "a new public version": (*_step("gh release create v0.0.1"), "gate word gh release"),
    "a write through the API": (*_step("gh api -X POST repos/o/r/git/refs"), "a network command"),
    "a write with curl": (*_step("curl -X POST https://example.org"), "a network command"),
    "curl over two lines": (
        *_step("|\n          curl \\\n            -X POST https://example.org"),
        "a network command",
    ),
    "a command name over two lines": (
        *_step("|\n          cur\\\n          l https://example.org"),
        "a network command",
    ),
    "a package upload over two lines": (*_step("|\n          cargo \\\n            publish"), "a package upload"),
    "a comment that ends in a backslash": (*_step("|\n          # x \\\n          git push"), ": git"),
    "curl with an attached option": (*_step("curl -XPOST https://example.org"), "a network command"),
    "curl with a JSON body": (*_step("curl --json '{}' https://example.org"), "a network command"),
    "a write with wget": (*_step("wget --post-data='a=1' https://example.org"), "a network command"),
    "a copy with scp": (*_step('scp "$RUNNER_TEMP/assets/SHA256SUMS" files.example.org:/tmp/'), "a network command"),
    "a write with PowerShell": (
        *_step("Invoke-RestMethod -Uri https://example.org -Method:Post\n        shell: pwsh"),
        "a network command",
    ),
    "manifests from an empty folder name": (
        RENDER_FOLDER,
        '          DESKTOP_RENDER_ASSETS: ""\n',
        "render.sh without local files",
    ),
    "manifests without a folder name": (RENDER_FOLDER, "          OTHER: x\n", "render.sh without local files"),
    "an attestation": (*_step("cosign attest-blob file"), "an attestation"),
    "an Apple name": (*_step("echo $APPLE_ID"), "signing"),
    "a package upload": (*_step("cargo publish"), "a package upload"),
    "the publishing half of a script": (
        *_step("bash .github/scripts/release-assets.sh ship v0.0.1 1 a b"),
        "release-assets.sh: 3 mentions, 2 allowed calls",
    ),
    "the publishing half behind quotes": (
        CHECK_CALL,
        f'{CHECK_CALL}          bash ".github/scripts/release-assets.sh" ship v0.0.1 1 a b\n',
        "release-assets.sh: 3 mentions, 2 allowed calls",
    ),
    "the publishing half named in env": (
        RENDER_FOLDER,
        f"{RENDER_FOLDER}          TOOL: .github/scripts/release-assets.sh\n",
        "release-assets.sh: 3 mentions, 2 allowed calls",
    ),
    "a script that is not in the repository": (*_step("sh /tmp/other.sh"), "unknown script"),
    "a script that uses git": (*_step("bash .github/scripts/desktop-publish.sh"), "desktop-publish.sh: git"),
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


WINDOWS_IF = "        if: runner.os == 'Windows'\n"
STOP = "          $ErrorActionPreference = 'Stop'\n"
WINDOWS_CHANGES = {
    "the step is removed": (lambda step, last: "", "is missing"),
    "the command is removed": (lambda step, last: step.replace(last, ""), "is missing"),
    "the command is a comment": (lambda step, last: step.replace(last, f"          # {last.strip()}\n"), "is missing"),
    "the command never runs": (
        lambda step, last: step.replace(last, f"          if ($false) {{\n{last}          }}\n"),
        "is missing",
    ),
    "its failure is caught": (
        lambda step, last: step.replace(last, f"          try {{ {last.strip()} }} catch {{ }}\n"),
        "is missing",
    ),
    "another condition": (
        lambda step, last: step.replace(WINDOWS_IF, WINDOWS_IF.replace("Windows", "Linux")),
        "has the condition runner.os == 'Linux'",
    ),
    "no condition": (lambda step, last: step.replace(WINDOWS_IF, ""), "has the condition None"),
    "a condition that is never true": (
        lambda step, last: step.replace(WINDOWS_IF, "        if: false\n"),
        "has the condition False",
    ),
    "a failure that does not count": (
        lambda step, last: step.replace(WINDOWS_IF, f"{WINDOWS_IF}        continue-on-error: true\n"),
        "step key continue-on-error",
    ),
    "errors do not stop it": (lambda step, last: step.replace(STOP, ""), "does not stop at an error"),
    "another shell": (lambda step, last: step.replace("shell: pwsh", "shell: bash"), "does not stop at an error"),
    "it ends before the command": (lambda step, last: step.replace(STOP, f"{STOP}          exit 0\n"), "can end early"),
}


def _windows_step(what: str) -> tuple[str, str, str]:
    """The workflow, the text of the step that runs a check, and the last line of that step."""
    text = WORKFLOW.read_text()
    last = f"          {WINDOWS_CHECKS[what][-1]}\n"
    assert text.count(last) == 1, f"{what} is not in the workflow"
    end = text.index(last) + len(last)
    return text, text[text.rindex("      - name: ", 0, end) : end], last


@pytest.mark.parametrize("change", WINDOWS_CHANGES)
@pytest.mark.parametrize("what", WINDOWS_CHECKS)
def test_the_windows_files_cannot_be_uploaded_without_their_checks(what, change):
    text, step, last = _windows_step(what)
    edit, expected = WINDOWS_CHANGES[change]
    assert edit(step, last) != step, f"the change for {change!r} no longer applies"
    found = problems(text.replace(step, edit(step, last)))
    assert any(expected in problem for problem in found), found


@pytest.mark.parametrize("what", WINDOWS_CHECKS)
def test_the_windows_checks_come_before_the_upload(what):
    text, step, _ = _windows_step(what)
    rest = text.replace(step, "")
    end = rest.index("\n\n", rest.index("          name: desktop-file-${{ matrix.name }}\n")) + 1
    assert problems(rest[:end] + step + rest[end:]) == [f"native: {what} comes after the upload"]


def test_the_upload_of_the_checked_files_is_the_only_one_in_every_leg():
    text, step, _ = _windows_step("the check of the portable file")
    upload = "      - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9\n"
    upload += "        with:\n          name: early\n          path: x\n          retention-days: 1\n"
    found = problems(text.replace(step, upload + step))
    assert "native: not one upload for every leg" in found
    assert "native: the check of the portable file comes after the upload" in found


@pytest.mark.parametrize("script", ["check.ps1", "open.ps1", "installer_check.ps1"])
def test_each_windows_check_is_missed_when_it_is_dropped(script):
    text = WORKFLOW.read_text()
    lines = text.splitlines(keepends=True)
    calls = [line for line in lines if line.startswith(f"          ./packaging/desktop/windows/{script} ")]
    assert len(calls) == 1, f"{script} is called {len(calls)} times"
    what = "the check of the setup" if script == "installer_check.ps1" else "the check of the portable file"
    assert problems(text) == []
    assert problems(text.replace(calls[0], "")) == [f"native: {what} is missing"]


def _set_version(tmp_path, version, cargo):
    """Run version.sh on a small workspace, with `cargo` as the body of a stand-in for cargo."""
    script = tmp_path / "rust/packaging/desktop/version.sh"
    script.parent.mkdir(parents=True)
    script.write_text((ROOT / "rust/packaging/desktop/version.sh").read_text())
    (tmp_path / "rust/Cargo.toml").write_text('[workspace.package]\nversion = "0.1.0"\n')
    (tmp_path / "rust/Cargo.lock").write_text("old lock\n")
    tool = tmp_path / "bin/cargo"
    tool.parent.mkdir()
    tool.write_text(f"#!/bin/sh\n{cargo}\n")
    tool.chmod(0o755)
    env = {**os.environ, "PATH": f"{tool.parent}:{os.environ['PATH']}", "GITHUB_ENV": str(tmp_path / "env")}
    result = subprocess.run(["bash", script, version], env=env, capture_output=True, text=True)
    print(result.returncode, result.stdout, result.stderr)
    files = {path.name: path.read_text() for path in (tmp_path / "rust").iterdir() if path.is_file()}
    return result.returncode, files, (tmp_path / "env").exists()


UNCHANGED = {"Cargo.toml": '[workspace.package]\nversion = "0.1.0"\n', "Cargo.lock": "old lock\n"}


def test_a_version_is_set_in_both_files(tmp_path):
    code, files, stamped = _set_version(tmp_path, "1.2.3", "echo new lock > Cargo.lock")
    assert (code, stamped) == (0, True)
    assert files == {"Cargo.toml": '[workspace.package]\nversion = "1.2.3"\n', "Cargo.lock": "new lock\n"}


def test_a_failed_lock_step_leaves_both_files_as_they_were(tmp_path):
    assert _set_version(tmp_path, "1.2.3", "echo half > Cargo.lock; exit 7") == (7, UNCHANGED, False)


@pytest.mark.parametrize("version", ["v1.2.3", "1.2", "01.2.3", ""])
def test_a_wrong_version_stops_before_any_change(tmp_path, version):
    assert _set_version(tmp_path, version, "echo half > Cargo.lock") == (2, UNCHANGED, False)

"""desktop-release.yml signs the Desktop files.

It must start only by hand, on main, and only its signing step may read the Apple secrets.
The steps of its signing job run here as they are, with fixtures/fake_apple.py in place of
the Apple commands.
"""

from __future__ import annotations

import base64
import json
import os
import plistlib
import re
import subprocess
import sys
import zipfile
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/desktop-release.yml"
SIGN = "rust/packaging/desktop/macos/sign.sh"
TEXT = WORKFLOW.read_text(encoding="utf-8")
# YAML 1.1 reads the bare key `on` as true.
FLOW = {"on" if key is True else key: value for key, value in yaml.safe_load(TEXT).items()}
JOBS = FLOW["jobs"]


def _step(job, **match):
    (step,) = [s for s in JOBS[job]["steps"] if all(s.get(k) == v for k, v in match.items())]
    return step


def test_it_starts_only_by_hand_on_main_of_this_repository():
    assert set(FLOW["on"]) == {"workflow_dispatch"}
    assert JOBS["version"]["if"] == "github.repository_id == '1191597368' && github.ref == 'refs/heads/main'"
    # Every other job waits for that one, so its condition holds for all of them.
    for name, job in JOBS.items():
        assert name == "version" or "version" in job["needs"], name
    assert "GeiserX/" not in TEXT


@pytest.mark.parametrize(
    ("ref", "goes_on"),
    [("refs/heads/main", True), ("refs/heads/MAIN", False), ("refs/heads/x", False), ("refs/tags/main", False)],
)
def test_the_first_step_admits_only_the_exact_branch_main(ref, goes_on):
    # The condition of the job compares without regard to case, so MAIN passes it.
    first = JOBS["version"]["steps"][0]
    assert set(first) == {"name", "run"}
    env = {"PATH": "/usr/bin:/bin", "GITHUB_REF": ref}
    run = subprocess.run(["bash", "-eo", "pipefail", "-c", first["run"]], env=env, capture_output=True)
    assert (run.returncode == 0) == goes_on


def test_every_action_is_pinned_and_no_failure_is_ignored():
    for name, job in JOBS.items():
        assert "continue-on-error" not in job, name
        assert "always()" not in str(job) and "failure()" not in str(job), name
        for step in job.get("steps", []):
            assert "continue-on-error" not in step, step
            assert "uses" not in step or re.fullmatch(r"actions/[a-z-]+@[0-9a-f]{40}", step["uses"]), step
    assert JOBS["build"]["uses"] == "./.github/workflows/desktop-build.yml"
    assert set(JOBS["sign-macos"]["needs"]) == {"version", "build"}
    assert set(JOBS["files"]["needs"]) == {"version", "build", "sign-macos"}


def test_the_apple_secrets_reach_only_the_signing_step():
    assert JOBS["sign-macos"]["environment"] == "desktop-release"
    names = set(re.findall(r"secrets\.(\w+)", TEXT))
    signing = _step("sign-macos", name="Sign, notarize and staple the application")
    assert set(signing["env"]) == names and all(name.startswith("APPLE_") for name in names)
    # No other mention: not `secrets: inherit`, and not a second step that reads one.
    uses = [line for line in TEXT.splitlines() if re.search(r"\bsecrets\b", line) and not line.lstrip().startswith("#")]
    assert len(uses) == len(names)
    script = (ROOT / SIGN).read_text()
    wanted = re.search(r"for name in ((?:APPLE_\w+ ?)+)", script).group(1).split()
    assert set(wanted) == names


def test_the_unsigned_macos_files_never_reach_the_release_files():
    patterns = [s["with"]["pattern"] for s in JOBS["files"]["steps"] if "download-artifact" in s.get("uses", "")]
    assert patterns == ["desktop-file-linux-*", "desktop-file-windows-*", "desktop-signed-darwin-*"]
    # The signing job reads the unsigned file from one folder and uploads only the other one.
    moved = [s["with"] for s in JOBS["sign-macos"]["steps"] if "-artifact@" in s.get("uses", "")]
    assert [(step["name"], step["path"]) for step in moved] == [
        ("desktop-file-${{ matrix.name }}", "${{ runner.temp }}/unsigned"),
        ("desktop-signed-${{ matrix.name }}", "${{ runner.temp }}/signed/"),
    ]


def test_both_macos_files_are_signed_and_opened_on_their_own_processor():
    assert JOBS["sign-macos"]["strategy"]["matrix"]["include"] == [
        {"os": "macos-latest", "name": "darwin-arm64"},
        {"os": "macos-26-intel", "name": "darwin-amd64"},
    ]


def test_a_job_that_can_write_is_visible_to_the_release_gate():
    # rust/apps/desktop/tests/release_gate.rs reads workflow files, not scripts. A publishing
    # job that hides its command in a script would ship parts that are not ready.
    writers = [name for name, job in JOBS.items() if job["permissions"].get("contents") == "write"]
    assert FLOW["permissions"] == {"contents": "read"} and writers == ["publish"]
    assert any("gh release " in step.get("run", "") for step in JOBS["publish"]["steps"])


@pytest.mark.parametrize(
    ("tag", "version"),
    [
        ("v4.0.0", "4.0.0"),
        ("v4.0.1", "4.0.1"),
        ("v10.2.0", "10.2.0"),
        ("v3.9.9", None),
        ("v0.4.0", None),
        ("4.0.0", None),
        ("v4.0", None),
        ("v04.0.0", None),
        ("v4.0.0-rc.1", None),
        ("v4.0.0\nx", None),
        ("v3.0.0\nv4.0.0", None),
    ],
)
def test_only_a_version_tag_is_accepted(tmp_path, tag, version):
    out = tmp_path / "out"
    env = {"PATH": "/usr/bin:/bin", "TAG": tag, "GITHUB_OUTPUT": str(out)}
    run = subprocess.run(["bash", "-eo", "pipefail", "-c", _step("version", id="read")["run"]], env=env)
    assert (run.returncode == 0) == (version is not None)
    assert not version or out.read_text() == f"version={version}\n"


@pytest.mark.parametrize(
    ("listed", "chosen"),
    [
        ('  1) {A} "Developer ID Application: Exämple Owner (624WUVM8B4)"', "A" * 40),
        ('  1) {B} "Apple Development: X (624WUVM8B4)"\n  2) {A} "Developer ID Application: X (624WUVM8B4)"', "A" * 40),
        ('  1) {B} "Developer ID Application: X (7GC689BNQJ)"', ""),
        ("     0 valid identities found", ""),
    ],
)
def test_the_signing_identity_is_found_by_team_and_not_by_name(listed, chosen):
    (line,) = [x for x in (ROOT / SIGN).read_text().splitlines() if "security find-identity" in x]
    answer = listed.replace("{A}", "A" * 40).replace("{B}", "B" * 40)
    script = f'TEAM=624WUVM8B4 keychain=x\nsecurity() {{ printf "%s\\n" "$ANSWER"; }}\n{line}\nprintf %s "$identity"'
    for locale in ("C", "en_US.UTF-8"):
        env = {"PATH": "/usr/bin:/bin", "ANSWER": answer, "LC_ALL": locale}
        run = subprocess.run(["bash", "-eo", "pipefail", "-c", script], env=env, capture_output=True, text=True)
        assert (run.returncode, run.stdout) == (0, chosen), run.stderr


OURS = ["A" * 40, "Developer ID Application: Exämple Owner (624WUVM8B4)", "624WUVM8B4"]
OTHER_TEAM = ["B" * 40, "Developer ID Application: X (7GC689BNQJ)", "7GC689BNQJ"]
SECRETS = ("APPLE_CERTIFICATE", "APPLE_CERTIFICATE_PASSWORD", "APPLE_ID", "APPLE_PASSWORD", "APPLE_TEAM_ID")
TOOLS = ("codesign", "ditto", "lipo", "osascript", "plutil", "screencapture", "security", "spctl", "xcrun")


class Mac:
    """The signing job of one processor, on a computer whose Apple commands are stand-ins."""

    def __init__(self, tmp: Path, name="darwin-arm64"):
        self.tmp, self.name, self.state = tmp, name, tmp / "fake"
        for folder in ("bin", "fake", "unsigned"):
            (tmp / folder).mkdir()
        fake = ROOT / "tests/fixtures/fake_apple.py"
        scripts = {tool: f'exec "{sys.executable}" -IS "{fake}" {tool} "$@"' for tool in TOOLS}
        # open.sh waits 20 times for a second, and takes the macOS way on every computer here.
        for tool, line in (scripts | {"sleep": "exec /bin/sleep 0.01", "uname": "echo Darwin"}).items():
            (tmp / "bin" / tool).write_text(f"#!/bin/sh\n{line}\n")
            (tmp / "bin" / tool).chmod(0o755)
        self.certificate(OTHER_TEAM, OURS)
        (self.state / "search").write_text('["/a b/login.keychain-db"]')
        self.env = {**os.environ, "PATH": f"{tmp / 'bin'}:{os.environ['PATH']}", "CI": "true", "RUNNER_TEMP": str(tmp)}
        self.env |= {"FAKE": str(self.state), "NAME": name, "VERSION": "4.0.0"}
        self.secrets = {secret: secret.lower() for secret in SECRETS} | {"APPLE_TEAM_ID": "624WUVM8B4"}
        self.secrets["APPLE_CERTIFICATE"] = base64.b64encode(b"certificate").decode()
        self.pack()

    def certificate(self, *identities):
        (self.state / "certificate").write_text(json.dumps(identities))

    def pack(self, arch=None, version="4.0.0", identifier="com.wails.cashpilot-desktop", extra=()):
        arch = arch or {"darwin-arm64": "arm64", "darwin-amd64": "x86_64"}[self.name]
        program = f'#!/bin/sh\n# built for {arch}\necho "$0" > "$FAKE/opened"\nexec /bin/sleep 60\n'
        info = {"CFBundleShortVersionString": version, "CFBundleIdentifier": identifier}
        with zipfile.ZipFile(self.tmp / f"unsigned/CashPilot-Desktop-{self.name}.zip", "w") as archive:
            for path, data in [
                ("cashpilot-desktop.app/Contents/MacOS/CashPilot Desktop", program),
                ("cashpilot-desktop.app/Contents/Info.plist", plistlib.dumps(info)),
                *((path, "x") for path in extra),
            ]:
                entry = zipfile.ZipInfo(path)
                # The file type counts too: an entry without it is no regular file.
                entry.external_attr = (0o100755 if "/MacOS/" in path else 0o100644) << 16
                archive.writestr(entry, data)

    def run(self, **env):
        """Run the steps in their order, up to the first that fails. True: the files are uploaded."""
        for step in JOBS["sign-macos"]["steps"]:
            if "upload-artifact" in step.get("uses", ""):
                return True
            # Asks GitHub, not the Mac: test_desktop_publish.py runs that one.
            if "run" not in step or step.get("name") == "Stop an accidental second build":
                continue
            values = {name: self.secrets[name] for name in step.get("env", {})}
            assert all(step["env"][name] == f"${{{{ secrets.{name} }}}}" for name in values)
            command = ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"]]
            done = subprocess.run(command, cwd=ROOT, env={**self.env, **values, **env}, capture_output=True, text=True)
            self.output = done.stdout + done.stderr
            print(step["name"], done.returncode, self.output)
            if done.returncode:
                return False
        raise AssertionError("the job uploads nothing")

    def signed(self):
        return [path.name for path in (self.tmp / "signed").glob("*")]

    def calls(self):
        return [json.loads(line) for line in (self.state / "calls").read_text().splitlines()]


@pytest.fixture
def mac(tmp_path):
    mac = Mac(tmp_path)
    yield mac
    # Whatever happened: no certificate, keychain or copy of the application stays.
    assert not list(tmp_path.glob("cashpilot-*"))


@pytest.mark.parametrize("name", ["darwin-arm64", "darwin-amd64"])
def test_the_signing_job_uploads_a_signed_notarized_and_opened_application(tmp_path, name):
    mac = Mac(tmp_path, name)
    assert mac.run()
    assert mac.signed() == [f"CashPilot-Desktop-{name}.zip"]
    with zipfile.ZipFile(tmp_path / f"signed/CashPilot-Desktop-{name}.zip") as archive:
        signature = json.loads(archive.read("cashpilot-desktop.app/Contents/_CodeSignature/CodeResources"))
        assert archive.read("cashpilot-desktop.app/Contents/CodeResources")  # The ticket.
        program = archive.getinfo("cashpilot-desktop.app/Contents/MacOS/CashPilot Desktop")
        assert program.external_attr >> 16 == 0o100755
    signature.pop("files")
    assert signature == {
        "name": OURS[1],
        "team": "624WUVM8B4",
        "runtime": True,
        "timestamp": True,
        "identifier": "com.wails.cashpilot-desktop",
    }
    lines = [line for line, _ in mac.calls()]
    assert any(
        re.fullmatch(r"codesign --verify --deep --strict .*/verify\.\w+/cashpilot-desktop\.app", x) for x in lines
    )
    # The program that opened came out of the signed file, in the folder of open.sh.
    opened = (mac.state / "opened").read_text()
    assert re.search(r"/cashpilot-open\.\w+/cashpilot-desktop\.app/Contents/MacOS/CashPilot Desktop$", opened)
    assert (
        f"ditto -x -k {tmp_path}/signed/CashPilot-Desktop-{name}.zip {opened.split('/cashpilot-desktop.app')[0]}"
        in lines
    )
    # The new keychain comes first, and those the user had stay behind it.
    search = json.loads((mac.state / "search").read_text())
    assert len(search) == 2 and search[1] == "/a b/login.keychain-db"
    # No command after the import can read a secret from its environment.
    imported = next(i for i, line in enumerate(lines) if line.startswith("security import"))
    assert all(not names for _, names in mac.calls()[imported + 1 :])


def test_a_wrong_certificate_or_application_is_refused(mac):
    for change, reason in [
        (lambda: mac.certificate(OTHER_TEAM), "no valid Developer ID Application identity"),
        (lambda: mac.certificate(OURS) or mac.pack(identifier="com.example.app"), "is not signed as com.wails"),
        (lambda: mac.pack(version="4.0.1"), "is not version 4.0.0"),
        (lambda: mac.pack(arch="x86_64"), "is not built for arm64 only"),
        (lambda: mac.pack(extra=["other.app/x"]), "must hold only cashpilot-desktop.app"),
    ]:
        change()
        assert not mac.run() and reason in mac.output
        assert mac.signed() == [] and not (mac.state / "opened").exists()
        (mac.tmp / "signed").rmdir()


@pytest.mark.parametrize("secret", SECRETS)
def test_an_empty_secret_stops_before_any_apple_command(mac, secret):
    mac.secrets[secret] = ""
    assert not mac.run() and f"{secret} is not set" in mac.output
    assert not (mac.state / "calls").exists()


def test_the_account_for_notarization_must_be_of_our_team(mac):
    mac.secrets["APPLE_TEAM_ID"] = "7GC689BNQJ"
    assert not mac.run() and "APPLE_TEAM_ID is not 624WUVM8B4" in mac.output
    assert not (mac.state / "calls").exists()


ACCEPTED = '{"id": "1", "status": "Accepted"}'


@pytest.mark.parametrize(
    ("answer", "code"),
    [
        (ACCEPTED, "1"),
        (f"{ACCEPTED}\nnot JSON", "0"),
        (f"{ACCEPTED}\n{ACCEPTED}", "0"),
        (f"[{ACCEPTED}]", "0"),
        ('{"id": "1", "status": "Invalid"}', "0"),
        ('{"id": "1", "status": "In Progress"}', "0"),
        ("", "0"),
    ],
)
def test_only_one_complete_answer_of_a_successful_command_counts_as_accepted(mac, answer, code):
    # The stand-in for Apple hands out the ticket when "Accepted" is in the answer, so only
    # the script can refuse these.
    assert not mac.run(FAKE_ANSWER=answer, FAKE_ANSWER_EXIT=code)
    assert "Apple did not accept the application" in mac.output
    assert mac.signed() == []


# Each command that must not fail unseen. "verify." is the folder of the packed file's check.
@pytest.mark.parametrize(
    "command",
    [
        "^security create-keychain",
        "^security import",
        "^security set-key-partition-list",
        "^security list-keychains -d user$",
        "^security list-keychains -d user -s",
        "^security find-identity",
        "^codesign --force",
        "^ditto -c .*notarize.zip$",
        "^xcrun stapler staple",
        "^ditto -c .*darwin-arm64.zip$",
        "^ditto -x .*/verify\\.",
        "^plutil .*/verify\\.",
        "^lipo .*/verify\\.",
        "^codesign --verify --deep --strict .*/verify\\.",
        "^codesign --verify -R=.*/verify\\.",
        "^codesign -dvv .*/verify\\.",
        "^xcrun stapler validate .*/verify\\.",
        "^spctl --assess --type execute .*/verify\\.",
    ],
)
def test_a_failed_command_never_leaves_a_file_to_upload(mac, command):
    assert not mac.run(FAKE_FAIL=command)
    assert mac.signed() == [] and not (mac.state / "opened").exists()


def test_the_packed_file_itself_is_checked(mac):
    assert not mac.run(FAKE_PACK="loses the ticket")
    assert "no notarization ticket is stapled" in mac.output and mac.signed() == []


def test_a_signed_application_that_shows_no_window_is_not_uploaded(mac):
    assert not mac.run(FAKE_FAIL="^osascript")

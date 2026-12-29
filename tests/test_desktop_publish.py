"""desktop-release.yml adds the Desktop files to a public release, and only adds.

The steps of its publishing jobs run here as they are, with fixtures/fake_github.py in place
of gh. Every call is made to fail once, and every state of the release in between is checked.
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/desktop-release.yml"
TEXT = WORKFLOW.read_text(encoding="utf-8")
# YAML 1.1 reads the bare key `on` as true.
FLOW = {"on" if key is True else key: value for key, value in yaml.safe_load(TEXT).items()}
JOBS = FLOW["jobs"]
TAG = "v99.1.0"
SUMS = "CashPilot-Desktop-SHA256SUMS"
PROVENANCE = "CashPilot-Desktop-provenance.intoto.jsonl"
# The eight build files a release publishes, in the order release-assets.sh lists them (macOS and
# Linux first, then the four Windows builds). ARCHIVES[:2] are the macOS files the cask uses.
ARCHIVES = [
    "CashPilot-Desktop-darwin-amd64.zip",
    "CashPilot-Desktop-darwin-arm64.zip",
    "CashPilot-Desktop-linux-amd64.tar.gz",
    "CashPilot-Desktop-linux-arm64.tar.gz",
    "CashPilot-Desktop-windows-amd64-setup.exe",
    "CashPilot-Desktop-windows-amd64.exe",
    "CashPilot-Desktop-windows-arm64-setup.exe",
    "CashPilot-Desktop-windows-arm64.exe",
]
DESKTOP = [*ARCHIVES, PROVENANCE, SUMS]
OLD_COMPOSE = ["docker-compose.old-compose.yml", "docker-compose.worker.old-compose.yml"]
SERVER = ["SHA256SUMS", "attestation.sigstore.json", "docker-compose.worker.yml", "docker-compose.yml", *OLD_COMPOSE]
MANIFESTS = "rust/packaging/desktop/manifests"
PINNED = ["docker-compose.yml", "docker-compose.worker.yml", "scripts/cashpilot-vm"]
PINNED += [f"unraid/cashpilot{x}.xml" for x in ("", "-worker", "-socket-proxy")]


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _bundle(folder: Path, names, signer: str, commit: str) -> str:
    rules = {"--signer-workflow": f"o/r/.github/workflows/{signer}", "--source-digest": commit}
    rules["--source-ref"] = "refs/heads/main"
    subjects = [{"name": name, "digest": {"sha256": _sha((folder / name).read_bytes())}} for name in names]
    payload = base64.b64encode(json.dumps({"subject": subjects}).encode()).decode()
    return json.dumps(rules | {"dsseEnvelope": {"payload": payload}}) + "\n"


@pytest.fixture(scope="module")
def template(tmp_path_factory):
    """A repository with the commits around a release, that release, and the files of a finished run."""
    base = tmp_path_factory.mktemp("template")
    repo = base / "repo"
    folders = [".github/scripts", MANIFESTS, f"{MANIFESTS}/homebrew"]
    for name in [*PINNED, *(f"{folder}/{x}" for folder in folders for x in os.listdir(ROOT / folder))]:
        if (ROOT / name).is_file():
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / name, repo / name)
    for name in ("rust/main.rs", "README.md", "CHANGELOG.md", "app/en.json"):
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text("one\n")

    def git(*args):
        ident = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"]
        command = ["git", "-C", str(repo), *ident, *args]
        return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()

    def commit(name, text):
        (repo / name).write_text(text)
        git("add", "-A")
        git("commit", "-qm", name)
        return git("rev-parse", "HEAD")

    git("init", "-q", "-b", "main")
    git("remote", "add", "origin", str(repo))
    commits = {"older code": commit("rust/main.rs", "zero\n"), "below the tag": commit("rust/main.rs", "two\n")}
    # The real release makes the commit of the tag with this command.
    pins = [sys.executable, ".github/scripts/release_pins.py", "tag-commit", TAG]
    subprocess.run(pins, cwd=repo, check=True, capture_output=True, env={**os.environ, "GITHUB_OUTPUT": ""})
    commits["the tag"] = git("rev-parse", "HEAD")
    assert commits["the tag"] != commits["below the tag"]
    git("tag", TAG)
    git("checkout", "-q", "-B", "main")
    commit("README.md", "of the release\n")
    commits["main after the release"] = commit("CHANGELOG.md", "of the release\n")
    for name in ("rust/main.rs", "app/en.json", ".github/scripts/new.sh", "docker-compose.yml"):
        git("checkout", "-q", commits["the tag"])
        text = (repo / name).read_text() if (repo / name).exists() else ""
        commits[f"another {name}"] = commit(name, text + "# more\n")
    git("checkout", "-q", "main")

    (base / "signed").mkdir()
    for name in ARCHIVES:
        (base / "signed" / name).write_text(f"bytes of {name}")
        if name.endswith(".zip"):
            with zipfile.ZipFile(base / "signed" / name, "w") as archive:
                archive.writestr("cashpilot-desktop.app/", name)
    env = {**os.environ, "GITHUB_REPOSITORY": "o/r"}
    pack = ["bash", ".github/scripts/desktop-publish.sh", "pack", str(base / "signed"), str(base / "files")]
    subprocess.run(pack, cwd=repo, env=env, check=True)
    bundle = _bundle(base / "files", [*ARCHIVES, SUMS], "desktop-release.yml", commits["below the tag"])
    (base / "files" / PROVENANCE).write_text(bundle)

    render = ["bash", ".github/scripts/release-assets.sh", "render", TAG, str(base / "server")]
    tools = {**os.environ, "CASHPILOT_TOOLS": str(ROOT / "tests/fixtures/fake_tools.sh")}
    subprocess.run(render, cwd=repo, env=tools, check=True, capture_output=True)
    bundle = _bundle(base / "server", SERVER[:1] + SERVER[2:], "release.yml", commits["below the tag"])
    (base / "server" / SERVER[1]).write_text(bundle)
    return base, commits


# A call that could replace or delete a file, by its arguments: a random folder name may hold "PUT".
FORBIDDEN_CALL = re.compile(
    r"(?<!\S)(?:--clobber(?:=\S*)?|delete(?:-asset)?|(?:-X|--method)(?![ =]?(?:GET|POST)(?!\S))[ =]?\S+)(?!\S)"
)


def artifact(id=500, expired=False, created_at="2026-01-01T01:00:00Z", **run):
    run = {"id": 77, "head_branch": "main", "repository_id": 1, "head_repository_id": 1} | run
    return {"id": id, "expired": expired, "created_at": created_at, "workflow_run": run}


class Release:
    def __init__(self, tmp: Path, template):
        base, self.commits = template
        self.tmp, self.remote, self.files = tmp, tmp / "remote", tmp / "files"
        shutil.copytree(base / "repo", tmp / "repo")
        shutil.copytree(base / "files", self.files)
        subprocess.run(["git", "-C", tmp / "repo", "remote", "set-url", "origin", tmp / "repo"], check=True)
        for folder in ("remote", "bin"):
            (tmp / folder).mkdir()
        fake = ROOT / "tests/fixtures/fake_github.py"
        for tool, line in {
            "gh": f'exec "{sys.executable}" -IS "{fake}" "$@"',
            "curl": f"echo $* > {tmp}/curl; exit 1",  # Nothing here may download by itself.
            "cargo": f"echo $* > {tmp}/cargo",
        }.items():
            (tmp / "bin" / tool).write_text(f"#!/bin/sh\n{line}\n")
            (tmp / "bin" / tool).chmod(0o755)
        self.server = {name: (base / "server" / name).read_bytes() for name in SERVER}
        run = {"path": ".github/workflows/desktop-release.yml", "event": "workflow_dispatch", "head_branch": "main"}
        run |= {"conclusion": "success", "head_sha": self.commits["below the tag"]}
        run |= {"repository": {"id": 1}, "head_repository": {"id": 1}, "run_started_at": "2026-01-01T00:00:00Z"}
        release = {"id": 10, "tag_name": TAG, "draft": False, "prerelease": False}
        release["upload_url"] = "https://uploads.test/repos/o/r/releases/10/assets{?name,label}"
        older = {"id": 9, "tag_name": "v98.0.0", "draft": False, "prerelease": False}
        self.state = {"release": release, "others": [older], "assets": [], "next": 100, "runs": {"77": [run]}}
        self.state |= {"calls": [], "writes": 0, "history": [], "artifacts": [artifact()]}
        self.cask = None
        for name, data in self.server.items():
            self.put(name, data)
        self.outputs = {"release": "10", "commit": self.commits["the tag"], "built": self.commits["below the tag"]}
        self.first = list(self.state["assets"])
        self.outputs |= {"server": self.server_files(), "artifact": "500"}

    def server_files(self):
        found = sorted((a for a in self.state["assets"] if a["name"] in SERVER), key=lambda a: a["name"])
        keys = ("id", "name", "state", "size", "digest")
        return json.dumps([{key: a[key] for key in keys} for a in found], separators=(",", ":"))

    state = property(
        lambda self: json.loads((self.remote / "state").read_text()),
        lambda self, value: (self.remote / "state").write_text(json.dumps(value)),
    )

    def change(self, **parts):
        self.state = self.state | parts

    def attempt(self, run="77", new=False, **values):
        """Change the last attempt of a run, or add one."""
        runs = self.state["runs"]
        attempts = runs.setdefault(run, [])
        old = attempts[-1] if attempts else runs["77"][0]
        attempts[-1 if attempts and not new else len(attempts) :] = [old | values]
        self.change(runs=runs)

    def put(self, name, data, state="uploaded", size=None):
        now = self.state
        now["next"] += 1
        (self.remote / str(now["next"])).write_bytes(data)
        digest = None if state == "starter" else f"sha256:{_sha(data)}"
        entry = {
            "id": now["next"],
            "name": name,
            "state": state,
            "size": len(data) if size is None else size,
            "digest": digest,
        }
        now["assets"].append(entry | {"download_count": 0})
        self.state = now

    def published(self):
        return {a["name"]: (self.remote / str(a["id"])).read_bytes() for a in self.state["assets"]}

    def job(self, name, publish=True, only=None, again="false", run="77", after=None, **env):
        """Run the steps of a job as they are. True: all passed."""
        runner = self.tmp / "runner"
        shutil.rmtree(runner, ignore_errors=True)
        runner.mkdir()
        self.cask = None
        values = {
            "inputs.sign_again": again,
            "runner.temp": str(runner),
            "matrix.name": "darwin-arm64",
            "github.token": "x",
            "inputs.tag": TAG,
            "inputs.run": run,
            "needs.version.outputs.version": TAG[1:],
        }
        values |= {f"needs.target.outputs.{key}": value for key, value in self.outputs.items()}

        def fill(table):
            return {k: re.sub(r"\$\{\{ (.*?) \}\}", lambda m: values[m[1]], v) for k, v in table.items()}

        env = {**os.environ, "PATH": f"{self.tmp / 'bin'}:{os.environ['PATH']}", "REMOTE": str(self.remote), **env}
        env |= {"GITHUB_REPOSITORY": "o/r", "RUNNER_TEMP": str(runner), "GITHUB_OUTPUT": str(runner / "output")}
        env |= fill(JOBS[name].get("env", {}))
        self.change(calls=[], writes=0)
        for step in JOBS[name]["steps"]:
            if step.get("if") == "!inputs.publish" and publish or only and step.get("name") != only:
                continue
            if step.get("with", {}).get("name") == "desktop-homebrew-cask":
                assert step["with"]["path"] == "${{ runner.temp }}/manifests/homebrew/"
                self.cask = next((runner / "manifests/homebrew").iterdir()).read_text()
            if "download-artifact" in step.get("uses", ""):
                given = fill({k: v for k, v in step["with"].items() if k != "name"})
                assert "name" not in step["with"] and given["path"] == str(runner / "files")
                assert given["github-token"] == "x", "without a token it sees only the files of its own run"
                there = [(str(a["workflow_run"]["id"]), str(a["id"])) for a in self.state["artifacts"]]
                assert (given["run-id"], given["artifact-ids"]) in there
                shutil.copytree(self.files, runner / "files")
                self.downloaded = given["artifact-ids"]
            if "run" not in step or step.get("id") == "read" or "GITHUB_REF" in step["run"]:
                continue
            folder = self.tmp / "repo" / step.get("working-directory", "")
            command = ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", step["run"]]
            # A process group of its own, so a killed run is killed as a whole.
            done = subprocess.run(
                command,
                cwd=folder,
                env=env | fill(step.get("env", {})),
                capture_output=True,
                text=True,
                start_new_session=True,
            )
            self.output = done.stdout + done.stderr
            print(step["name"], done.returncode, self.output)
            if done.returncode:
                return False
            if after and after[0] == step["name"]:
                after[1]()
        if (runner / "output").exists():
            written = dict(line.split("=", 1) for line in (runner / "output").read_text().splitlines())
            values |= {f"steps.target.outputs.{key}": value for key, value in written.items()}
            # The next job gets what this one declares, not what the script wrote.
            self.outputs = fill(JOBS[name]["outputs"])
        return True

    def upload_calls(self):
        """The numbers of the calls that upload, in a publication that goes well. It is a copy."""
        if not hasattr(Release, "_uploads"):
            copy = Release.__new__(Release)
            copy.__dict__ = self.__dict__ | {"tmp": self.tmp / "copy", "remote": self.tmp / "copy/remote"}
            for folder in ("repo", "files", "remote", "bin"):
                shutil.copytree(self.tmp / folder, copy.tmp / folder)
            copy.files = copy.tmp / "files"
            assert copy.job("publish")
            Release._uploads = [n for n, call in enumerate(copy.state["calls"], 1) if " -X " in call]
        return Release._uploads

    def writes(self):
        return [call for call in self.state["calls"] if " -X " in call]

    def check(self, complete=None):
        """No state that a user could have seen was wrong, and nothing that was there changed."""
        state, seen = self.state, {}
        assert not [call for call in state["calls"] if FORBIDDEN_CALL.search(call)]
        for assets in [*state["history"], state["assets"]]:
            now = {a["name"]: a for a in assets}
            assert [now.get(a["name"]) for a in self.first] == self.first
            for name, a in now.items():
                assert name in DESKTOP or a in self.first, name
                if name in DESKTOP and a["state"] == "uploaded":
                    assert a["digest"] == f"sha256:{_sha((self.files / name).read_bytes())}"
                    assert seen.setdefault(name, a["id"]) == a["id"], f"{name} was replaced"
            assert seen.keys() <= {name for name, a in now.items() if a["state"] == "uploaded"}, "a file went away"
            if now.get(SUMS, {}).get("state") == "uploaded":
                assert seen.keys() == set(DESKTOP), "the checksums came before a file"
        if complete is not None:
            assert (seen.keys() == set(DESKTOP)) == complete


@pytest.fixture
def release(tmp_path, template):
    return Release(tmp_path, template)


def _each(tmp: Path, template, cases, check):
    """Run `check` on a new release for each case, four at a time."""

    def one(numbered):
        number, case = numbered
        (tmp / str(number)).mkdir()
        try:
            check(Release(tmp / str(number), template), case)
        except AssertionError as error:
            raise AssertionError(f"{case}: {error}") from error
        shutil.rmtree(tmp / str(number))

    with ThreadPoolExecutor(4) as pool:
        list(pool.map(one, enumerate(cases)))


def test_publishing_adds_ten_files_and_a_second_run_changes_nothing(release):
    assert release.job("target")
    assert (release.tmp / "cargo").read_text() == "test --locked -p cashpilot-desktop --test release_gate\n"
    assert release.outputs == {
        "release": "10",
        "commit": release.commits["the tag"],
        "built": release.commits["below the tag"],
        "artifact": "500",
        "server": release.server_files(),
    }
    assert release.job("publish")
    release.check(complete=True)
    after = release.published()
    assert {name: after[name] for name in SERVER} == release.server
    assert {name: after[name] for name in DESKTOP} == {n: (release.files / n).read_bytes() for n in DESKTOP}
    assert sorted(name for name in after if "windows" in name.lower()) == sorted(
        n for n in ARCHIVES if "windows" in n
    ), "all four Windows builds are published"
    listed = [line.split("  ") for line in after[SUMS].decode().splitlines()]
    assert listed == [[_sha(after[name]), name] for name in ARCHIVES]
    assert [re.search(r"name=(\S+)", call)[1] for call in release.writes()] == DESKTOP
    ids = release.state["assets"]
    assert release.job("target") and release.job("publish")
    assert release.writes() == [] and release.state["assets"] == ids


@pytest.mark.parametrize("missing", [*ARCHIVES, SUMS])
def test_every_published_file_has_a_provenance_attestation(tmp_path, template, missing):
    """The same single list drives the attestation: every one of the eight build files and the
    checksums is attested. Drop one from the provenance and the publish refuses it, so no file
    ever goes out without a provenance attestation of the run that built it."""
    release = Release(tmp_path, template)
    covered = [name for name in [*ARCHIVES, SUMS] if name != missing]
    bundle = _bundle(release.files, covered, "desktop-release.yml", release.commits["below the tag"])
    (release.files / PROVENANCE).write_text(bundle)
    assert not release.job("publish")
    assert f"{missing} has no provenance" in release.output
    assert release.published() == release.server


def test_the_app_looks_for_the_files_that_the_run_uploads(release):
    """The app offers a version only when the release has these names. Another name would keep it silent for ever."""
    code = (ROOT / "rust/crates/desktop-shell/src/release.rs").read_text(encoding="utf-8")
    checksums = re.search(r'^pub const DESKTOP_CHECKSUMS: &str = "(.+)";$', code, re.M)[1]
    archives = re.findall(r'=> Some\("(.+)"\),$', code, re.M)
    assert release.job("publish")
    uploaded = [re.search(r"name=(\S+)", call)[1] for call in release.writes()]
    assert uploaded[-1] == checksums
    # The app never downloads or installs anything: it only shows a note about a newer release.
    # For that each app looks for the checksums and for the one file that release.rs names for its
    # system and processor. So all six files have to be among the uploads.
    assert len(set(archives)) == 6, archives
    assert set([*archives, checksums]) <= set(uploaded)
    assert sorted(uploaded) == sorted(DESKTOP)


def test_a_run_that_breaks_at_any_write_can_be_started_again(tmp_path, template):
    first = Release(tmp_path, template)
    assert first.job("publish")
    calls = [number for number, call in enumerate(first.state["calls"], 1) if " -X " in call]
    assert len(calls) == len(DESKTOP)

    def check(release, case):
        number, how = case
        assert not release.job("publish", FAULT=f"{number} {how}")
        assert len(release.writes()) == calls.index(number) + 1
        release.check(complete=number == calls[-1] and how != "before" and how != "half")
        assert release.cask is None
        kept = {a["name"]: a["id"] for a in release.state["assets"] if a["state"] == "uploaded"}
        if how == "half":  # A person has to look first, and removes the entry by hand.
            before = release.state["assets"]
            assert not release.job("publish") and "unfinished upload" in release.output
            assert release.writes() == [] and release.state["assets"] == before
            release.change(assets=[a for a in before if a["state"] == "uploaded"])
        assert release.job("publish")
        release.check(complete=True)
        assert kept.items() <= {a["name"]: a["id"] for a in release.state["assets"]}.items()

    (tmp_path / "cases").mkdir()
    _each(tmp_path / "cases", template, [(n, how) for n in calls for how in ("before", "half", "after", "kill")], check)


@pytest.mark.parametrize("job", ["target", "publish"])
def test_every_failed_read_stops_the_run(tmp_path, template, job):
    first = Release(tmp_path, template)
    assert first.job(job)
    calls = first.state["calls"]
    reads = [number for number, call in enumerate(calls, 1) if " -X " not in call]

    def check(release, number):
        assert not release.job(job, FAULT=f"{number} before"), calls[number - 1]
        assert len(release.state["calls"]) == number, "the run went on"
        release.check()
        assert release.cask is None

    (tmp_path / "cases").mkdir()
    _each(tmp_path / "cases", template, reads, check)


@pytest.mark.parametrize("name", DESKTOP)
def test_a_published_file_with_other_bytes_stops_the_run_before_any_change(release, name):
    release.put(name, b"another build")
    if name == SUMS:  # It stands only on a complete release.
        for other in DESKTOP[:-1]:
            release.put(other, (release.files / other).read_bytes())
    before = release.state["assets"]
    assert not release.job("publish")
    assert f"has another {name}" in release.output
    assert release.writes() == [] and release.state["assets"] == before


@pytest.mark.parametrize("name", DESKTOP)
def test_an_unfinished_upload_stops_the_run_and_nothing_is_deleted(release, name):
    release.put(name, b"", "starter")
    entry = release.state["assets"][-1]
    assert not release.job("publish")
    assert f"{name}: ID {entry['id']}, 0 bytes, state starter." in release.output
    steps = [
        "Stop all uploads",
        f"gh api repos/o/r/releases/assets/{entry['id']} --jq",
        "Only if it still shows this ID and name",
    ]
    steps += [f"gh api -X DELETE repos/o/r/releases/assets/{entry['id']}", "If it is uploaded now, do not delete it"]
    places = [release.output.index(step) for step in steps]
    assert places == sorted(places)
    assert release.writes() == [] and release.state["assets"][-1] == entry


@pytest.mark.parametrize(("state", "size"), [("starter", 7), ("pending", 0), ("open", 7)])
def test_an_entry_that_may_become_a_file_gets_no_command_to_delete_it(release, state, size):
    release.put(ARCHIVES[0], b"", state, size)
    for job in ("target", "publish"):
        assert not release.job(job)
        assert f"{size} bytes, state {state}." in release.output and "DELETE" not in release.output
        assert "Do not delete it" in release.output and "start the same publication again" in release.output
        assert release.writes() == []


def test_a_newer_release_does_not_hide_what_to_do_with_an_unfinished_upload(release):
    release.put(ARCHIVES[0], b"", "starter")
    newer = {"id": 12, "tag_name": "v99.2.0", "draft": False, "prerelease": False}
    release.change(others=[*release.state["others"], newer])
    assert not release.job("target") and "Look at the entry again" in release.output


def test_a_folder_name_is_not_taken_for_a_change():
    verify = "attestation verify /tmp/tmp.I0ZzBrpPUT/a.zip --bundle /tmp/delete/PATCH/DELETE -R o/r"
    upload = "https://uploads.test/repos/o/r/releases/10/assets?name=a.zip --input /tmp/tmp.PUT/a.zip"
    for call in (verify, "api /tmp/x--clobber", *(f"api {post} {upload}" for post in ("-X POST", "--method=POST"))):
        assert not FORBIDDEN_CALL.search(call), call
    asset = "repos/o/r/releases/assets/101"
    flags = [
        f"{flag}{method}" for flag in ("-X ", "-X", "--method ", "--method=") for method in ("PUT", "PATCH", "DELETE")
    ]
    changes = [f"api {flag} {asset}" for flag in flags] + [f"api {asset} {flag}" for flag in flags]
    changes += [
        "release upload v99.1.0 a.zip --clobber",
        "release delete v99.1.0",
        "release delete-asset v99.1.0 a.zip",
    ]
    for call in changes:
        assert FORBIDDEN_CALL.search(call), call


def test_the_script_can_delete_nothing():
    """The word may only be in the text for a person."""
    lines = (ROOT / ".github/scripts/desktop-publish.sh").read_text().splitlines()
    found = [line.strip() for line in lines if re.search(r"-X\s*DELETE|--method|delete-asset|release\s+delete", line)]
    assert len(found) == 1 and found[0].startswith('"  3. Only if it still shows'), found
    assert not re.search(r"DELETE|delete-asset|release\s+delete", TEXT)


def test_the_checksums_never_stand_for_files_that_are_not_there(release):
    release.put(SUMS, (release.files / SUMS).read_bytes())
    before = release.state["assets"]
    assert not release.job("publish") and "not every file that it lists" in release.output
    for name in DESKTOP[1:5]:
        release.put(name, (release.files / name).read_bytes())
    before = release.state["assets"]
    assert not release.job("publish") and "not every file that it lists" in release.output
    assert release.writes() == [] and release.state["assets"] == before


def test_all_public_files_come_from_one_run(tmp_path, template):
    """Two builds of a version can exist. Only the one with the first public file can go on."""

    def check(release, public):
        assert release.job("target")
        assert not release.job("publish", FAULT=f"{release.upload_calls()[public]} before")
        assert len(release.published()) == len(SERVER) + public
        before = release.state["assets"]
        for name in ARCHIVES:
            (release.files / name).write_text(f"{name} of the second build")
        sums = "".join(f"{_sha((release.files / name).read_bytes())}  {name}\n" for name in ARCHIVES)
        (release.files / SUMS).write_text(sums)
        built = release.commits["below the tag"]
        text = _bundle(release.files, [*ARCHIVES, SUMS], "desktop-release.yml", built)
        (release.files / PROVENANCE).write_text(text)
        release.attempt("78", conclusion="success")
        second = artifact(id=501)
        second["workflow_run"]["id"] = 78
        release.change(artifacts=[artifact(), second])
        assert release.job("target", run="78") and release.outputs["artifact"] == "501"
        assert not release.job("publish", run="78") and f"has another {ARCHIVES[0]}" in release.output
        assert release.writes() == [] and release.state["assets"] == before

    _each(tmp_path, template, [1, 3, 5], check)


@pytest.mark.parametrize("digest", [True, False])
def test_a_change_while_the_release_is_looked_up_never_gets_the_checksums(tmp_path, template, digest):
    env = {} if digest else {"NO_DIGEST": "1"}

    def check(release, case):
        name, call = case
        assert not release.job("publish", MEANWHILE=f"9|{call}|replace {name}", **env)
        assert "changed during this run" in release.output
        assert len(release.writes()) == 9 and SUMS not in release.published()

    calls = [r"releases/10$", r"releases\?per_page"]
    _each(tmp_path, template, [(name, call) for name in (ARCHIVES[0], PROVENANCE) for call in calls], check)


def test_a_file_that_changes_while_the_bytes_are_compared_stops_the_checksums(release):
    """Without digests the last comparison reads each file, and that takes time."""
    second = release.state["next"] + 2
    assert not release.job("publish", NO_DIGEST="1", MEANWHILE=f"9|assets/{second} |replace {ARCHIVES[0]}")
    assert f"the files of {TAG} changed during this run" in release.output
    assert len(release.writes()) == 9 and SUMS not in release.published()


@pytest.mark.parametrize("writes", [1, 4, 8])
def test_nothing_is_added_under_checksums_that_came_too_early(release, writes):
    assert not release.job("publish", MEANWHILE=f"{writes}|releases/10$|good {SUMS}")
    assert "not every file that it lists" in release.output
    assert len(release.writes()) == writes


def test_a_change_in_the_last_moment_is_found_after_the_upload(release):
    """GitHub cannot read and write in one step, so this one is only found."""
    assert not release.job("publish", CHANGE=f"10 replace {ARCHIVES[0]}")
    assert f"{ARCHIVES[0]} of {TAG} changed during this run" in release.output and release.cask is None


@pytest.mark.parametrize("what", ["again", "under"])
def test_a_file_counts_only_with_its_own_id_and_digest(release, what):
    assert not release.job("publish", CHANGE=f"9 {what} {ARCHIVES[1]}")
    assert f"{ARCHIVES[1]} of {TAG} changed during this run" in release.output
    assert len(release.writes()) == 9 and SUMS not in release.published()


@pytest.mark.parametrize("digest", [True, False])
def test_the_set_is_compared_again_right_before_the_checksums(tmp_path, template, digest):
    def check(release, name):
        env = {} if digest else {"NO_DIGEST": "1"}
        assert not release.job("publish", CHANGE=f"9 replace {name}", **env)
        assert f"{name} of {TAG} changed during this run" in release.output
        assert len(release.writes()) == 9 and SUMS not in release.published()

    # The ninth write was the provenance itself; the checksums (the tenth) come after this compare.
    _each(tmp_path, template, ARCHIVES, check)


def test_a_release_without_digests_is_compared_by_its_bytes(release):
    assert release.job("publish", NO_DIGEST="1")
    assert release.published().keys() == {*SERVER, *DESKTOP}


CHANGES = {
    "draft": "is not the public release",
    "prerelease": "is not the public release",
    "retag": "moved from",
    "untag": "cannot read the tag",
    "newer": "is not the newest release",
    "add x.zip": "do not belong there: x.zip",
    # A Windows-looking name that is not one of the four published Windows files is still refused.
    "add CashPilot-Desktop-windows-x64.exe": "do not belong there: CashPilot-Desktop-windows-x64.exe",
    "replace SHA256SUMS": "server's files of v99.1.0 changed",
    "remove SHA256SUMS": "no complete SHA256SUMS",
}


@pytest.mark.parametrize("what", CHANGES)
def test_a_change_during_the_run_stops_the_next_write(tmp_path, template, what):
    def check(release, writes):
        ok = release.job("publish", CHANGE=f"{writes} {what}")
        if what == "newer":  # What has begun is finished, or the older release stays half done.
            assert ok
            return release.check(complete=True)
        assert not ok and CHANGES[what] in release.output
        assert len(release.writes()) == writes

    _each(tmp_path, template, [1, 5, 6], check)


@pytest.mark.parametrize("what", CHANGES)
def test_a_change_after_the_approval_stops_before_any_write(release, what):
    assert release.job("target")
    word, _, name = what.partition(" ")
    state = release.state
    if word in ("draft", "prerelease"):
        state["release"][word] = True
    elif word == "newer":
        state["others"].append({"id": 12, "tag_name": "v99.2.0", "draft": False, "prerelease": False})
    elif word in ("remove", "replace"):
        state["assets"] = [a for a in state["assets"] if a["name"] != name]
    release.state = state
    if word in ("add", "replace"):
        release.put(name, b"x")
    if word in ("retag", "untag"):
        args = ["-f", TAG, "HEAD"] if word == "retag" else ["-d", TAG]
        subprocess.run(["git", "-C", release.tmp / "repo", "tag", *args], check=True, capture_output=True)
    assert not release.job("publish") and CHANGES[what] in release.output
    assert release.writes() == []


def test_a_desktop_file_that_goes_away_stops_the_checksums(release):
    assert not release.job("publish", CHANGE=f"9 remove {ARCHIVES[0]}")
    assert f"{ARCHIVES[0]} of {TAG} changed" in release.output and SUMS not in release.published()


@pytest.mark.parametrize("name", ["x.zip", "CashPilot-Desktop-windows-x64.exe", "CashPilot-Desktop-darwin-x86.zip"])
def test_an_unknown_file_is_never_published(release, name):
    (release.files / name).write_text("x")
    assert not release.job("publish") and "a release gets exactly" in release.output
    assert release.published() == release.server


def test_files_that_do_not_belong_together_are_never_published(tmp_path, template):
    def change(release, case):
        name, how = case
        path = release.files / name
        if how == "missing":
            path.unlink()
        elif how == "empty":
            path.write_text("")
        elif how == "changed":
            path.write_bytes(path.read_bytes() + b"x")
        else:  # Files and checksums agree, but no run attested them.
            path.write_text("another build")
            lines = [f"{_sha((release.files / x).read_bytes())}  {x}\n" for x in ARCHIVES]
            (release.files / SUMS).write_text("".join(lines))
        assert not release.job("publish")
        assert release.published() == release.server and release.writes() == []

    cases = [(name, how) for name in DESKTOP for how in ("missing", "empty")]
    cases += [(ARCHIVES[0], "changed"), (SUMS, "changed"), (ARCHIVES[3], "of nobody")]
    _each(tmp_path, template, cases, change)


@pytest.mark.parametrize("rule", ["--signer-workflow", "--source-digest", "--source-ref"])
def test_the_provenance_must_name_this_workflow_the_run_and_main(release, rule):
    bundle = json.loads((release.files / PROVENANCE).read_text()) | {rule: "other"}
    (release.files / PROVENANCE).write_text(json.dumps(bundle))
    assert not release.job("publish") and "no provenance of the run" in release.output
    assert release.writes() == []


@pytest.mark.parametrize(
    ("part", "values", "reason"),
    [
        ("release", {"draft": True}, "is not the public release"),
        ("release", {"prerelease": True}, "is not the public release"),
        ("release", {"tag_name": "v99.0.0"}, "has no release"),
        ("others", [{"id": 12, "tag_name": "v99.2.0", "draft": False, "prerelease": False}], "is not the newest"),
        ("others", [{"id": 12, "tag_name": TAG, "draft": True, "prerelease": False}], "cannot read the list"),
        ("run", {"conclusion": "failure"}, "no attempt of it finished"),
        ("run", {"conclusion": None}, "no attempt of it finished"),
        ("run", {"head_branch": "MAIN"}, "no attempt of it finished"),
        ("run", {"event": "push"}, "no attempt of it finished"),
        ("run", {"path": ".github/workflows/desktop-build.yml"}, "no attempt of it finished"),
        ("run", {"head_repository": {"id": 2}}, "no attempt of it finished"),
        ("run", {"head_sha": "0" * 40}, "does not have the commit of the run"),
    ],
)
def test_only_the_newest_public_release_and_a_finished_run_on_main_are_approved(release, part, values, reason):
    if part == "run":
        release.attempt(**values)
    else:
        now = release.state[part]
        release.change(**{part: now + values if isinstance(now, list) else now | values})
    assert not release.job("target") and reason in release.output


@pytest.mark.parametrize(
    ("built", "other"),
    [
        ("below the tag", None),
        ("the tag", None),
        ("main after the release", None),
        ("older code", "rust/main.rs"),
        ("another rust/main.rs", "rust/main.rs"),
        ("another app/en.json", "app/en.json"),
        ("another .github/scripts/new.sh", ".github/scripts/new.sh"),
        ("another docker-compose.yml", "docker-compose.yml"),
    ],
)
def test_the_run_must_have_the_files_of_the_tag(release, built, other):
    release.attempt(head_sha=release.commits[built])
    assert release.job("target") == (other is None)
    assert other is None or f"other files than {TAG}" in release.output and other in release.output


@pytest.mark.parametrize("where", ["main after the release", "another rust/main.rs", "below the tag"])
def test_a_tag_that_was_moved_before_the_start_is_not_trusted(release, where):
    """Also when the run was built from the new place of the tag."""
    commit = release.commits[where]
    subprocess.run(["git", "-C", release.tmp / "repo", "tag", "-f", TAG, commit], check=True, capture_output=True)
    release.attempt(head_sha=commit)
    assert not release.job("target")
    assert f"the tag {TAG} is on {commit}, but the server's release made {release.commits['the tag']}" in release.output


def _server(release, **files):
    """Put other server files on the release, with a provenance that fits unless one is given."""
    folder = release.tmp / "server"
    folder.mkdir()
    for name, data in release.server.items():
        (folder / name).write_bytes(files.get(name, data))
    if SERVER[1] not in files:
        names = [name for name in SERVER if name != SERVER[1]]
        (folder / SERVER[1]).write_text(_bundle(folder, names, "release.yml", release.commits["below the tag"]))
    release.change(assets=[])
    for name in SERVER:
        release.put(name, (folder / name).read_bytes())


def _sums(server):
    return "".join(f"{_sha(data)}  {name}\n" for name, data in server.items() if name.endswith(".yml")).encode()


@pytest.mark.parametrize("since", ["99.1.0", "99.1.1"])
def test_a_release_from_before_the_old_compose_files_still_gets_its_desktop_files(release, since):
    """The same release without them is complete below the version that first ships them, and only there."""
    script = release.tmp / "repo/.github/scripts/release-assets.sh"
    text, count = re.subn(r"(?m)^OLD_COMPOSE_SINCE=.*$", f"OLD_COMPOSE_SINCE={since}", script.read_text())
    assert count == 1
    script.write_text(text)
    server = {name: data for name, data in release.server.items() if name not in OLD_COMPOSE}
    server["SHA256SUMS"] = _sums(server)
    folder = release.tmp / "older"
    folder.mkdir()
    for name, data in server.items():
        (folder / name).write_bytes(data)
    names = [name for name in server if name != SERVER[1]]
    server[SERVER[1]] = _bundle(folder, names, "release.yml", release.commits["below the tag"]).encode()
    release.change(assets=[])
    for name, data in server.items():
        release.put(name, data)
    if since == "99.1.0":
        assert not release.job("target") and f"no complete {OLD_COMPOSE[0]}" in release.output
    else:
        assert release.job("target") and release.job("publish")
        assert release.published().keys() == {*server, *DESKTOP}


@pytest.mark.parametrize(
    "case", ["same", "checksums", "pins", "bytes", "workflow", "commit", "unknown", "broken", "branch"]
)
def test_the_server_files_are_checked_before_the_start(release, case):
    compose = release.server["docker-compose.yml"]
    bundle = json.loads(release.server[SERVER[1]])
    files, reason = {}, ""
    if case == "checksums":
        files, reason = {"SHA256SUMS": b"0" * 64 + b"  docker-compose.yml\n"}, "do not match their checksums"
    elif case == "pins":
        other = compose.replace(b":99.1", b":98.0")
        files = {"docker-compose.yml": other, "SHA256SUMS": _sums(release.server | {"docker-compose.yml": other})}
        reason = "are for another version"
    elif case == "bytes":
        other = compose + b"# more\n"
        files = {"docker-compose.yml": other, "SHA256SUMS": _sums(release.server | {"docker-compose.yml": other})}
        files[SERVER[1]] = release.server[SERVER[1]]
        reason = "no provenance of the server's release"
    elif case == "workflow":
        files = {SERVER[1]: json.dumps(bundle | {"--signer-workflow": "o/r/.github/workflows/x.yml"}).encode()}
        reason = "no provenance of the server's release"
    elif case == "commit":
        files = {SERVER[1]: json.dumps(bundle | {"--source-digest": release.commits["older code"]}).encode()}
        reason = f"from {release.commits['older code']}"
    elif case == "branch":
        files = {SERVER[1]: json.dumps(bundle | {"--source-ref": "refs/heads/trial"}).encode()}
        reason = "no provenance of the server's release"
    elif case == "unknown":
        files = {SERVER[1]: json.dumps(bundle | {"--source-digest": "0" * 40}).encode()}
        reason = "does not have the commit of the server's release"
    elif case == "broken":
        files, reason = {SERVER[1]: b"{"}, "no provenance of the server's release"
    _server(release, **files)
    assert release.job("target") == (case == "same") and reason in release.output


def test_the_last_check_wants_the_server_files_from_main_too(release):
    bundle = json.loads(release.server[SERVER[1]]) | {"--source-ref": "refs/heads/trial"}
    _server(release, **{SERVER[1]: json.dumps(bundle).encode()})
    release.outputs["server"] = release.server_files()
    assert not release.job("publish") and "no provenance of the server's release" in release.output
    assert release.cask is None


def test_the_cask_is_made_from_the_checked_files(release):
    """Also when a file and its checksum are both changed right after the check."""

    def change():
        state = release.state
        state["assets"] = [a for a in state["assets"] if a["name"] not in (ARCHIVES[1], SUMS)]
        release.state = state
        other = (release.files / ARCHIVES[0]).read_bytes()
        release.put(ARCHIVES[1], other)
        lines = [f"{_sha(other if n == ARCHIVES[1] else (release.files / n).read_bytes())}  {n}\n" for n in ARCHIVES]
        release.put(SUMS, "".join(lines).encode())

    signed = [_sha((release.files / name).read_bytes()) for name in ARCHIVES[:2]]
    assert release.job("publish", after=("Check the release as a user downloads it", change))
    assert _sha(release.published()[ARCHIVES[1]]) != signed[1]
    assert set(re.findall(r"[0-9a-f]{64}", release.cask)) == set(signed)
    assert f'version "{TAG[1:]}"' in release.cask and not (release.tmp / "curl").exists()
    names = [step.get("name", step.get("with", {}).get("name", "")) for step in JOBS["publish"]["steps"]]
    assert names[-3:] == [
        "Check the release as a user downloads it",
        "Make the Homebrew cask from the checked files",
        "desktop-homebrew-cask",
    ]
    # No earlier job offers one.
    kept = [step for name, job in JOBS.items() if name != "publish" for step in job.get("steps", [])]
    kept = [step["with"]["name"] for step in kept if "upload" in step.get("uses", "")]
    assert kept == ["desktop-signed-${{ matrix.name }}", "desktop-release-files-${{ env.TAG }}"]


@pytest.mark.parametrize("answer", ["exit 1", "echo SAME", "exec REAL"])
def test_the_real_check_asks_the_provenance_about_a_changed_file(release, answer):
    """The second digest breaks, or looks the same: then the check proves nothing and must stop."""
    first = (release.files / ARCHIVES[0]).read_bytes()
    real = shutil.which("sha256sum")
    answer = answer.replace("SAME", f"{_sha(first)}").replace("REAL", f'{real} < "$file"')
    (release.tmp / "bin/sha256sum").write_text(f"""#!/bin/bash
if [ $# != 0 ]; then exec {real} "$@"; fi
file=$(mktemp "{release.tmp}/in.XXXXXX"); cat > "$file"
if [ "$({real} < "$file")" = "{_sha(first + b"x")}  -" ]; then touch "{release.tmp}/asked"; {answer}; exit; fi
exec {real} < "$file"
""")
    (release.tmp / "bin/sha256sum").chmod(0o755)
    assert release.job("publish") == answer.startswith("exec")
    assert (release.tmp / "asked").exists()
    assert (release.cask is not None) == answer.startswith("exec")


@pytest.mark.parametrize("answer", ["exit 1", "echo 0", "exec REAL"])
def test_the_real_check_asks_the_provenance_about_the_file_itself(release, answer):
    """Only a file that is listed shows that the refusal of the changed one means something."""
    real = shutil.which("sha256sum")

    def change():  # From here on, so that the publishing step still gets its digests.
        (release.tmp / "bin/sha256sum").write_text(f"""#!/bin/bash
if [ $# != 0 ]; then exec {real} "$@"; fi
file=$(mktemp "{release.tmp}/in.XXXXXX"); cat > "$file"
if cmp -s "$file" "{release.files / ARCHIVES[0]}"; then
  touch "{release.tmp}/asked"; {answer.replace("REAL", f'{real} < "$file"')}; exit
fi
exec {real} < "$file"
""")
        (release.tmp / "bin/sha256sum").chmod(0o755)

    works = answer.startswith("exec")
    assert release.job("publish", after=("Publish the files, and their checksums last", change)) == works
    assert (release.tmp / "asked").exists()
    assert works or f"the provenance does not list {ARCHIVES[0]}" in release.output
    assert (release.cask is not None) == works


def _listed(file: Path, bundle: Path):
    text = (ROOT / ".github/scripts/desktop-publish.sh").read_text()
    function = re.search(r"^listed\(\) \{.*?^\}$", text, re.M | re.S)[0]
    script = f'set -euo pipefail\n{function}\ncode=0; listed "$1" "$2" || code=$?; exit "$code"'
    env = {"PATH": os.environ["PATH"]}
    return subprocess.run(["bash", "-c", script, "-", str(file), str(bundle)], env=env, capture_output=True).returncode


def test_only_another_digest_counts_as_refused(release, tmp_path):
    file, bundle = release.files / ARCHIVES[0], release.files / PROVENANCE
    assert _listed(file, bundle) == 0
    changed = tmp_path / "changed"
    changed.write_bytes(file.read_bytes() + b"x")
    assert _listed(changed, bundle) == 1
    assert _listed(tmp_path / "missing", bundle) == 2 and _listed(changed, tmp_path / "missing") == 2
    empty = base64.b64encode(b'{"subject": []}').decode()
    for text in ("", "{}", "not json", json.dumps({"dsseEnvelope": {"payload": empty}})):
        (tmp_path / "bundle").write_text(text)
        assert _listed(changed, tmp_path / "bundle") == 2, text
    # The real provenance of an earlier Desktop version has the same shape.
    assert _listed(changed, ROOT / "rust/crates/desktop-shell/tests/vectors/v2.3.0.intoto.jsonl") == 1


def test_no_build_reads_the_texts_that_may_differ():
    outside = r"[\"/](CHANGELOG\.md|UPGRADING\.md|docs/|contrib/)"
    command = ["git", "grep", "-nE", rf"(include_[a-z]+!|join|rerun-if-changed).*\.\./\.\..*{outside}", "--", "rust"]
    found = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, env={**os.environ, "LC_ALL": "C"})
    assert (found.returncode, found.stdout) == (1, "")


@pytest.mark.parametrize("name", [None, *DESKTOP])
def test_a_release_with_a_desktop_file_gets_no_second_build(release, name):
    release.change(artifacts=[])
    if name:
        release.put(name, b"x")
    assert release.job("version", publish=False) == (name is None)
    assert not name or "Publish the run that made them" in release.output
    if name:  # Also when somebody wants to sign again.
        assert not release.job("version", publish=False, again="true")


ONCE = "Stop an accidental second build"


GUARDED = pytest.mark.parametrize("job", ["version", "sign-macos", "files"])


@GUARDED
def test_an_accidental_second_build_stops(release, job):
    """Each job asks by itself, because each can be started again alone."""

    def allowed(artifacts, **more):
        release.change(artifacts=artifacts)
        return release.job(job, publish=False, only=ONCE, **more)

    assert allowed([])
    assert allowed([artifact(expired=True)])
    assert allowed([artifact(head_branch="other"), artifact(head_repository_id=2)])
    assert not allowed([artifact(expired=True), artifact()])
    assert "start this workflow with publish and run 77" in release.output
    assert allowed([artifact()], again="true")
    release.put(ARCHIVES[0], b"x")
    assert not allowed([artifact()], again="true") and "Publish the run that made them: 77" in release.output
    assert not allowed([]) and "publish a new version" in release.output


@GUARDED
def test_files_of_a_run_that_did_not_finish_block_nothing(release, job):
    """The upload of the files went well, but its answer was lost: nobody can publish that run."""
    release.attempt(conclusion="failure")
    assert release.job(job, publish=False, only=ONCE)
    assert "Run 77 has files of v99.1.0 too, but did not finish" in release.output
    assert not release.job("target") and "choose Re-run failed jobs" in release.output
    # The packing job was started again, and that attempt made the files once more.
    release.attempt(new=True, conclusion=None, run_started_at="2026-01-02T00:00:00Z")
    assert release.job(job, publish=False, only=ONCE)
    release.attempt(conclusion="success")
    assert not release.job("target"), "files of the attempt that failed"
    release.change(artifacts=[artifact(), artifact(id=501, created_at="2026-01-02T00:10:00Z")])
    assert release.job("target") and release.outputs["artifact"] == "501"
    assert not release.job(job, publish=False, only=ONCE)
    assert release.job("publish") and release.downloaded == "501"


@GUARDED
@pytest.mark.parametrize("more", [[], [artifact(id=501, created_at="2026-01-02T00:10:00Z")]])
def test_a_finished_run_can_be_published_after_somebody_started_it_again(release, job, more):
    """One file is public when a job of the run starts again: it stops, and the run then looks failed."""
    assert release.job("target")
    assert not release.job("publish", FAULT=f"{release.upload_calls()[1]} before")
    release.attempt(new=True, conclusion="failure", run_started_at="2026-01-02T00:00:00Z")
    release.change(artifacts=[*more, *release.state["artifacts"]])
    assert not release.job(job, publish=False, only=ONCE)
    assert "Publish the run that made them: 77" in release.output
    assert release.job("target") and release.outputs["artifact"] == "500"
    assert release.job("publish") and release.downloaded == "500"
    release.check(complete=True)


def test_a_run_without_files_of_the_version_is_named(release):
    release.change(artifacts=[])
    assert not release.job("target")
    assert "run 77 has no files of v99.1.0" in release.output and "start a new build" in release.output
    assert not release.job("target", run="78") and not release.job("target", run="x")


def test_the_check_comes_before_any_secret_and_any_work():
    for name in ("version", "sign-macos", "files"):
        steps = JOBS[name]["steps"]
        (at,) = [number for number, step in enumerate(steps) if step.get("name") == ONCE]
        assert steps[at]["run"] == 'bash .github/scripts/desktop-publish.sh may-sign "$TAG" "$AGAIN"'
        assert steps[at]["env"]["AGAIN"] == "${{ inputs.sign_again }}"
        assert name == "version" or "actions/checkout" in steps[0]["uses"] and at == 1
        assert "secrets." not in json.dumps(steps[: at + 1])
        assert name == "version" or JOBS[name]["permissions"]["actions"] == "read"
    again = FLOW["on"]["workflow_dispatch"]["inputs"]["sign_again"]
    assert (again["default"], again["type"]) == (False, "boolean")
    # A job that failed after its upload can start again.
    kept = [s["with"] for n in ("sign-macos", "files") for s in JOBS[n]["steps"] if "upload" in s.get("uses", "")]
    assert [step["overwrite"] for step in kept] == [True, True]


def test_a_build_needs_an_answer_about_the_release(release):
    for number in (1, 2, 3, 4, 5):
        assert not release.job("version", publish=False, FAULT=f"{number} before")
        assert "cannot read" in release.output
    for wrong in ({}, None, artifact(created_at=None), artifact(id=None)):
        release.change(artifacts=[wrong])
        assert not release.job("version", publish=False)
    release.change(release=None, artifacts=[])
    assert release.job("version", publish=False)


@pytest.mark.parametrize("what", ["remove", "replace"])
@pytest.mark.parametrize("name", [*SERVER, *DESKTOP])
def test_the_last_check_reads_the_whole_release(release, name, what):
    for desktop in DESKTOP:
        release.put(desktop, (release.files / desktop).read_bytes())
    state = release.state
    state["assets"] = [a for a in state["assets"] if a["name"] != name]
    release.state = state
    if what == "replace":
        release.put(name, b"by somebody else")
    (last,) = [step for step in JOBS["publish"]["steps"] if "desktop-publish.sh verify" in step.get("run", "")]
    env = {**os.environ, "PATH": f"{release.tmp / 'bin'}:{os.environ['PATH']}", "REMOTE": str(release.remote)}
    env |= {"GITHUB_REPOSITORY": "o/r", "RUNNER_TEMP": str(release.tmp), "TAG": TAG}
    env |= {"BUILT": release.commits["below the tag"]}
    done = subprocess.run(["bash", "-eo", "pipefail", "-c", last["run"]], cwd=release.tmp / "repo", env=env)
    assert done.returncode != 0


def test_publishing_is_off_by_default_and_never_builds_or_signs():
    inputs = FLOW["on"]["workflow_dispatch"]["inputs"]
    assert inputs["publish"] == {"description": inputs["publish"]["description"], "default": False, "type": "boolean"}
    assert {name: job["needs"] for name, job in JOBS.items() if "needs" in job} == {
        "build": "version",
        "sign-macos": ["version", "build"],
        "files": ["version", "build", "sign-macos"],
        "target": "version",
        "publish": ["version", "target"],
    }
    # Without a condition of its own, a job is skipped when one that it needs was skipped.
    conditions = {name: job["if"] for name, job in JOBS.items() if "if" in job and name != "version"}
    assert conditions == {"build": "!inputs.publish", "target": "inputs.publish", "publish": "inputs.publish"}
    written = {name: {k for k, v in job["permissions"].items() if v == "write"} for name, job in JOBS.items()}
    assert {name: rights for name, rights in written.items() if rights} == {
        "files": {"id-token", "attestations"},
        "publish": {"contents"},
    }
    # Both read the run that made the files.
    assert JOBS["target"]["permissions"] == {"contents": "read", "actions": "read"}
    assert JOBS["publish"]["permissions"] == {"contents": "write", "actions": "read"}
    steps = [step for job in JOBS.values() for step in job.get("steps", [])]
    assert [step["name"] for step in steps if "if" in step] == [ONCE]
    gate = next(step for step in JOBS["target"]["steps"] if "release_gate" in step.get("run", ""))
    assert gate["run"] == "cargo test --locked -p cashpilot-desktop --test release_gate"
    assert FLOW["concurrency"] == {"group": "desktop-release", "cancel-in-progress": False}


def test_the_files_are_kept_for_30_days_under_the_name_that_publishing_reads():
    (kept,) = [s for s in JOBS["files"]["steps"] if s.get("with", {}).get("path") == "${{ runner.temp }}/release/"]
    (read,) = [s for s in JOBS["publish"]["steps"] if "download-artifact" in s.get("uses", "")]
    assert kept["with"]["name"] == "desktop-release-files-${{ env.TAG }}"
    assert read["with"]["artifact-ids"] == "${{ needs.target.outputs.artifact }}" and "name" not in read["with"]
    assert kept["with"]["retention-days"] == 30
    assert JOBS["files"]["env"]["TAG"] == JOBS["publish"]["env"]["TAG"]
    assert read["with"]["run-id"] == "${{ inputs.run }}"
    assert read["with"]["github-token"] == "${{ github.token }}"
    outputs = {name: f"${{{{ steps.target.outputs.{name} }}}}" for name in JOBS["target"]["outputs"]}
    assert JOBS["target"]["outputs"] == outputs and "artifact" in outputs
    assert [step["id"] for step in JOBS["target"]["steps"] if "id" in step] == ["target"]
    attest = next(s for s in JOBS["files"]["steps"] if "actions/attest@" in s.get("uses", ""))
    assert attest["with"]["subject-path"] == "${{ runner.temp }}/release/CashPilot-Desktop-*"


def _apps(folder: Path):
    """The eight files with the names inside that the package manifests rely on."""
    folder.mkdir()
    for name in ARCHIVES:
        if name.endswith(".zip"):
            with zipfile.ZipFile(folder / name, "w") as archive:
                archive.writestr("cashpilot-desktop.app/", name)
        elif name.endswith(".gz"):
            (folder / "CashPilot Desktop").write_text(name)
            subprocess.run(["tar", "-czf", name, "CashPilot Desktop"], cwd=folder, check=True)
            (folder / "CashPilot Desktop").unlink()
        else:
            (folder / name).write_text(name)
    (folder / "icon.png").write_text("icon")
    lines = [f"{_sha((folder / name).read_bytes())}  {name}\n" for name in ARCHIVES]
    (folder / SUMS).write_text("".join(lines))


def test_the_cask_can_be_made_from_a_folder_with_the_public_files(tmp_path):
    _apps(tmp_path / "assets")
    # Leave only the two macOS archives (and their checksums) that the macOS-only cask uses.
    for name in (*ARCHIVES[2:], "icon.png"):
        (tmp_path / "assets" / name).unlink()
    script = ROOT / "rust/packaging/desktop/manifests/render.sh"
    env = {**os.environ, "DESKTOP_RENDER_ASSETS": "", "DESKTOP_RENDER_CHECKED": str(tmp_path / "assets")}
    command = ["bash", str(script), "v4.0.0", str(tmp_path / "out")]
    done = subprocess.run(command, env=env, capture_output=True, text=True)
    assert done.returncode == 0, done.stderr
    assert "dry run" not in done.stderr and [path.name for path in (tmp_path / "out").iterdir()] == ["homebrew"]


@pytest.mark.parametrize("published", [True, False])
def test_a_published_release_fills_only_the_homebrew_cask(tmp_path, published):
    _apps(tmp_path / "assets")
    (tmp_path / "bin").mkdir()
    curl = tmp_path / "bin/curl"  # curl -fsSL --retry 3 -o FILE URL
    curl.write_text(f'#!/bin/sh\necho "${{6##*/}}" >> "{tmp_path}/fetched"\ncp "{tmp_path}/assets/${{6##*/}}" "$5"\n')
    curl.chmod(0o755)
    env = {**os.environ, "PATH": f"{tmp_path / 'bin'}:{os.environ['PATH']}", "DESKTOP_RENDER_ASSETS": ""}
    if not published:
        env["DESKTOP_RENDER_ASSETS"] = str(tmp_path / "assets")
    script = ROOT / "rust/packaging/desktop/manifests/render.sh"
    command = ["bash", str(script), "v4.0.0", str(tmp_path / "out")]
    done = subprocess.run(command, env=env, capture_output=True, text=True)
    assert done.returncode == 0, done.stderr
    cask = (tmp_path / "out/homebrew/cashpilotclub.rb").read_text()
    assert 'cask "cashpilotclub" do' in cask and 'version "4.0.0"' in cask
    assert all(_sha((tmp_path / "assets" / name).read_bytes()) in cask for name in ARCHIVES[:2])
    made = {path.name for path in (tmp_path / "out").iterdir()}
    assert made == ({"homebrew"} if published else {"homebrew", "aur", "winget"})
    if published:
        assert set((tmp_path / "fetched").read_text().split()) == {SUMS, *ARCHIVES[:2]}
        (tmp_path / "assets" / ARCHIVES[0]).write_text("changed")
        assert subprocess.run(command, env=env, capture_output=True).returncode != 0

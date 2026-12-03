"""The nightly translation sync publishes as GeiserX, with plain git and gh.

The job once pushed to a second account's fork and opened the PR through that
account's wrappers. That account is gone, so each of those calls failed. These
tests run sync_repo and open_sync_pr with every git and gh call recorded, and
check that the branch goes to origin and the PR opens from it.
"""

import importlib.util
import json
import pathlib
import subprocess
import sys
import types

import pytest

ROOT = pathlib.Path(__file__).resolve().parents[1]
JOB = ROOT / "scripts" / "i18n-sync"

_spec = importlib.util.spec_from_file_location("i18n_sync", JOB / "sync.py")
sync = importlib.util.module_from_spec(_spec)
sys.modules["i18n_sync"] = sync
_spec.loader.exec_module(sync)


class Recorder:
    """Stands in for sh(): records each command and answers like gh would."""

    def __init__(self, gh_list=()):
        self.calls = []
        self.gh_list = list(gh_list)

    def __call__(self, cmd, cwd, check=True, **kw):
        self.calls.append(list(cmd))
        out = ""
        # Matched on the subcommand only, so a call through any other tool gets the same
        # answer and the test fails on its assertions, not on a parse error.
        if cmd[1:3] == ["pr", "list"]:
            out = json.dumps(self.gh_list)
        elif cmd[1:3] == ["pr", "create"]:
            out = "https://github.com/GeiserX/CashPilot-web/pull/1\n"
        return subprocess.CompletedProcess(cmd, 0, out, "")


@pytest.fixture
def rec(monkeypatch, tmp_path):
    r = Recorder()
    monkeypatch.setattr(sync, "sh", r)
    monkeypatch.setattr(sync, "ROOT", tmp_path)
    (tmp_path / "logs").mkdir()
    (tmp_path / "repos" / "CashPilot-web").mkdir(parents=True)
    return r


def _stub_translation(monkeypatch, tmp_path):
    work = types.SimpleNamespace(
        keys=["k"],
        extra=[],
        unstamped=[],
        result={"k": "v"},
        failed={},
        surface=types.SimpleNamespace(name="web", fmt="json"),
        target=types.SimpleNamespace(locale="es", code="es"),
    )
    monkeypatch.setattr(sync, "gate_repo", lambda clone, repo: [])
    monkeypatch.setattr(sync, "plan_surface", lambda clone, s: [work])
    monkeypatch.setattr(sync, "plan_docs", lambda clone: [])
    monkeypatch.setattr(sync, "translate_work", lambda clone, w, claude: None)
    changed = tmp_path / "repos" / "CashPilot-web" / "es.json"
    monkeypatch.setattr(sync, "write_work", lambda clone, w: {changed})
    monkeypatch.setattr(sync, "run_checks", lambda clone, repo: [])
    monkeypatch.setattr(sync, "pr_text", lambda *a, **k: ("fix(i18n): title", "body"))


def _git_calls(rec):
    """Each git call without its leading `-c key=value` options."""
    out = []
    for c in rec.calls:
        if c[0] != "git":
            continue
        i = 1
        while c[i] == "-c":
            i += 2
        out.append(c[i:])
    return out


def test_git_signs_in_through_gh(rec):
    sync.git(sync.ROOT, "push", "-q", "origin", "HEAD:refs/heads/x")
    (cmd,) = rec.calls
    assert "credential.https://github.com.helper=" in cmd
    assert "credential.https://github.com.helper=!gh auth git-credential" in cmd


def test_sync_pushes_to_origin_and_opens_the_pr_from_that_branch(rec, monkeypatch, tmp_path):
    _stub_translation(monkeypatch, tmp_path)
    args = types.SimpleNamespace(no_push=False, dry_run=False, base="main", base_remote="origin")

    result = sync.sync_repo("CashPilot-web", args, [object()])

    tools = {c[0] for c in rec.calls}
    assert tools == {"git", "gh"}, f"only plain git and gh may run, got {tools}"
    git = _git_calls(rec)
    assert ["remote", "add"] not in [c[:2] for c in git], "the job adds no remote"
    fetches = [c for c in git if c[0] == "fetch"]
    assert fetches and all(c[2] == "origin" for c in fetches)
    lsremote = [c for c in git if c[0] == "ls-remote"]
    assert lsremote and lsremote[0][1] == "origin"
    pushes = [c for c in git if c[0] == "push"]
    assert len(pushes) == 1 and pushes[0][2] == "origin"
    branch = pushes[0][3].removeprefix("HEAD:refs/heads/")
    assert branch.startswith("i18n-sync/")

    assert result == "opened https://github.com/GeiserX/CashPilot-web/pull/1"
    create = next(c for c in rec.calls if c[:3] == ["gh", "pr", "create"])
    assert create[create.index("--repo") + 1] == "GeiserX/CashPilot-web"
    assert create[create.index("--head") + 1] == branch, "the PR head is the pushed branch, in the same repo"


def test_open_sync_pr_finds_our_branch_without_an_author_filter(rec):
    rec.gh_list = [
        {"url": "u-other", "headRefName": "feat/x", "isCrossRepository": False},
        {"url": "u-fork", "headRefName": "i18n-sync/2026-12-01", "isCrossRepository": True},
        {"url": "u-ours", "headRefName": "i18n-sync/2026-12-02", "isCrossRepository": False},
    ]
    assert sync.open_sync_pr("CashPilot-web") == "u-ours"
    (cmd,) = rec.calls
    assert cmd[:3] == ["gh", "pr", "list"]
    assert "--author" not in cmd
    assert cmd[cmd.index("--repo") + 1] == "GeiserX/CashPilot-web"


def test_open_sync_pr_none_when_only_other_prs_are_open(rec):
    rec.gh_list = [{"url": "u-fork", "headRefName": "i18n-sync/2026-12-01", "isCrossRepository": True}]
    assert sync.open_sync_pr("CashPilot-web") is None


@pytest.mark.parametrize("name", ["sync.py", "run.sh", "README.md"])
def test_job_has_no_second_remote(name):
    text = (JOB / name).read_text(encoding="utf-8")
    for word in ("remote add", "--base-remote", "base_remote"):
        assert word not in text, f"{name} still mentions {word}"

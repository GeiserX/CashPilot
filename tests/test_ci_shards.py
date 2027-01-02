"""The CI shards split the suite whole, and the workflow uses them as tests/shards.py says."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

from tests import shards

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "test.yml"
CHECK = ROOT / ".github" / "scripts" / "test-shards-check.py"

NODEIDS = [
    "tests/test_a.py::test_1",
    "tests/test_a.py::test_2",
    "tests/test_a.py::test_3",
    "tests/test_b.py::test_1",
    "tests/test_b.py::TestX::test_2[p]",
    "tests/test_c.py::test_1",
    "tests/test_d.py::test_1",
    "tests/test_d.py::test_2",
]


def _reports(nodeids, count):
    out = []
    for index in range(1, count + 1):
        keep = shards.select(nodeids, index, count)
        out.append(
            {
                "shard": index,
                "count": count,
                "collected": sorted(nodeids),
                "kept": sorted(n for n, k in zip(nodeids, keep, strict=True) if k),
            }
        )
    return out


class TestTheSplit:
    @pytest.mark.parametrize("count", [1, 2, 3, 4, 9])
    def test_every_test_lands_in_exactly_one_shard(self, count):
        picks = [shards.select(NODEIDS, i, count) for i in range(1, count + 1)]
        for column in zip(*picks, strict=True):
            assert sum(column) == 1

    def test_a_module_stays_in_one_shard(self):
        for index in (1, 2, 3):
            keep = shards.select(NODEIDS, index, 3)
            by_module = {}
            for nodeid, k in zip(NODEIDS, keep, strict=True):
                by_module.setdefault(shards.module_of(nodeid), set()).add(k)
            assert all(len(v) == 1 for v in by_module.values()), by_module

    def test_the_split_does_not_depend_on_collection_order(self):
        forward = {n: shards.select(NODEIDS, 1, 3)[i] for i, n in enumerate(NODEIDS)}
        backward_ids = list(reversed(NODEIDS))
        backward = {n: shards.select(backward_ids, 1, 3)[i] for i, n in enumerate(backward_ids)}
        assert forward == backward

    def test_heavy_modules_are_spread(self):
        weights = {"a": 100, "b": 100, "c": 100, "d": 100, "e": 1}
        out = shards.assign(weights, 4)
        assert sorted(out[m] for m in "abcd") == [1, 2, 3, 4]

    def test_the_slow_modules_get_different_shards(self):
        assert all((ROOT / module).is_file() for module in shards.SLOW)
        # By the number of tests alone, both slow modules land in one shard here.
        sizes = {**dict.fromkeys(shards.SLOW, 1), "tests/test_a.py": 50, "tests/test_b.py": 2}
        nodeids = [f"{module}::test_{i}" for module, n in sizes.items() for i in range(n)]
        keep = shards.select(nodeids, 1, 2)
        first = {shards.module_of(n) for n, k in zip(nodeids, keep, strict=True) if k}
        assert len(first & set(shards.SLOW)) == 1

    @pytest.mark.parametrize("value", ["", "2", "0/4", "5/4", "1/0", "a/b", "2/4/1", "-1/4"])
    def test_a_bad_shard_is_an_error_not_the_whole_suite(self, value):
        with pytest.raises(ValueError):
            shards.parse_shard(value)

    def test_a_good_shard_parses(self):
        assert shards.parse_shard("2/4") == (2, 4)
        assert shards.parse_shard(" 1 / 1 ") == (1, 1)


class TestTheCheck:
    def test_a_whole_split_passes(self):
        assert shards.check_reports(_reports(NODEIDS, 3)) == []

    def test_a_missing_shard_fails(self):
        reports = _reports(NODEIDS, 3)
        problems = shards.check_reports(reports[:2])
        assert any("no report from shard(s) [3]" in p for p in problems), problems
        assert any("ran in no shard" in p for p in problems), problems

    def test_a_test_dropped_from_every_shard_fails(self):
        reports = _reports(NODEIDS, 2)
        for r in reports:
            r["kept"] = [n for n in r["kept"] if n != "tests/test_c.py::test_1"]
        assert any("ran in no shard" in p and "test_c" in p for p in shards.check_reports(reports))

    def test_a_test_run_twice_fails(self):
        reports = _reports(NODEIDS, 2)
        reports[0]["kept"] = sorted(set(reports[0]["kept"]) | {reports[1]["kept"][0]})
        assert any("more than one shard" in p for p in shards.check_reports(reports))

    def test_shards_that_collected_different_tests_fail(self):
        reports = _reports(NODEIDS, 2)
        reports[1]["collected"] = reports[1]["collected"][:-1]
        assert any("did not collect the same tests" in p for p in shards.check_reports(reports))

    def test_no_reports_fail(self):
        assert shards.check_reports([]) == ["no shard reports were found"]

    def test_the_script_exits_by_what_it_found(self, tmp_path):
        def run(directory):
            return subprocess.run(
                # -S: no site-packages, as on the runner's own Python, which has no pytest.
                [sys.executable, "-I", "-S", str(CHECK), str(directory)],
                capture_output=True,
                text=True,
                check=False,
            )

        assert run(tmp_path).returncode == 2
        reports = _reports(NODEIDS, 2)
        for r in reports:
            (tmp_path / f"shard-report-{r['shard']}.json").write_text(json.dumps(r), encoding="utf-8")
        ok = run(tmp_path)
        assert ok.returncode == 0, ok.stdout + ok.stderr
        assert f"all {len(NODEIDS)} collected tests" in ok.stdout
        (tmp_path / "shard-report-2.json").unlink()
        bad = run(tmp_path)
        assert bad.returncode == 1
        assert "::error::" in bad.stdout


class TestPytestUsesTheSplit:
    """A real pytest run on a small folder of tests, sharded the way CI shards."""

    def _run(self, tmp_path, shard, report):
        suite = tmp_path / "suite"
        suite.mkdir(exist_ok=True)
        for name in ("a", "b", "c"):
            (suite / f"test_{name}.py").write_text(
                "".join(f"def test_{i}():\n    pass\n" for i in range(3)), encoding="utf-8"
            )
        # The same hook conftest.py registers, as a plugin of its own.
        (tmp_path / "shard_plugin.py").write_text(
            "import pytest\n\n\n@pytest.hookimpl(trylast=True)\n"
            "def pytest_collection_modifyitems(config, items):\n"
            "    from tests import shards\n\n    shards.keep_this_shard(config, items)\n",
            encoding="utf-8",
        )
        env = {
            **os.environ,
            shards.SHARD_ENV: shard,
            shards.REPORT_ENV: str(report),
            "PYTHONPATH": os.pathsep.join([str(tmp_path), str(ROOT)]),
        }
        return subprocess.run(
            [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "-p", "shard_plugin", "suite"],
            cwd=tmp_path,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_two_shards_run_every_test_once(self, tmp_path):
        reports = []
        for index in (1, 2):
            report = tmp_path / f"shard-report-{index}.json"
            out = self._run(tmp_path, f"{index}/2", report)
            assert out.returncode == 0, out.stdout + out.stderr
            reports.append(json.loads(report.read_text(encoding="utf-8")))
        assert shards.check_reports(reports) == []
        assert sum(len(r["kept"]) for r in reports) == 9

    @pytest.mark.parametrize("shard", ["3/2", ""])
    def test_a_bad_shard_stops_the_run(self, tmp_path, shard):
        out = self._run(tmp_path, shard, tmp_path / "r.json")
        assert out.returncode == pytest.ExitCode.USAGE_ERROR
        assert "CASHPILOT_TEST_SHARD" in out.stdout + out.stderr


class TestTheWorkflow:
    def _doc(self):
        return yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))

    def test_the_matrix_and_the_count_agree(self):
        job = self._doc()["jobs"]["pytest"]
        matrix = job["strategy"]["matrix"]["shard"]
        count = len(matrix)
        assert matrix == list(range(1, count + 1))
        assert job["env"]["CASHPILOT_TEST_SHARD"] == "${{ matrix.shard }}/" + str(count)
        assert job["name"].endswith(f"of {count})")

    def test_the_shards_run_the_whole_suite_with_no_filter(self):
        steps = self._doc()["jobs"]["pytest"]["steps"]
        (command,) = [s["run"] for s in steps if "pytest" in str(s.get("run", ""))]
        # ci-scope.sh narrows TESTS for a change in rust/ or the docs, and ci-scope.test.sh checks it.
        assert command.startswith('read -ra tests <<< "${TESTS:-tests/}"\nuv run pytest "${tests[@]}" ')
        for narrowing in (" -k ", " -m ", "--deselect", "--ignore", "-x"):
            assert narrowing not in f" {command} ", command

    def test_the_required_check_needs_every_job_and_runs_when_one_fails(self):
        doc = self._doc()
        test = doc["jobs"]["test"]
        assert set(test["needs"]) == set(doc["jobs"]) - {"test"}
        assert test["if"] == "always()"
        first = test["steps"][0]["run"]
        for need in test["needs"]:
            assert f"needs.{need}.result" in str(test["steps"][0]["env"])
        assert "= success" in first

    def test_the_required_check_verifies_the_split_and_the_coverage(self):
        runs = " ".join(str(s.get("run", "")) for s in self._doc()["jobs"]["test"]["steps"])
        assert "test-shards-check.py" in runs
        assert "--fail-under=90" in runs

    def test_every_job_uses_the_shipped_python(self):
        doc = self._doc()
        for name in ("pytest", "test"):
            versions = {
                str(s["with"]["python-version"])
                for s in doc["jobs"][name]["steps"]
                if "python-version" in (s.get("with") or {})
            }
            assert versions == {"3.15"}, name

    def test_the_shards_give_the_opt_in_tests_what_they_need(self):
        """Tests that skip without Docker or zsh would otherwise run nowhere."""
        job = self._doc()["jobs"]["pytest"]
        assert job["env"]["CASHPILOT_REAL_DOCKER"] == "1"
        assert any("zsh" in str(s.get("run", "")) for s in job["steps"])

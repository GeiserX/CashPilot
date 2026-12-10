"""A worker behind the socket proxy will not start with a bind list that leads to the host's root.

The proxy allows each path in CASHPILOT_COMPOSE_DIR and CASHPILOT_PROXY_BIND_MOUNTS
and compares text only. The worker's own per-deploy check (proxy_bind_refusal)
refuses nested entries, but a compromised worker skips its own checks and asks
the proxy directly. So the list itself must be safe, and the worker checks it at
start (orchestrator.bind_list_problem, worker_api._refuse_unsafe_bind_list).
"""

from __future__ import annotations

import asyncio
import os
import re
from pathlib import Path
from unittest.mock import MagicMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402

from app import orchestrator, worker_api  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
PROXY_SOCKET = f"unix://{orchestrator.PROXY_SOCKET_DIR}/docker.sock"


@pytest.fixture
def proxied(monkeypatch):
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.delenv(orchestrator.COMPOSE_DIR_ENV, raising=False)
    monkeypatch.delenv(orchestrator.BIND_MOUNTS_ENV, raising=False)

    def setting(compose="", binds=""):
        for env, value in ((orchestrator.COMPOSE_DIR_ENV, compose), (orchestrator.BIND_MOUNTS_ENV, binds)):
            if value:
                monkeypatch.setenv(env, value)
            else:
                monkeypatch.delenv(env, raising=False)

    return setting


def _proxy_allows(source: str) -> bool:
    """What the shipped compose file hands the proxy: the two settings, joined by a comma."""
    text = (ROOT / "docker-compose.yml").read_text()
    line = re.search(r"SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS=(\S+)", text).group(1)
    rendered = line.replace(
        "${CASHPILOT_COMPOSE_DIR:-/dev/null/cashpilot-compose-dir-unset}",
        os.getenv(orchestrator.COMPOSE_DIR_ENV) or "/dev/null/cashpilot-compose-dir-unset",
    ).replace(
        "${CASHPILOT_PROXY_BIND_MOUNTS:-/dev/null/cashpilot-bind-mounts-unset}",
        os.getenv(orchestrator.BIND_MOUNTS_ENV) or "/dev/null/cashpilot-bind-mounts-unset",
    )
    return source in rendered.split(",")


class TestTheEscape:
    """What a nested list gives a compromised worker, step by step."""

    def test_the_proxy_allows_both_the_outer_and_the_inner_folder(self, proxied):
        proxied(compose="/srv/cashpilot", binds="/srv/cashpilot/storj")
        assert _proxy_allows("/srv/cashpilot") and _proxy_allows("/srv/cashpilot/storj")

    def test_a_link_planted_through_the_outer_bind_makes_the_inner_one_the_hosts_root(self, tmp_path):
        outer = tmp_path / "srv-cashpilot"
        inner = outer / "storj"
        inner.mkdir(parents=True)
        # Container 1 binds the outer folder and swaps the inner one for a link.
        inner.rmdir()
        inner.symlink_to("/")
        # Container 2 binds the inner one: the kernel follows the link.
        assert os.path.realpath(inner) == "/"

    def test_the_worker_now_refuses_to_start_with_that_list(self, proxied):
        """The positive control: without the start check this list runs."""
        proxied(compose="/srv/cashpilot", binds="/srv/cashpilot/storj")
        docker_probe = MagicMock(return_value=False)
        with pytest.raises(RuntimeError) as caught:
            asyncio.run(_enter_lifespan(docker_probe))
        docker_probe.assert_not_called()  # refused before anything reached Docker
        message = str(caught.value)
        assert "will not start" in message
        assert (
            "/srv/cashpilot/storj (CASHPILOT_PROXY_BIND_MOUNTS) sits inside /srv/cashpilot (CASHPILOT_COMPOSE_DIR)"
            in message
        )


async def _enter_lifespan(docker_probe):
    with patch.object(orchestrator, "docker_available", docker_probe):
        async with worker_api.lifespan(worker_api.app):
            pass


class TestNestedEntries:
    @pytest.mark.parametrize(
        ("compose", "binds", "outer", "inner"),
        [
            ("/srv/cashpilot", "/srv/cashpilot/storj", "/srv/cashpilot", "/srv/cashpilot/storj"),
            ("/srv/cashpilot/compose", "/srv/cashpilot", "/srv/cashpilot", "/srv/cashpilot/compose"),
            ("", "/storage,/storage/storj", "/storage", "/storage/storj"),
            ("", "/storage/storj,/storage", "/storage", "/storage/storj"),
            ("", "/a,/b,/b/c/d", "/b", "/b/c/d"),
            # Spelling does not hide it: a trailing slash, letter case on a
            # case-insensitive disk, /var/run being /run.
            ("/srv/cashpilot/", "/srv/cashpilot/storj/", "/srv/cashpilot/", "/srv/cashpilot/storj/"),
            ("", "/Storage,/storage/storj", "/Storage", "/storage/storj"),
            ("", "/var/run/cp,/run/cp/x", "/var/run/cp", "/run/cp/x"),
        ],
    )
    def test_one_inside_another_is_refused_and_both_are_named(self, proxied, compose, binds, outer, inner):
        proxied(compose=compose, binds=binds)
        problem = orchestrator.bind_list_problem()
        assert problem is not None
        assert f"{inner} (" in problem and f"sits inside {outer} (" in problem

    def test_a_link_in_the_worker_view_is_followed(self, proxied, tmp_path):
        real = tmp_path / "real"
        (real / "storj").mkdir(parents=True)
        link = tmp_path / "link"
        link.symlink_to(real)
        proxied(binds=f"{real},{link}/storj")
        assert "sits inside" in (orchestrator.bind_list_problem() or "")

    def test_a_link_cannot_make_a_nested_pair_look_like_one_folder(self, proxied, tmp_path):
        """<d>/a/sub -> <d>/a resolves to <d>/a in the worker's view, but the proxy reads two paths, one inside the other."""
        outer = tmp_path / "a"
        outer.mkdir()
        (outer / "sub").symlink_to(outer)
        proxied(binds=f"{outer},{outer}/sub")
        assert "sits inside" in (orchestrator.bind_list_problem() or "")

    def test_apart_folders_start(self, proxied):
        proxied(compose="/srv/cashpilot", binds="/storage/storj,/storage/data/,/srv/cashpilot-data")
        assert orchestrator.bind_list_problem() is None

    def test_the_same_folder_twice_starts(self, proxied):
        proxied(compose="/srv/cashpilot", binds="/srv/cashpilot/")
        assert orchestrator.bind_list_problem() is None

    def test_nothing_listed_starts(self, proxied):
        proxied()
        assert orchestrator.bind_list_problem() is None


class TestEntriesThatAreRootInOneBind:
    @pytest.mark.parametrize(
        ("entry", "why"),
        [
            ("/", "the host's root folder"),
            ("/var/run", "/run/docker.sock"),
            ("/var/run/docker.sock", "/run/docker.sock"),
            ("/run", "/run/docker.sock"),
            ("/var/lib/docker/volumes/x", "/var/lib/docker"),
            ("/var/lib", "/var/lib/docker"),
            ("/etc", "/etc"),
            ("/usr/local", "/usr"),
            ("/root", "/root"),
            ("/home", "/home"),
            ("/proc/1", "/proc"),
        ],
    )
    def test_refused(self, proxied, entry, why):
        proxied(binds=entry)
        problem = orchestrator.bind_list_problem()
        assert problem is not None and why in problem

    def test_a_compose_folder_under_root_is_fine_but_not_root_itself(self, proxied):
        proxied(compose="/root/cashpilot")
        assert orchestrator.bind_list_problem() is None
        proxied(compose="/root")
        assert "/root" in (orchestrator.bind_list_problem() or "")

    def test_the_engines_own_folder_from_docker(self, proxied):
        proxied(binds="/mnt/docker-data/volumes")
        assert orchestrator.bind_list_problem() is None
        assert "/mnt/docker-data" in (orchestrator.bind_list_problem(docker_root="/mnt/docker-data") or "")


class TestSpellingsTheProxyReadsDifferently:
    @pytest.mark.parametrize(
        "binds", ["/a/../etc", "/srv/./x", "//srv/x", "srv/x", " /srv/x", "/srv/x,", "/srv/x,,/srv/y"]
    )
    def test_refused(self, proxied, binds):
        proxied(binds=binds)
        assert orchestrator.bind_list_problem() is not None

    def test_a_comma_in_the_compose_folder(self, proxied):
        proxied(compose="/srv/a,b")
        assert "comma" in (orchestrator.bind_list_problem() or "")


class TestTheWorkersOwnFolders:
    """The worker binds its data folder itself: an entry inside it, or holding it, is the same two steps."""

    def test_an_entry_inside_the_workers_data_folder(self, proxied):
        proxied(binds="/srv/cashpilot-data/storj")
        problem = orchestrator.bind_list_problem(mounts=["/srv/cashpilot-data"])
        assert problem is not None and "which this worker mounts itself" in problem

    def test_an_entry_holding_the_workers_data_folder(self, proxied):
        proxied(binds="/srv")
        problem = orchestrator.bind_list_problem(mounts=["/srv/cashpilot-data"])
        assert problem is not None and "holds /srv/cashpilot-data" in problem

    @pytest.mark.parametrize(
        ("compose", "binds", "listed"),
        [
            # The Unraid worker's filtered-socket folder and its /data, listed as they are.
            ("", "/run/cashpilot-docker", "/run/cashpilot-docker"),
            ("", "/var/run/cashpilot-docker", "/var/run/cashpilot-docker"),
            ("", "/mnt/user/appdata/cashpilot-worker", "/mnt/user/appdata/cashpilot-worker"),
            ("", "/storage/storj,/mnt/user/appdata/cashpilot-worker/", "/mnt/user/appdata/cashpilot-worker/"),
            # The worker never binds its compose folder itself (the update helper does).
            ("/mnt/user/appdata/cashpilot-worker", "", "/mnt/user/appdata/cashpilot-worker"),
        ],
        ids=["socket-folder", "socket-folder-var-run", "data-folder", "data-folder-slash", "as-compose-folder"],
    )
    def test_an_entry_that_is_a_folder_the_worker_mounts(self, proxied, compose, binds, listed):
        """A container that binds the worker's own folder gets its Docker socket or its keys."""
        proxied(compose=compose, binds=binds)
        problem = orchestrator.bind_list_problem(
            mounts=["/var/run/cashpilot-docker", "/mnt/user/appdata/cashpilot-worker"]
        )
        assert problem is not None and f"lists {listed}, a folder this worker mounts itself" in problem

    def test_read_from_docker(self, proxied):
        proxied(binds="/srv/cashpilot-data/storj")
        me = MagicMock(attrs={"Mounts": [{"Type": "bind", "Source": "/srv/cashpilot-data"}, {"Type": "volume"}]})
        client = MagicMock()
        client.info.return_value = {"DockerRootDir": "/var/lib/docker"}
        with patch.object(orchestrator, "_self_container", return_value=me):
            assert "mounts itself" in (orchestrator.bind_list_problem_from_docker(client) or "")

    @pytest.mark.parametrize(
        "me, info",
        [
            (RuntimeError("down"), {"DockerRootDir": "/var/lib/docker"}),
            (None, {"DockerRootDir": "/var/lib/docker"}),
            ("ok", RuntimeError("down")),
        ],
        ids=["own-container-unreadable", "own-container-not-found", "engine-folder-unreadable"],
    )
    def test_docker_that_cannot_say_is_not_a_pass(self, proxied, me, info):
        """An empty answer would let /srv/cashpilot-data/storj through while the worker binds /srv/cashpilot-data."""
        proxied(binds="/srv/cashpilot-data/storj")
        client = MagicMock()
        if isinstance(info, Exception):
            client.info.side_effect = info
        else:
            client.info.return_value = info
        found = MagicMock(attrs={"Mounts": [{"Type": "bind", "Source": "/srv/cashpilot-data"}]})
        lookup = {"side_effect": me} if isinstance(me, Exception) else {"return_value": found if me else None}
        with patch.object(orchestrator, "_self_container", **lookup), pytest.raises(orchestrator.BindListUnchecked):
            orchestrator.bind_list_problem_from_docker(client)


class TestTheStart:
    def test_a_raw_socket_worker_is_not_refused(self, monkeypatch):
        """It is root on its host already; the list protects nothing there."""
        monkeypatch.delenv("DOCKER_HOST", raising=False)
        monkeypatch.setenv(orchestrator.BIND_MOUNTS_ENV, "/storage,/storage/storj")
        worker_api._refuse_unsafe_bind_list()

    def test_a_check_docker_could_not_answer_runs_again_and_stops_the_worker(self, proxied, monkeypatch):
        """Pending, never passed: once Docker can say, a problem stops the worker."""
        proxied(binds="/srv/cashpilot-data/storj")
        answers = [orchestrator.BindListUnchecked("down"), orchestrator.BindListUnchecked("down"), "it mounts itself"]

        def check():
            answer = answers.pop(0)
            if isinstance(answer, Exception):
                raise answer
            return answer

        monkeypatch.setattr(worker_api, "_bind_list_problem_from_docker", check)
        monkeypatch.setattr(worker_api.lan_fence, "GUARD_SECONDS", 0)
        monkeypatch.setattr(worker_api, "_bind_list_task", None)
        kills = []
        monkeypatch.setattr(worker_api.os, "kill", lambda pid, sig: kills.append(sig))

        async def run():
            assert await worker_api._bind_list_from_docker_or_pending() is None
            await asyncio.wait_for(worker_api._bind_list_task, 5)

        asyncio.run(run())
        assert kills == [worker_api.signal.SIGTERM] and answers == []

    def test_a_pending_check_that_passes_leaves_the_worker_running(self, proxied, monkeypatch):
        proxied(binds="/storage/storj")
        answers = [orchestrator.BindListUnchecked("down"), None]

        def check():
            answer = answers.pop(0)
            if isinstance(answer, Exception):
                raise answer
            return answer

        monkeypatch.setattr(worker_api, "_bind_list_problem_from_docker", check)
        monkeypatch.setattr(worker_api.lan_fence, "GUARD_SECONDS", 0)
        monkeypatch.setattr(worker_api, "_bind_list_task", None)
        kills = []
        monkeypatch.setattr(worker_api.os, "kill", lambda pid, sig: kills.append(sig))

        async def run():
            await worker_api._bind_list_from_docker_or_pending()
            await asyncio.wait_for(worker_api._bind_list_task, 5)

        asyncio.run(run())
        assert kills == [] and answers == []

    def test_a_problem_found_once_docker_answers_stops_the_worker(self, proxied):
        proxied(binds="/srv/cashpilot-data/storj")
        with pytest.raises(RuntimeError, match="mounts itself"):
            worker_api._refuse_unsafe_bind_list(orchestrator.bind_list_problem(mounts=["/srv/cashpilot-data"]))

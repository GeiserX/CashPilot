"""The real-Docker tests retry a failed pull or build before they fail (tests/docker_pulls.py)."""

from __future__ import annotations

import re
from pathlib import Path

import pytest

from tests import docker_pulls

docker_errors = pytest.importorskip("docker.errors")


class FakeImages:
    def __init__(self, fail: int):
        self.fail, self.calls = fail, []

    def pull(self, repository, tag=None):
        self.calls.append((repository, tag))
        if len(self.calls) <= self.fail:
            raise docker_errors.APIError(f"{repository}: connection refused")
        return f"{repository}@{tag}"


class FakeClient:
    def __init__(self, fail: int):
        self.images = FakeImages(fail)


REF = "alpine:3.22@sha256:" + "a" * 64


def test_a_pull_that_fails_once_passes_on_the_second_try():
    client, slept = FakeClient(fail=1), []
    with pytest.warns(docker_pulls.PullRetried, match="try 1 failed"):
        got = docker_pulls.pull_pinned(client, REF, sleep=slept.append)
    assert got == "alpine@sha256:" + "a" * 64
    assert slept == [10]
    assert client.images.calls == [("alpine", "sha256:" + "a" * 64)] * 2


def test_a_bad_mirror_on_the_first_try_only_costs_one_retry():
    client, slept = FakeClient(fail=0), []
    seen = []

    def registry(n):
        seen.append(n)
        return "127.0.0.1:9/" if n == 1 else ""

    def pull(repository, tag=None):
        client.images.calls.append((repository, tag))
        if repository.startswith("127.0.0.1:9/"):
            raise docker_errors.APIError("dial tcp 127.0.0.1:9: connection refused")
        return repository

    client.images.pull = pull
    with pytest.warns(docker_pulls.PullRetried):
        assert docker_pulls.pull_pinned(client, REF, registry=registry, sleep=slept.append) == "alpine"
    assert seen == [1, 2] and slept == [10]


def test_three_failures_raise_the_last_one_after_waiting_10_then_30():
    client, slept = FakeClient(fail=5), []
    with pytest.warns(docker_pulls.PullRetried), pytest.raises(docker_errors.APIError):
        docker_pulls.pull_pinned(client, REF, sleep=slept.append)
    assert slept == [10, 30]
    assert len(client.images.calls) == 3


def test_an_error_it_does_not_retry_is_raised_at_once():
    slept = []

    def attempt(_n):
        raise KeyError("not a network failure")

    with pytest.raises(KeyError):
        docker_pulls.with_retries("x", attempt, retry_on=(docker_errors.APIError,), sleep=slept.append)
    assert slept == []


@pytest.mark.parametrize(
    ("ref", "want"),
    [
        ("alpine:3.22@sha256:ab", ("alpine", "sha256:ab")),
        ("alpine/socat:1.8.0.3@sha256:cd", ("alpine/socat", "sha256:cd")),
        ("localhost:5000/x@sha256:ef", ("localhost:5000/x", "sha256:ef")),
    ],
)
def test_a_pinned_ref_splits_into_repository_and_digest(ref, want):
    assert docker_pulls.split_pinned(ref) == want


@pytest.mark.parametrize("ref", ["alpine:3.22", "alpine/socat:1.8.0.3", "alpine@md5:x"])
def test_a_ref_without_a_digest_is_refused(ref):
    with pytest.raises(ValueError):
        docker_pulls.split_pinned(ref)


def test_the_real_docker_tests_pull_only_pinned_images_and_a_pinned_package():
    text = (Path(__file__).parent / "test_proxy_tunnel_real_docker.py").read_text(encoding="utf-8")
    refs = re.findall(r'^(?:ALPINE|SOCAT) = "([^"]+)"', text, re.MULTILINE)
    assert len(refs) == 2
    for ref in refs:
        docker_pulls.split_pinned(ref)
    assert re.search(r'^NFTABLES = "nftables=[0-9][^"]*-r[0-9]+"$', text, re.MULTILINE)
    assert "apk add --no-cache {NFTABLES}" in text

"""Pulls and builds from Docker Hub for the real-Docker tests, retried before they fail.

CI runs tests/test_proxy_tunnel_real_docker.py on every PR, and those tests
pull alpine and alpine/socat and install nftables with apk. A short Docker
Hub or Alpine mirror outage would turn the required check red for a reason
that has nothing to do with the PR. So each pull and the build get 3 tries,
10 s and then 30 s apart. Each failed try is a pytest warning, so a run that
needed a retry says so in its warnings summary.
"""

from __future__ import annotations

import time
import warnings
from collections.abc import Callable

#: The waits between tries: 3 tries in all.
WAITS = (10, 30)


class PullRetried(UserWarning):
    """A pull or build from the network failed once and was tried again."""


def with_retries[T](
    what: str,
    attempt: Callable[[int], T],
    *,
    retry_on: tuple[type[BaseException], ...],
    waits: tuple[float, ...] = WAITS,
    sleep: Callable[[float], None] = time.sleep,
) -> T:
    """``attempt(n)`` for n = 1, 2, ..., until one returns. The last failure is raised."""
    for n, wait in enumerate((*waits, None), start=1):
        try:
            return attempt(n)
        except retry_on as exc:
            if wait is None:
                raise
            warnings.warn(f"{what}: try {n} failed ({exc}); trying again in {wait:g} s", PullRetried, stacklevel=2)
            sleep(wait)
    raise AssertionError("unreachable")


def split_pinned(ref: str) -> tuple[str, str]:
    """``"alpine:3.22@sha256:ab"`` -> ``("alpine", "sha256:ab")``. Only a digest pin is accepted."""
    name, sep, digest = ref.partition("@")
    if not sep or not digest.startswith("sha256:"):
        raise ValueError(f"{ref!r} is not pinned by digest")
    repo = name.rsplit(":", 1)[0] if ":" in name.rsplit("/", 1)[-1] else name
    return repo, digest


def pull_pinned(client, ref: str, *, registry: Callable[[int], str] = lambda _n: "", **kwargs):
    """Pull ``ref`` by its digest, with retries. ``registry(n)`` prefixes try n's repository."""
    repo, digest = split_pinned(ref)
    from docker.errors import APIError

    return with_retries(
        f"pull {ref}",
        lambda n: client.images.pull(registry(n) + repo, tag=digest),
        retry_on=(APIError,),
        **kwargs,
    )

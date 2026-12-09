"""Fuzz the SSRF guard on worker URLs (app/worker_proxy.py).

A worker's URL comes from its heartbeat, and the UI later sends that worker's
bearer key to it. The guard must never accept a URL that reaches loopback,
link-local, the unspecified address or cloud metadata, whether the host is an
IP literal or a name that resolves to one. DNS is replaced by a resolver that
answers with addresses chosen by the fuzzer, so every rebinding answer is tried.
"""

import ipaddress
import socket
import sys
from urllib.parse import urlsplit

import atheris

with atheris.instrument_imports():
    from fastapi import HTTPException

    from app import cleartext, worker_proxy

BLOCKED = (
    ipaddress.ip_network("0.0.0.0/8"),
    ipaddress.ip_network("127.0.0.0/8"),
    ipaddress.ip_network("169.254.0.0/16"),
    ipaddress.ip_network("::/128"),
    ipaddress.ip_network("::1/128"),
    ipaddress.ip_network("fe80::/10"),
    ipaddress.ip_network("fd00:ec2::254/128"),
)

_answers: list[str] = []


def _fake_getaddrinfo(host, port, *args, **kwargs):
    if not _answers:
        raise socket.gaierror("no answer")
    return [(socket.AF_INET, socket.SOCK_STREAM, 6, "", (a, port or 0)) for a in _answers]


worker_proxy.socket.getaddrinfo = _fake_getaddrinfo


def _blocked(text: str) -> bool:
    addr = ipaddress.ip_address(text)
    if isinstance(addr, ipaddress.IPv6Address) and addr.ipv4_mapped is not None:
        addr = addr.ipv4_mapped
    return any(addr.version == net.version and addr in net for net in BLOCKED)


def _random_ip(fdp: atheris.FuzzedDataProvider) -> str:
    if fdp.ConsumeBool():
        return str(ipaddress.IPv4Address(fdp.ConsumeIntInRange(0, 2**32 - 1)))
    return str(ipaddress.IPv6Address(fdp.ConsumeIntInRange(0, 2**128 - 1)))


SCHEMES = ("http", "https", "HTTP", "ftp", "", "file", "javascript")
HOSTS = ("localhost", "localhost.localdomain", "worker.lan", "cashpilot-worker", "metadata.google.internal", "x.ts.net")


def _host(fdp: atheris.FuzzedDataProvider) -> str:
    choice = fdp.ConsumeIntInRange(0, 4)
    if choice == 0:
        ip = _random_ip(fdp)
        return f"[{ip}]" if ":" in ip else ip
    if choice == 1:
        return f"[::ffff:{ipaddress.IPv4Address(fdp.ConsumeIntInRange(0, 2**32 - 1))}]"
    if choice == 2:
        return fdp.PickValueInList(list(HOSTS))
    if choice == 3:
        # Decimal, octal and hex spellings of an IPv4 address.
        n = fdp.ConsumeIntInRange(0, 2**32 - 1)
        return fdp.PickValueInList([str(n), hex(n), "0" + oct(n)[2:]])
    return fdp.ConsumeUnicodeNoSurrogates(40)


def _url(fdp: atheris.FuzzedDataProvider) -> str:
    if fdp.ConsumeIntInRange(0, 9) == 0:
        return fdp.ConsumeUnicodeNoSurrogates(256)
    scheme = fdp.PickValueInList(list(SCHEMES))
    userinfo = fdp.ConsumeUnicodeNoSurrogates(8) + "@" if fdp.ConsumeBool() else ""
    port = f":{fdp.ConsumeIntInRange(0, 70000)}" if fdp.ConsumeBool() else ""
    path = fdp.ConsumeUnicodeNoSurrogates(20)
    return f"{scheme}://{userinfo}{_host(fdp)}{port}/{path}"


def TestOneInput(data: bytes) -> None:
    fdp = atheris.FuzzedDataProvider(data)
    _answers[:] = [_random_ip(fdp) for _ in range(fdp.ConsumeIntInRange(0, 3))]
    url = _url(fdp)

    # Pure helpers: any string in, never an exception out.
    cleartext.bearer_allowed(url)
    cleartext.host_of(url)
    worker_proxy.plain_http_refusal(url)

    try:
        safe_url, pinned = worker_proxy._validate_worker_url(url)
    except HTTPException as exc:
        assert exc.status_code in (400, 503), exc.status_code
        return
    except ValueError:
        # urlparse refuses some inputs (an invalid IPv6 literal, a bad port).
        return

    host = urlsplit(safe_url).hostname
    assert host, f"accepted a URL with no host: {url!r}"
    if pinned is None:
        assert not _blocked(host), f"accepted a blocked literal: {url!r}"
    else:
        assert pinned in _answers, (pinned, _answers)
        assert not any(_blocked(a) for a in _answers), f"pinned {pinned} while another answer is blocked: {_answers}"
        pinned_url, host_header = worker_proxy._pin_url_to_ip(safe_url, pinned)
        assert urlsplit(pinned_url).hostname == ipaddress.ip_address(pinned).compressed.lower(), pinned_url
        assert host_header


def main() -> None:
    atheris.instrument_all()
    atheris.Setup(sys.argv, TestOneInput)
    atheris.Fuzz()


if __name__ == "__main__":
    main()

"""A catalog entry of the wrong shape is a validation error, never an exception.

The loader drops an entry whose _validate answer is not empty and keeps loading
the rest. An exception instead stops the whole catalog from loading, so one
bad YAML file in a pull request (`env: 5`, `category: [a]`) would empty the
service list. The fuzzer in .clusterfuzzlite/fuzzers/fuzz_catalog_entry.py
found the first of these; each case below is one shape that used to raise.
"""

from __future__ import annotations

import copy
from pathlib import Path

import pytest
import yaml

from app import catalog

ROOT = Path(__file__).resolve().parent.parent
#: A real entry with docker.env, a UDP port range and a UI port, so every
#: check that reads those keys runs.
BASE = yaml.safe_load((ROOT / "services" / "bandwidth" / "mysterium.yml").read_text(encoding="utf-8"))


def _with(path: tuple, value) -> dict:
    entry = copy.deepcopy(BASE)
    node = entry
    for key in path[:-1]:
        node = node.setdefault(key, {})
    node[path[-1]] = value
    return entry


# (where, value, a word the error must contain)
CASES = [
    # The fuzzer's crash: docker.env iterated as a list.
    (("docker", "env"), 5, "docker.env"),
    (("docker", "env"), True, "docker.env"),
    (("docker", "env"), [{"key": {"a": 1}}], "docker.env[0]"),
    (("docker", "env"), [{"key": ["A"], "secret": True}], "docker.env[0]"),
    (("docker", "ui_port"), {"env": ["MYST_UI"], "port": 4449}, "docker.ui_port"),
    (("docker", "cap_add"), 5, "docker.cap_add"),
    # A string is iterable, so it used to pass as a list of single letters and
    # skip the network-capability rules.
    (("docker", "cap_add"), "NET_ADMIN", "docker.cap_add"),
    (("docker", "cap_add"), [["NET_ADMIN"]], "docker.cap_add"),
    (("docker", "cap_add"), [{"cap": "NET_ADMIN"}], "docker.cap_add"),
    (("docker", "cap_add"), [None], "docker.cap_add"),
    (("docker", "network_mode"), ["host"], "docker.network_mode"),
    (("docker", "network_mode"), True, "docker.network_mode"),
    (("docker", "privileged"), True, "docker.privileged"),
    (("docker", "privileged"), "yes", "docker.privileged"),
    (("docker", "image_by_arch"), ["x"], "docker.image_by_arch"),
    (("docker", "volumes"), 5, "docker.volumes"),
    (("docker", "volumes"), [["/:/host"]], "docker.volumes"),
    (("docker", "volumes"), [None], "docker.volumes"),
    (("docker", "devices"), True, "docker.devices"),
    (("docker", "devices"), [["/dev/dri"]], "docker.devices"),
    (("docker", "devices"), [None], "docker.devices"),
    (("docker",), "not-a-mapping", "docker"),
    (("docker",), None, "docker"),
    (("category",), ["bandwidth"], "category"),
    (("status",), {"a": 1}, "status"),
    (("device_link",), {"id_env": ["X"], "steps": "s"}, "device_link.id_env"),
    (("obligations",), [{"id": "a", "action": ["claim"]}], None),
    (
        ("obligations",),
        [{"id": "a", "action": "claim", "title": "t", "loss": "l", "when": {"since": ["x"], "days": 1}}],
        None,
    ),
    # The fuzzer's second crash: urlsplit raises on a bracket it cannot close.
    (("website",), "https://[", None),
    # The third: unknown keys of two types cannot be sorted together.
    (("obligations",), [{"id": "a", None: 1, "extra": 2}], None),
    # A whole number past a float's range, and a timeout past int()'s digit limit.
    (("docker", "traffic_stall"), {"share": 10**400}, "docker.traffic_stall"),
    (
        ("docker", "health_probe"),
        {"command": ["timeout", "9" * 5000, "true"], "checks": []},
        "docker.health_probe",
    ),
    (
        ("obligations",),
        [{"id": "a", "action": "claim", "title": "t", "loss": "l", "url": "https://[x", "when": {"every": "month"}}],
        None,
    ),
]


@pytest.mark.parametrize(("path", "value", "word"), CASES, ids=[f"{'.'.join(c[0])}={c[1]!r}" for c in CASES])
def test_a_wrong_shape_is_an_error_not_an_exception(path, value, word):
    errors = catalog._validate(_with(path, value), Path("services/bandwidth/mysterium.yml"))
    assert isinstance(errors, list) and all(isinstance(e, str) for e in errors), errors
    if word is not None:
        assert any(word in e for e in errors), errors


def test_the_base_entry_is_valid():
    """Otherwise every case above could pass on an error the base already had."""
    assert catalog._validate(copy.deepcopy(BASE), Path("services/bandwidth/mysterium.yml")) == []


def test_whitespace_padded_cap_add_still_enforces_netns_rules():
    entry = copy.deepcopy(BASE)
    entry["docker"]["cap_add"] = [" NET_ADMIN "]
    entry["docker"]["network_mode"] = "host"
    entry["docker"]["fence_gated"] = False
    errors = catalog._validate(entry, Path("services/bandwidth/mysterium.yml"))
    assert any("NET_ADMIN" in e and "network_mode: host" in e for e in errors), errors
    assert any("NET_ADMIN" in e and "fence_gated: true" in e for e in errors), errors


def test_whitespace_padded_gpu_device_is_still_rejected():
    entry = copy.deepcopy(BASE)
    entry["docker"]["devices"] = [" /dev/dri"]
    errors = catalog._validate(entry, Path("services/bandwidth/mysterium.yml"))
    assert any("/dev/dri" in e and "docker.gpu" in e for e in errors), errors


def test_address_file_with_wrong_docker_shape_is_an_error_not_an_exception():
    entry = copy.deepcopy(BASE)
    entry["docker"] = 5
    entry["payout"] = {
        "chain": "ethereum",
        "address_file": {"path": "/data/wallet.json", "format": "json", "field": "address"},
    }
    errors = catalog._validate(entry, Path("services/bandwidth/mysterium.yml"))
    assert any("docker must be a mapping" in e for e in errors), errors
    assert any("payout.address_file.path" in e for e in errors), errors

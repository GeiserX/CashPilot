"""Compare inert worker HTTP results at the external check and action boundaries.

The paired samples pin report summaries independently of Rust's aggregation.
They exercise the HTTP handlers, not evidence collection, fence changes, or
tunnel operation. Full isolation probe details are outside the fixture model.
Secure VM success is omitted because it requires a confirmed worker credential
and a host request. The existing eligibility refusal remains in the base matrix.
"""

from unittest.mock import patch


def _reports():
    """Pair Rust observations with the Python dependency's in-memory result."""
    incomplete = "The probe on the earner side returned an incomplete answer."
    report = {
        "tested_from": None,
        "groups": [],
        "internet": None,
        "not_answering_from_host": [],
        "addresses_left_out": [],
        "findings": [],
        "mode": "legacy",
        "fence": None,
        "node_firewall": None,
        "leftover_probes": [],
    }
    finding = {
        "kind": "example",
        "exposure": True,
        "detail": "Synthetic finding",
        "docs": "example",
    }
    yield (
        "check",
        {"findings": [], "complete": True},
        dict(report, status="isolated", reason=""),
    )
    yield (
        "check",
        {"findings": []},
        dict(report, status="could_not_test", reason=incomplete),
    )
    yield (
        "check",
        {"findings": [finding], "mode": "on", "reason": "Partial sample"},
        dict(
            report,
            status="exposed",
            findings=[finding],
            mode="on",
            reason="Partial sample",
        ),
    )

    checked_at = "2025-03-04T05:06:07+00:00"
    network = "cashpilot-isolated"
    passed = {
        "name": "runsc",
        "kernel": True,
        "dns": True,
        "kernel_why": "Synthetic kernel observation",
        "dns_why": "Synthetic DNS observation",
    }
    failed = {"name": "runsc-alt", "error": "Synthetic probe error"}
    yield (
        "gvisor",
        {"observations": []},
        {
            "state": "not_installed",
            "message": "Docker on this host has no gVisor runtime registered.",
            "checked_at": "1970-01-01T00:00:00+00:00",
            "network": "bridge",
            "runtimes": [],
        },
    )
    yield (
        "gvisor",
        {"observations": [passed], "checked_at": checked_at, "network": network},
        {
            "state": "green",
            "message": "Every earner that runs under gVisor here gets gVisor's kernel, and its name lookups work.",
            "checked_at": checked_at,
            "network": network,
            "runtimes": [passed],
        },
    )
    yield (
        "gvisor",
        {"observations": [passed, failed], "checked_at": checked_at},
        {
            "state": "red",
            "message": "gVisor is not protecting the earners correctly on this host; see each runtime below.",
            "checked_at": checked_at,
            "network": "bridge",
            "runtimes": [passed, dict(failed, kernel=False, dns=False)],
        },
    )

    fence = {"backend": "nft", "applied_at": 1_700_000_000.25}
    enabled = {
        "mode": "on",
        "network": network,
        "fence": dict(fence, state="applied", error=""),
        "guard": {},
        "unfenced": [],
    }
    outside = [
        {"name": "zeta", "running": True},
        {"name": "beta", "running": False},
        {"name": "alpha", "running": False},
        {"name": "alpha", "running": True},
    ]
    yield (
        "enable",
        dict(fence, applied=True, outside=[]),
        dict(enabled, earners_outside=[], earners_outside_restarting=[], earners_outside_stopped=[]),
    )
    yield (
        "enable",
        dict(fence, applied=True, outside=outside),
        dict(
            enabled,
            earners_outside=["alpha", "zeta"],
            earners_outside_restarting=[],
            earners_outside_stopped=["beta"],
        ),
    )

    # Fixed sample from the pinned worker endpoint test. No address is contacted.
    exit_sample = {"ip": "93.184.215.14"}
    yield "proxy_test", {"outcome": "distinct_public"}, exit_sample
    yield (
        "proxy_test",
        {"outcome": "distinct_public", "country": "DE", "ms": 812},
        dict(exit_sample, country="DE", ms=812),
    )


def cases(add):
    requests = {
        "check": ("isolation-check", None),
        "gvisor": ("layers/gvisor-check", None),
        "enable": ("isolation", {"enable": True}),
        "proxy_test": (
            "proxy-test",
            {"proxy": {"kind": "http", "host": "proxy.invalid", "port": 8080}},
        ),
    }
    for field, observations, _ in _reports():
        path, body = requests[field]
        add(
            f"POST /api/{path}",
            body=body,
            fixture={
                "_scenario": "readiness_success",
                "isolation": {field: observations},
            },
        )


def configure(stack, worker, probe):
    boundaries = {
        "check": (worker.isolation_check, "run"),
        "gvisor": (worker.gvisor_check, "run"),
        "enable": (worker.lan_fence, "enable"),
        "proxy_test": (worker.proxy_tunnel, "test"),
    }
    for field, observations, result in _reports():
        if probe["fixture"]["isolation"] == {field: observations}:
            if field == "proxy_test":
                stack.enter_context(patch.object(worker, "_detect_egress_ip", return_value="192.0.2.10"))
            module, attribute = boundaries[field]
            stack.enter_context(patch.object(module, attribute, return_value=result))
            return
    raise AssertionError("Unknown readiness observation")

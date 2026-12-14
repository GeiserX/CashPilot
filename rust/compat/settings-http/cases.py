"""Fixed synthetic scenarios, shared by the checker and the isolated ASGI process."""

from dataclasses import dataclass, field
from hashlib import sha256


@dataclass(frozen=True)
class Step:
    method: str
    path: str
    status: int = 200
    role: str | None = "owner"
    body: dict | None = None

    def request(self):
        return dict(method=self.method, path=self.path, role=self.role, body=self.body)


@dataclass(frozen=True)
class Scenario:
    group: str
    steps: list[Step]
    fixture: dict = field(default_factory=dict)

    def request(self):
        return dict(group=self.group, steps=[step.request() for step in self.steps], fixture=self.fixture)


def denied(method, path, body=None):
    for role in (None, "fleet", "reader", "viewer", "writer"):
        yield Step(method, path, 401 if role is None else 403, role, body)


def directory():
    group = "user-directory"
    users = "/api/users"
    target = users + "/4"
    read = Step("GET", users)
    rows = [
        {"id": 4, "username": "alpha", "role": "viewer", "created_at": "2025-01-04 00:00:00"},
        {"id": 1, "username": "beta", "role": "owner", "created_at": "2025-01-01 00:00:00"},
    ]
    yield Scenario(group, [read])
    yield Scenario(
        group,
        [
            read,
            *denied("GET", users),
            *denied("PATCH", target, {"role": "writer"}),
            *denied("DELETE", target),
            read,
            Step("PATCH", target, body={"role": "writer"}),
            read,
            Step("PATCH", target, body={"role": "owner"}),
            read,
            Step("PATCH", target, body={"role": "viewer"}),
            read,
            Step("PATCH", target, 400, body={"role": "unsupported"}),
            Step("PATCH", users + "/1", 400, body={"role": "viewer"}),
            Step("DELETE", users + "/1", 400),
            read,
            Step("DELETE", target),
            read,
            Step("PATCH", target, 404, body={"role": "writer"}),
            Step("DELETE", target, 404),
            read,
        ],
        {"users": rows},
    )
    # Caller 1 has no directory row in this independent snapshot.
    yield Scenario(
        group, [Step("PATCH", target, 400, body={"role": "viewer"}), read], {"users": [{**rows[0], "role": "owner"}]}
    )


def settings():
    group = "service-settings"
    path = "/api/config"
    read = Step("GET", path)
    initial = {"power_price_per_kwh": "0.18", "power_currency": "EUR"}
    expected = {"price": "0.18", "currency": "EUR"}

    def save(data, status=200, tariff=None):
        body = {"data": data}
        if tariff is not None:
            body["expected_tariff"] = tariff
        return Step("POST", path, status, body=body)

    yield Scenario(group, [read, *denied("GET", path), *denied("POST", path, {"data": initial}), read])
    yield Scenario(
        group,
        [
            read,
            save({"sample_signup_bonus": " 3.50 "}),
            read,
            save({"worker_7_rent": " 12.50 ", "worker_7_rent_currency": " eur "}),
            read,
            save({"worker_7_rent": ""}),
            read,
            save({"worker_7_heat": "fuel"}, 400),
            save({"worker_7_heat": "heat_pump", "worker_7_heat_months": "1,2,12"}),
            read,
            save({"worker_7_heat_months": ""}, 400),
            save({"worker_7_rent_currency": "EU"}, 400),
            save({"worker_7_upgrade_mode": "invalid"}, 400),
            read,
            save({"power_price_per_kwh": "0.22"}, tariff=expected),
            read,
            # A stale precondition rejects the entire edit with HTTP 200.
            save({"power_price_per_kwh": "0.99", "power_currency": "USD"}, tariff=expected),
            read,
            save({"power_price_per_kwh": "", "electricity_price_per_kwh": ""}),
            read,
        ],
        {"config": initial, "services": [{"slug": "sample", "fields": []}]},
    )


def workers():
    group = "worker-health"
    layers = "/api/layers"
    base = "/api/workers/7/"
    choice = base + "runtime-choice"
    read = Step("GET", layers, role="reader")
    worker = {"id": 7, "status": "online", "has_url": True}
    runtime = {"name": "runsc", "gvisor": True, "hostnet": True}
    info = {
        "os": "Linux",
        "features": ["runtime_choice", "gvisor_check"],
        "layers": {"runtimes": [runtime], "kvm": True},
    }
    fixture = {
        "catalog": {"example": {"name": "Example service"}},
        "workers": [
            {
                **worker,
                "system_info": info,
                "containers": [
                    {"slug": "example", "runtime": "runc", "status": "running"},
                    {"slug": "example", "runtime": "runsc", "status": "stopped"},
                ],
            },
            {"id": 8, "system_info": {"os": "Android"}},
            {"id": 9, "system_info": {"device_type": "desktop"}},
        ],
    }
    yield Scenario(
        group,
        [
            Step("GET", layers, 401, None),
            Step("GET", layers, 403, "fleet"),
            read,
            Step("GET", layers, role="viewer"),
            Step("GET", layers, role="writer"),
            *denied("POST", choice, {"choice": "runc"}),
            Step("POST", choice, 404, body={"choice": None}),
            Step("POST", choice, 400, body={"choice": "other"}),
            Step("POST", choice, 422, body={}),
        ],
    )
    yield Scenario(
        group,
        [
            read,
            Step("POST", choice, body={"choice": "gvisor"}),
            read,
            Step("POST", choice, body={"slug": "example", "choice": "gvisor"}),
            read,
            Step("POST", choice, body={"slug": "example", "choice": None}),
            read,
            Step("POST", choice, body={"choice": None}),
            read,
            Step("POST", choice, 404, body={"choice": None, "slug": "missing"}),
        ],
        fixture,
    )
    yield Scenario(
        group,
        [read, Step("POST", choice, 409, body={"choice": "gvisor"})],
        {"workers": [{**worker, "system_info": {**info, "layers": {"runtimes": []}}}]},
    )

    for suffix in ("isolation-check", "gvisor-check", "secure-vm/selftest", "isolation"):
        yield Scenario(group, list(denied("POST", base + suffix)))

    for suffix in ("isolation-check", "gvisor-check", "secure-vm/selftest", "isolation"):
        yield Scenario(group, [Step("POST", base + suffix, 404)])
        yield Scenario(group, [Step("POST", base + suffix, 503)], {"workers": [{"id": 7}]})

    passed = {
        "name": "runsc",
        "kernel": True,
        "dns": True,
        "kernel_why": "gVisor's kernel answered (gvisor)",
        "dns_why": "fixture resolved",
    }
    failed = {"name": "alternate", "error": "Synthetic observation unavailable"}
    finding = {"kind": "sample", "exposure": True, "detail": "Synthetic finding", "docs": "example"}
    applied = {"applied": True, "backend": "nft", "applied_at": 1_700_000_000.25}
    outside = [
        {"name": "zeta", "running": True},
        {"name": "beta", "running": False},
        {"name": "alpha", "running": False},
        {"name": "alpha", "running": True},
        {"name": "zeta", "running": True},
    ]
    for suffix, key, observations in [
        ("isolation-check", "check", {"findings": [], "complete": True}),
        ("isolation-check", "check", {"findings": [], "reason": "Incomplete sample"}),
        ("isolation-check", "check", {"findings": [finding], "reason": "Partial sample"}),
        ("gvisor-check", "gvisor", {"observations": []}),
        ("gvisor-check", "gvisor", {"observations": [passed]}),
        ("gvisor-check", "gvisor", {"observations": [passed, failed]}),
        ("secure-vm/selftest", "selftest", {"confirmed_worker": True, "secure_vm": True, "accepted": True}),
        ("isolation", "enable", {**applied, "outside": []}),
        ("isolation", "enable", {**applied, "outside": outside}),
    ]:
        yield Scenario(
            group, [Step("POST", base + suffix)], {"workers": [{**worker, "isolation": {key: observations}}]}
        )


def public_sample(slug):
    """Plain text for the in-memory byte counter and digest, never a bundle."""
    return f"Public metadata for {slug}\n".encode("ascii") * 16


def restore_metadata():
    upload = Step("POST", "/api/restore/upload")

    def choose(worker, status):
        return Step("POST", "/api/restore", status, body={"upload_id": "simulation-1", "worker_id": worker})

    def metadata(slug):
        sample = public_sample(slug)
        return {
            "bytes": len(sample),
            "sha256": sha256(sample).hexdigest(),
            "header_bytes": 128,
            "valid_header": True,
            "version": 1,
            "mode": "passphrase",
            "slug": slug,
        }

    online = {"id": 7, "name": "alpha", "status": "online", "features": ["state_restore"]}
    yield Scenario(
        "restore",
        [
            choose(7, 404),
            upload,
            choose(8, 409),
            choose(10, 404),
            choose(7, 400),
        ],
        {
            "simulation": True,
            "upload": metadata("mysterium"),
            "workers": [
                online,
                {"id": 8, "status": "offline"},
                {"id": 9, "status": "online"},
                {"id": 10, "android": True},
                {"id": 11, "desktop": True},
            ],
        },
    )

    # The export came from a removed worker. Only a related restore still runs.
    known = metadata("anyone-protocol")
    row = {"slug": known["slug"], "origin": "sample-node"}
    yield Scenario(
        "restore",
        [upload, choose(7, 409)],
        {
            "simulation": True,
            "upload": known,
            "workers": [online, {**online, "id": 8, "name": "beta", "runs": [known["slug"]]}],
            "ledger": [
                {**row, "worker_id": 12, "sha256": known["sha256"], "source": "export", "first_seen": 10},
                {**row, "worker_id": 8, "sha256": "b" * 64, "source": "restore", "first_seen": 20},
            ],
        },
    )


def scenarios():
    yield from directory()
    yield from settings()
    yield from workers()
    for path in ("/api/restore", "/api/restore/upload"):
        yield Scenario("restore", list(denied("POST", path)))
    yield Scenario(
        "api-docs",
        [
            *denied("GET", "/api/openapi.json"),
            *(Step("GET", "/api/docs", 403, role) for role in ("fleet", "reader", "viewer", "writer")),
        ],
    )
    # Tower receives a synthetic route inventory including the hidden GETs.
    # ASGI generates its own document from registered routes in reference.py.
    hidden = {path: {"get": {}} for path in ("/api/docs", "/api/openapi.json")}
    sample = {
        "get": {
            "operationId": "sample",
            "summary": "Sample observation",
            "responses": {"204": {"description": "No sample"}},
            "x-sample": {"labels": ["zeta", "alpha"], "enabled": False},
        }
    }
    for paths in (hidden, {**hidden, "/api/sample": sample}):
        schema = {"openapi": "3.1.0", "info": {"title": "Sample", "version": "1"}, "paths": paths}
        yield Scenario("api-docs", [Step("GET", "/api/openapi.json")], {"schema": schema})

    # A declared slot makes the service known. There is no stored setting.
    health = "/api/credentials/health"
    clear = "/api/config/sample"
    yield Scenario(
        "service-settings",
        [
            Step("GET", health, 401, None),
            Step("GET", health, 403, "fleet"),
            Step("GET", health, 403, "reader"),
            Step("GET", health, role="viewer"),
            Step("GET", health, role="writer"),
            *denied("DELETE", clear),
            Step("DELETE", "/api/config/missing", 404),
            Step("DELETE", clear),
            Step("DELETE", clear),
            Step("GET", health),
        ],
        {"services": [{"slug": "sample", "fields": [{"name": "slot"}]}]},
    )

    yield from restore_metadata()


def select(group):
    return [scenario for scenario in scenarios() if not group or scenario.group == group]

"""Fixed, offline control probes. All request text is synthetic."""

import json
from dataclasses import dataclass, field, replace


@dataclass(frozen=True)
class Case:
    group: str
    method: str
    path: str
    status: int = 200
    role: str | None = "owner"
    body: object = ""
    fixture: dict = field(default_factory=dict)
    incomplete: bool = False
    byte_range: str | None = None

    def request(self):
        text = self.body if isinstance(self.body, str) else json.dumps(self.body, separators=(",", ":"))
        return dict(
            group=self.group,
            method=self.method,
            path=self.path,
            role=self.role,
            body=text,
            fixture=self.fixture,
            byte_range=self.byte_range,
        )


def roles(group, method, path, minimum, status=200, body=""):
    # Exercise each real guard with a well-formed request. An allowed role
    # can still hit an empty-state 404/503 or a domain validation error.
    ordered = ("reader", "viewer", "writer", "owner")
    for role in (None, "fleet", *ordered):
        if role is None:
            expected = 401
        elif role == "fleet" or ordered.index(role) < ordered.index(minimum):
            expected = 403
        else:
            expected = status
        yield Case(group, method, path, expected, role, body)


def service_control():
    group = "service-control"
    yield from roles(group, "GET", "/api/status", "viewer")
    for method, path in [
        ("POST", "/api/stop/fixture"),
        ("POST", "/api/restart/fixture"),
        ("DELETE", "/api/remove/fixture"),
        ("POST", "/api/services/fixture/start"),
        ("POST", "/api/services/fixture/stop"),
        ("POST", "/api/services/fixture/restart"),
        ("GET", "/api/services/fixture/logs"),
        ("DELETE", "/api/services/fixture"),
        ("DELETE", "/api/deployments/fixture"),
    ]:
        forget = path.startswith("/api/deployments/")
        yield from roles(group, method, path, "writer", 200 if forget else 503)
        yield Case(group, method, path + "?worker_id=77", 200 if forget else 404)
        yield Case(group, method, path + "?worker_id=no", 422, incomplete=path.startswith("/api/services/"))

    for route, query, status in [
        ("stop", "instance=0", 400),
        ("restart", "instance=11", 400),
        ("start", "worker_id=8&instance=0", 400),
        ("start", "instance=0", 503),
        ("restart", "instance=bad&instance=10", 503),
        ("stop", "instance=2.0", 503),
    ]:
        yield Case(group, "POST", f"/api/services/fixture/{route}?{query}", status)
    yield Case(group, "GET", "/api/services/fixture/logs?lines=0&instance=1", 503)
    yield Case(group, "GET", "/api/services/fixture/logs?lines=abc&worker_id=&instance=x", 422, incomplete=True)
    yield Case(group, "DELETE", "/api/remove/fixture?delete_volumes=no&only_if_restore_unfinished=off", 503)
    yield Case(group, "DELETE", "/api/remove/fixture?allow_delete_critical=yes", 403, "writer")
    yield Case(group, "DELETE", "/api/remove/fixture?delete_volumes=bad&allow_delete_critical=", 422)
    yield Case(group, "POST", "/api/stop/fixture?worker_id=bad", 422, None)
    # Supply the same raw, JSON-text heartbeat columns to both projections.
    for worker in [
        {
            "containers": '[{"slug":"alpha","instance":2,"cpu_percent":0.25},{"slug":"beta"}]',
            "system_info": '{"docker_available":true,"arch":"amd64"}',
        },
        {
            "apps": '[{"slug":"demo","running":true},{"slug":"idle","running":false},{"slug":"other"}]',
            "system_info": '{"device_type":"android"}',
        },
        {"containers": '[{"slug":"demo","status":"running"}]', "system_info": '{"device_type":"desktop"}'},
    ]:
        workers = [
            {"id": 1, "name": "box", "status": "online", **worker},
            {"id": 2, "name": "away", "status": "offline", "containers": '[{"slug":"ignored"}]'},
        ]
        yield Case(group, "GET", "/api/status", fixture={"workers": workers})


def worker_directory():
    group = "worker-directory"
    base = "/api/workers"
    yield from roles(group, "GET", base, "viewer")
    yield from roles(group, "GET", base + "/77", "viewer", 404)
    yield from roles(group, "DELETE", base + "/77", "owner", 404)
    command = base + "/77/command"
    yield from roles(group, "POST", command, "writer", 400, {"command": "unknown"})
    yield from roles(group, "POST", command, "owner", 400, {"command": "deploy", "spec": {"settle_seconds": 0}})
    for method in ("GET", "DELETE"):
        yield Case(group, method, base + "/-1", 404)
        yield Case(group, method, base + "/bad", 422, incomplete=True)
    for name in ("stop", "restart", "start"):
        yield Case(group, "POST", command, 404, "writer", {"command": name, "slug": "fixture"})
    for body in ({}, {"command": 2}, {"command": "stop", "spec": []}):
        yield Case(group, "POST", command, 422, body=body, incomplete=True)

    # A trusted host observation binds this fake client to UID 1. No key,
    # enrollment flow, HTTP transport or actual worker is involved.
    worker = {"id": 1, "client_id": "sample", "key_confirmed": True, "system_info": "{}"}
    fixture = {"workers": [worker], "catalog": ["bitping"], "today": "2024-03-01"}
    for row in [
        {"name": "box", "containers": '[{"status":"running"},{"status":"stopped"}]'},
        {"name": "phone", "apps": '[{"running":true},{"running":false}]', "system_info": '{"device_type":"android"}'},
        {"containers": "unreadable", "apps": "unreadable", "system_info": "unreadable", "key_confirmed": False},
    ]:
        for role in ("owner", "viewer"):
            yield Case(group, "GET", base + "/1", role=role, fixture={"workers": [{**worker, **row}]})
    for path in (base + "/earnings-import", base + "/retire"):
        yield Case(group, "POST", path, 400, "worker", {"client_id": " "})
        yield Case(group, "POST", path, 403, "fleet", {"client_id": "sample"})
        yield Case(group, "POST", path, 422, "worker", {}, incomplete=True)
    yield Case(group, "POST", base + "/retire", 403, "worker", {"client_id": "sample"}, fixture)
    vm = {**worker, "system_info": '{"secure_vm":{}}'}
    yield Case(group, "POST", base + "/retire", 200, "worker", {"client_id": "sample"}, {"workers": [vm]})
    yield Case(group, "DELETE", base + "/1", fixture=fixture)
    row = {"date": "2024-02-29", "slug": "bitping", "balance": 2.5}
    other = {**row, "slug": "unmapped"}
    for readings in ([], [row], [row, other, other, {**row, "slug": ""}], [row, {**row, "balance": 3}]):
        yield Case(
            group,
            "POST",
            base + "/earnings-import",
            200,
            "worker",
            {"client_id": "sample", "readings": readings},
            fixture,
        )
    for invalid in ({**row, "date": "2024-02-30"}, {**row, "date": "bad"}, {"date": "2024-01-01"}):
        yield Case(
            group,
            "POST",
            base + "/earnings-import",
            422,
            "worker",
            {"client_id": "sample", "readings": [invalid]},
            fixture,
            incomplete=True,
        )


def imports():
    group = "import"
    base = "/api/import"
    custom = "/api/custom-services"
    definition = {"name": "Sample Box", "image": "example/box:1.2"}
    yield from roles(group, "GET", custom, "viewer")
    yield from roles(group, "POST", custom, "owner", 200, definition)
    yield from roles(group, "PUT", custom + "/custom-missing", "owner", 404, definition)
    yield from roles(group, "DELETE", custom + "/custom-missing", "owner", 404)
    yield from roles(group, "GET", base + "/drafts", "owner")
    yield from roles(group, "DELETE", base + "/drafts/absent", "owner", 404)
    yield from roles(group, "POST", base + "/drafts/absent/deploy", "owner", 404)
    yield from roles(group, "POST", base + "/preview", "owner", 400, {})
    yield from roles(group, "POST", base + "/apply", "owner", 400, {})
    for patch in [
        {"name": " "},
        {"image": "bad image"},
        {"env": [{"key": "1bad"}]},
        {"env": [{"key": "DUP"}, {"key": "DUP"}]},
        {"command": "two\nlines"},
        {"data_path": "relative"},
        {"data_path": "/"},
        {"mem_limit": "5m"},
        {"mem_limit": "invalid"},
    ]:
        yield Case(group, "POST", custom, 400, body={**definition, **patch})
    yield Case(group, "POST", custom, body={"name": "New Item", "image": "example/box:latest"})
    yield Case(group, "POST", custom, body={**definition, "mem_limit": "64M", "data_path": "/state"})
    stored = {
        **definition,
        "mem_limit": "64m",
        "data_path": "/state",
        "command": "sample",
        "env": [{"key": "LABEL", "value": "café", "secret": False}],
    }
    custom_fixture = {"custom_services": {"custom-sample-box": stored}}
    for role in ("owner", "writer", "viewer"):
        yield Case(group, "GET", custom, role=role, fixture=custom_fixture)
    yield Case(group, "POST", custom, body=definition, fixture=custom_fixture)
    yield Case(group, "PUT", custom + "/custom-sample-box", body=definition, fixture=custom_fixture)
    yield Case(group, "DELETE", custom + "/custom-sample-box", fixture=custom_fixture)
    drafts = {
        "import_drafts": [
            {"slug": slug, "source": "money4band", "imported_at": "2024-03-01 12:00:00", "keys": []}
            for slug in ("absent", "mysterium")
        ]
    }
    yield Case(group, "GET", base + "/drafts", fixture=drafts)
    yield Case(group, "DELETE", base + "/drafts/mysterium", fixture=drafts)
    yield Case(group, "POST", custom, 422, body={}, incomplete=True)
    yield Case(group, "POST", base + "/drafts/absent/deploy?worker_id=bad", 422, incomplete=True)

    def upload(text, source="auto"):
        return {"files": [{"name": "example", "content": text}], "source": source}

    preview = base + "/preview"
    for path in (preview, base + "/apply"):
        for raw in ("", "{", "[]", "null"):
            yield Case(group, "POST", path, 400, body=raw)
        yield Case(group, "POST", path, 413, body=" " * (256 * 1024 + 1))
    for body in [
        {"source": "unknown"},
        {"files": []},
        {"files": [None]},
        {"files": [{}]},
        {"files": [{"content": ""}] * 5},
        upload("no marker"),
        upload("a\x00b"),
        upload("x" * 8193),
        upload("x\n" * 5001),
        upload('{"apps":1}', "money4band"),
        upload('{"apps":{}}', "cashfactory"),
        upload("M4B_DASHBOARD_PORT=1\nUSE_PROXIES=false"),
    ]:
        yield Case(group, "POST", preview, 400, body=body)
    for text in ("{invalid", "M4B_ENCRYPTED:fixture"):
        yield Case(group, "POST", preview, 400, body=upload(text), incomplete=True)
    yield Case(group, "POST", preview, 413, body=upload("x" * 65537))
    for body in [
        upload('{"apps":{}}'),
        upload('{"apps":{"absent":{}}}'),
        upload('{"apps":{"honeygain":{"enabled":true}}}'),
        upload("COMPOSE_PROJECT_NAME=money4band"),
        upload("_COMPOSE_PROJECT_NAME=cashfactory"),
        upload("USE_PROXIES=false"),
        upload("UNMAPPED=1", "cashfactory"),
        upload("MYSTNODE_PORT=3000", "money4band"),
        upload("SAMPLE=0", "internetincome"),
    ]:
        yield Case(group, "POST", preview, body=body, incomplete=True)
    for fields in [
        {"slugs": []},
        {"slugs": [42]},
        {"slugs": ["absent"], "extra": 1},
        {"slugs": ["absent"], "extra": {"absent": 1}},
        {"slugs": ["absent"]},
    ]:
        yield Case(group, "POST", base + "/apply", 400, body={**upload('{"apps":{}}'), **fields})
    for slugs in (["mysterium"], ["mysterium", "mysterium"]):
        body = {**upload("MYSTNODE_PORT=3000", "money4band"), "slugs": slugs}
        yield Case(group, "POST", base + "/apply", body=body)


def claims():
    group = "claims"
    base = "/api/claims"
    missing = base + "/missing"
    action = "/api/obligations/missing/cash-out"
    for method, path, minimum, status, body in [
        ("GET", base, "reader", 200, ""),
        ("GET", "/api/obligations", "reader", 200, ""),
        ("GET", missing + "/log", "reader", 404, ""),
        ("POST", missing + "/claim", "writer", 404, ""),
        ("POST", missing + "/mark", "writer", 404, {"result": "claimed"}),
        ("POST", missing + "/check", "owner", 404, ""),
        ("PUT", missing + "/auto", "owner", 404, {"enabled": False}),
        ("POST", missing + "/resume", "owner", 404, ""),
        ("POST", action, "writer", 404, {"action": "done"}),
    ]:
        yield from roles(group, method, path, minimum, status, body)

    for path, method, bodies in [
        (missing + "/mark", "POST", ["", {}, [], {"result": 3}, {"result": None}]),
        (missing + "/auto", "PUT", ["", {}, {"enabled": 1}, {"enabled": "false"}, {"enabled": None}]),
        (
            action,
            "POST",
            [
                "",
                {},
                {"action": False},
                {"action": "snooze", "days": 1.5},
                {"action": "snooze", "days": "bad", "occurrence": 123},
            ],
        ),
    ]:
        for body in bodies:
            yield Case(group, method, path, 422, body=body)
    yield Case(group, "POST", missing + "/mark", 400, body={"result": "unknown"})
    yield Case(group, "POST", action, 400, body={"action": "unknown"})
    yield Case(group, "POST", missing + "/mark", 422, body="{", incomplete=True)
    yield Case(group, "GET", missing + "/log?limit=bad", 422, None, incomplete=True)
    for value in ("bad", "", "1.5"):
        yield Case(group, "GET", missing + "/log?limit=" + value, 422)

    reward = {
        "slug": "sample",
        "name": "Sample",
        "daily_reward": {
            "exists": True,
            "what": "Daily reward",
            "how": "Open the panel",
            "window": "day",
            "claim": "dashboard",
            "url": "https://fixture.invalid/",
            "auto_claim": {"verdict": "forbidden"},
        },
    }
    fixture = {"services": [reward], "in_use": ["sample"]}
    for query in ("", "?limit=0", "?limit=-5", "?limit=bad&limit=2", "?limit=2.0"):
        yield Case(group, "GET", base + "/sample/log" + query, fixture=fixture)
    for method, path, status, body in [
        ("GET", base, 200, ""),
        ("POST", base + "/sample/claim", 200, ""),
        ("POST", base + "/sample/mark", 200, {"result": "skipped"}),
        ("POST", base + "/sample/mark", 200, {"result": "claimed"}),
        ("POST", base + "/sample/check", 409, ""),
        ("PUT", base + "/sample/auto", 409, {"enabled": True}),
        ("PUT", base + "/sample/auto", 200, {"enabled": False}),
        ("POST", base + "/sample/resume", 409, ""),
        ("POST", "/api/obligations/sample/cash-out", 200, {"action": "mute"}),
        ("POST", "/api/obligations/sample/cash-out", 200, {"action": "unmute"}),
        ("POST", "/api/obligations/sample/cash-out", 404, {"action": "done"}),
    ]:
        yield Case(group, method, path, status, body=body, fixture=fixture)


# Every slug in the pinned 3.x catalog, including retired entries. The 3.x server
# does not know services that were added later, so do not add them here.
SLUGS = [
    "2miners-etc",
    "antgain",
    "anyone-protocol",
    "bitping",
    "blockcast",
    "blockmesh",
    "bytebenefit",
    "bytelixir",
    "clore-ai",
    "dawn",
    "deeper-network",
    "earnapp",
    "earncc",
    "earnfm",
    "ebesucher",
    "flux",
    "gaganode",
    "golem",
    "gradient",
    "grass",
    "helium",
    "herominers-kas",
    "honeygain",
    "idlepay",
    "ionet",
    "iproyal",
    "koii",
    "kryptex-conflux",
    "kryptex-ergo",
    "kryptex-etc",
    "kryptex-nexa",
    "kryptex-pearl",
    "kryptex-quai",
    "kryptex-quantus",
    "kryptex-ravencoin",
    "kryptex-tari-cuckaroo29",
    "kryptex-tari-randomx",
    "kryptex-xelis",
    "kryptex-xmr",
    "mysterium",
    "network3",
    "nodepay",
    "noderr",
    "nodle",
    "nosana",
    "ocean",
    "onocoy",
    "packetshare",
    "packetstream",
    "passiveapp",
    "peer2profit",
    "presearch",
    "proxybase",
    "proxybase-xyz",
    "proxylite",
    "proxyrack",
    "repocket",
    "salad",
    "sentinel-dvpn",
    "sia-hostd",
    "speedshare",
    "spide",
    "srbminer-multi",
    "storj",
    "supportxmr",
    "swarm-bee",
    "teneo",
    "theta-edge",
    "titan",
    "traffmonetizer",
    "trees-app",
    "unmineable",
    "uprock",
    "urnetwork",
    "vast-ai",
    "wipter",
    "wizardgain",
    "xmrig",
]


def deployment():
    group = "deployment"
    yield from roles(group, "GET", "/api/disclosure/coverage", "viewer")
    for endpoint in ("preflight", "disclosure", "deploy-risk"):
        yield from roles(group, "GET", f"/api/services/missing/{endpoint}", "viewer", 404)
        for slug in SLUGS:
            yield Case(group, "GET", f"/api/services/{slug}/{endpoint}")
    yield Case(group, "GET", "/api/services/bitping/preflight?worker_id=77&instances=3", 404)
    yield Case(group, "GET", "/api/services/bitping/preflight?worker_id=bad&worker_id=77", 404)
    yield Case(group, "GET", "/api/services/bitping/preflight?instances=bad", 422, incomplete=True)
    ignore = "/api/services/bitping/drift/ignore"
    yield from roles(group, "POST", ignore + "?worker_id=7", "owner")
    yield Case(group, "POST", "/api/services/missing/drift/ignore?worker_id=7", 404)
    yield Case(group, "POST", ignore, 422, incomplete=True)
    yield Case(group, "POST", ignore + "?worker_id=no", 422, incomplete=True)
    deploy = "/api/deploy/missing"
    names = "/api/deploy/bitping/device-names"
    yield from roles(group, "POST", deploy, "owner", 404, {})
    yield from roles(group, "POST", names, "owner", 503, {})
    yield from roles(group, "POST", names + "/copies", "owner", 503)
    yield Case(group, "POST", names + "?worker_id=7", body={})
    yield Case(group, "POST", names + "/copies?worker_id=7", 409)
    yield Case(group, "POST", deploy + "/device-names?worker_id=7", 404, body={})
    for slug, status in [("bitping", 503), ("gradient", 409), ("blockmesh", 410), ("earncc", 410)]:
        yield Case(group, "POST", "/api/deploy/" + slug, status, body={})
    for body in [
        "",
        "{}",
        {"replace_existing": 1},
        {"env": {"SAMPLE": False}},
        {"instances": "bad"},
        {"route_acknowledged": [3]},
        {"expected_containers": []},
    ]:
        path = deploy + "?worker_id=no" if body == "{}" else deploy
        yield Case(group, "POST", path, 422, body=body, incomplete=True)


def collection():
    yield from roles("collection", "POST", "/api/collect", "writer")
    yield Case("collection", "POST", "/api/collect", body="{")
    yield Case("collection", "POST", "/api/collect?ignored=1", role="writer", body={"ignored": True})


def assets():
    for path in ("/docs", "/openapi.json"):
        yield Case("assets", "GET", path, 404, None)
    for path in (
        "/static/favicon.svg",
        "/static/js/i18n.js",
        "/static/js/app.js",
        "/static/css/style.css",
        "/i18n/en.js",
        "/i18n/es.js",
        "/i18n/ar.js",
        "/i18n/fr.js",
    ):
        yield Case("assets", "GET", path, role=None)
        yield Case("assets", "HEAD", path, role=None)
    for path in ("/static/missing.css", "/i18n/none.js", "/i18n/unknown.txt"):
        for method in ("GET", "HEAD"):
            yield Case("assets", method, path, 404, None)
    for span in ("bytes=0-15", "bytes=2-8", "bytes=-8"):
        yield Case("assets", "GET", "/static/favicon.svg", 206, None, byte_range=span)
    yield Case("assets", "GET", "/i18n/en.js?v=dev", role="viewer")


GROUPS = {
    "service-control": service_control,
    "worker-directory": worker_directory,
    "import": imports,
    "claims": claims,
    "deployment": deployment,
    "collection": collection,
    "assets": assets,
}


def import_observation(body):
    # The import router takes already-observed settings. These are the only
    # file formats used here, with literal marker fields and no account data.
    if not isinstance(body, dict) or not isinstance(body.get("files"), list):
        return {}
    files = {}
    for item in body["files"]:
        text = item.get("content") if isinstance(item, dict) else None
        if not text or len(text) > 256:
            continue
        if text.startswith("{"):
            try:
                files[text] = json.loads(text)
            except ValueError:
                continue
        else:
            files[text] = {"env": dict(line.split("=", 1) for line in text.splitlines() if "=" in line)}
    return {"import_files": files}


def successful_controls():
    # "url" is just a presence marker except in the directory's URI parser.
    # These workers have no transport. Their only state is this request's snapshot.
    worker = {
        "id": 7,
        "name": "Sample",
        "status": "online",
        "url": "synthetic",
        "system_info": "{}",
        "containers": "[]",
    }
    first = {"instance": 1, "name": "sample-one", "logs": [{"text": "ready\n"}]}
    second = {"instance": 2, "name": "sample-two", "logs": [{"text": "old\n"}, {"text": "tail\n"}]}
    # One line beyond each limit makes off-by-one errors visible in the body.
    default_tail = {**first, "logs": [{"text": "omit\n" + "line\n" * 50}]}
    capped_tail = {**second, "logs": [{"text": "omit\n" + "line\n" * 1000}]}

    def lifecycle(*copies, directory=False):
        row = {
            **worker,
            "lifecycle": {"sample": {"copies": copies}},
            "containers": json.dumps([{"slug": "sample", "instance": c["instance"]} for c in copies]),
        }
        if directory:
            row["url"] = "https://fixture.invalid"
        return {"workers": [row]}

    for method, path, role, copies in [
        ("POST", "/api/stop/sample", "writer", [first]),
        ("POST", "/api/restart/sample?worker_id=7", "owner", [first]),
        ("POST", "/api/services/sample/start?instance=2", "writer", [second]),
        ("POST", "/api/services/sample/stop?worker_id=7&instance=2", "writer", [second]),
        ("POST", "/api/services/sample/restart?instance=2", "owner", [second]),
        ("GET", "/api/services/sample/logs", "writer", [default_tail]),
        ("GET", "/api/services/sample/logs?worker_id=7&instance=2&lines=1", "writer", [first, second]),
        ("GET", "/api/services/sample/logs?instance=2&lines=2000", "owner", [first, capped_tail]),
        ("DELETE", "/api/remove/sample", "writer", [first]),
        ("DELETE", "/api/services/sample?worker_id=7&delete_volumes=false", "owner", [first, second]),
    ]:
        yield Case("service-control", method, path, role=role, fixture=lifecycle(*copies))

    # Compare actual worker responses rather than validation receipts.
    for command in ("start", "stop", "restart", "remove"):
        yield Case(
            "worker-directory",
            "POST",
            "/api/workers/7/command",
            role="writer",
            body={"command": command, "slug": "sample"},
            fixture=lifecycle(first, directory=True),
            incomplete=True,
        )

    reward = {
        "slug": "sample",
        "name": "Sample",
        "daily_reward": {
            "exists": True,
            "what": "Daily reward",
            "window": "day",
            "claim": "dashboard",
            "auto_claim": {"verdict": "allowed"},
        },
    }
    paused = {"auto_enabled": 1, "account": 1, "paused": "captcha", "failures": 2, "posts": 1}
    cached = {
        "status_at": "2024-03-01T11:59:30+00:00",
        "status_account": 1,
        "status_due": 1,
        "status_amount": 2.5,
        "status_currency": "PTS",
    }
    for action, state, outcome in [
        ("check", {}, {"result": "due", "amount": 3.5, "currency": "PTS"}),
        ("check", {}, {"result": "not_due"}),
        ("check", cached, None),
        ("resume", paused, None),
        ("resume", {**paused, "hold_until": "2024-03-01T13:00:00+00:00"}, None),
    ]:
        observation = {"adapter": True, "account": 1, "status": outcome}
        yield Case(
            "claims",
            "POST",
            f"/api/claims/sample/{action}",
            fixture={
                "now": "2024-03-01T12:00:00+00:00",
                "services": [reward],
                "in_use": ["sample"],
                "observations": {"sample": observation},
                "seed": {"claim_state": {"sample": state}},
            },
        )

    draft = {"slug": "mysterium", "source": "money4band", "imported_at": "2024-03-01 12:00:00", "keys": []}
    preview = {"files": [{"name": "example", "content": '{"apps":{"mystnode":{"enabled":true}}}'}]}
    yield Case(
        "import",
        "POST",
        "/api/import/preview",
        body=preview,
        fixture={**import_observation(preview), "import_drafts": [draft]},
    )
    for query in ("", "?worker_id=7"):
        # The explicit selection would be ambiguous if the handler ignored it.
        others = [{**worker, "id": 8, "name": "Other", "can_command": True}] if query else []
        yield Case(
            "import",
            "POST",
            "/api/import/drafts/mysterium/deploy" + query,
            body={} if query else "",
            fixture={
                "import_drafts": [draft],
                "workers": [*others, {**worker, "can_command": True, "system_info": '{"features":["fence_gated"]}'}],
                "deploy_observations": [{"slug": "mysterium", "worker_id": 7, "container_id": "draft-copy"}],
            },
        )
        observed = {"anyone-protocol": {"container_id": "direct-copy"}}
        yield Case(
            "deployment",
            "POST",
            "/api/deploy/anyone-protocol" + query,
            body={"instances": 1} if query else {},
            fixture={"workers": [*others, {**worker, "observations": observed}]},
        )

    record = {"slug": "bitping", "worker_id": 7, "spec": {"instances": 1, "route": {"proxy_id": 1}}}
    copy = {"slug": "bitping", "worker_id": 7, "rename_pending": True}
    for copies in (
        [],
        [
            {**copy, "proxy_id": 1},
            {**copy, "proxy_id": 2, "stopped_by_cap": True},
            {**copy, "proxy_id": 3},
            {**copy, "proxy_id": 4, "rename_pending": False},
        ],
    ):
        yield Case(
            "deployment",
            "POST",
            "/api/deploy/bitping/device-names/copies?worker_id=7",
            fixture={"workers": [worker], "deployments": [record], "proxied_copies": copies},
        )


def select(suite, group):
    cases = []
    for name, make in GROUPS.items():
        if group and name != group:
            continue
        for case in make():
            if suite != "all" and (suite == "incomplete") != case.incomplete:
                continue
            if name == "claims":
                case = replace(case, fixture={"now": "2024-03-01T12:00:00+00:00", **case.fixture})
            if name == "import" and case.path in ("/api/import/preview", "/api/import/apply"):
                case = replace(case, fixture=import_observation(case.body))
            cases.append(case)
    # Append after the entire historical selection, including assets. Keep
    # every existing index stable for all three suites and group filters.
    for case in successful_controls():
        if group and case.group != group:
            continue
        if suite == "all" or (suite == "incomplete") == case.incomplete:
            cases.append(case)
    return cases

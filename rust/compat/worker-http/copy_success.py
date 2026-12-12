"""Replay existing proxied copies with in-memory Docker observations and marker records.

Both start routes use an empty body and an already running synthetic tunnel. Its
readiness observation is fixed data. No proxy settings, commands, host services,
or persistent records are used. The worker still chooses the target, checks holds,
deployment records and readiness, filters log chunks, and decides what to remove.
"""

import json
from types import SimpleNamespace
from unittest.mock import patch

PROXY = "/api/proxied/{slug}/{proxy_id}"
NOW = 100_000
PEER = {"slug": "peer", "proxy_id": 7, "container_id": "copy-b"}


def fixture(*, peer=False, **state):
    copies = [{"slug": "demo", "proxy_id": 7, "container_id": "copy-a", **state}]
    if peer:
        copies.append(PEER)
    facts = {"exit_ip": "192.0.2.7", "country": "FI"}
    return {"_scenario": "copy_success", "proxied": {"copies": copies, "observations": {"demo/7": facts}}}


def cases(add):
    logs = f"GET {PROXY}/logs"
    records = [
        {"age_hours": 25, "text": "event expired\n"},
        {"age_hours": 24, "text": "event boundary\n"},
        {"age_hours": 1.5, "text": "event café\n"},
        {"age_hours": 1, "text": "unrelated\n"},
        {"age_hours": 0.5, "text": "event recent\n"},
        {"text": "event final"},
    ]
    for query in (
        "",
        "?lines=0",
        "?lines=2&match=%5B&since_hours=0",
        "?lines=2&since_hours=1",
        "?match=event&since_hours=48",
        "?match=%5Eevent&since_hours=1.5",
        "?match=event&since_hours=2&lines=2",
        "?match=absent&since_hours=3",
    ):
        add(logs, query=query, fixture=fixture(logs=records))
    add(logs, fixture=fixture())
    add(logs, query="?lines=1001", fixture=fixture(logs=[{"text": f"{i}\n"} for i in range(1001)]))
    add(f"GET {PROXY}/deploy", fixture=fixture(status="exited"))

    stop = f"POST {PROXY}/stop"
    add(stop, fixture=fixture())
    add(stop, fixture=fixture(status="exited"))
    add(stop, fixture=fixture(status="exited", held=True))
    add(stop, fixture=fixture(status="restarting", held=True))
    add(stop, fixture=fixture(status="exited", tunnel_missing=True))

    for action in ("start", "start-checked"):
        start = f"POST {PROXY}/{action}"
        add(start, fixture=fixture(status="exited", held=True))
        add(start, 409, fixture=fixture(status="exited", tunnel_missing=True))
    add(f"POST {PROXY}/start", 409, fixture=fixture(unfinished=True))
    add(f"POST {PROXY}/start-checked", 409, fixture=fixture(recovery_conflict=True))

    restart = f"POST {PROXY}/restart"
    report = {"report_stopped": True}
    add(restart, fixture=fixture())
    add(restart, 409, fixture=fixture(held=True))
    add(restart, 409, fixture=fixture(status="exited"))
    for state in ("created", "exited", "restarting"):
        add(restart, 409, body=report, fixture=fixture(status=state))
    add(restart, 409, body=report, fixture=fixture(held=True))
    add(restart, 409, body=report, fixture=fixture(held=True, unfinished=True))
    add(restart, 503, fixture=fixture(tunnel_missing=True))
    add(restart, 503, fixture=fixture(not_ready=True))

    add(f"DELETE {PROXY}", fixture=fixture())
    add(f"DELETE {PROXY}", fixture=fixture(peer=True))
    add(f"DELETE {PROXY}", fixture=fixture(tunnel_missing=True))


class Container:
    """Only the SDK operations used by these fixtures, scoped to one request."""

    def __init__(self, name, cid, labels, status="running"):
        self.name = name
        self.id = cid
        self.labels = labels
        self.status = status
        self.attrs = {"State": {"StartedAt": "2026-01-01T00:00:00Z"}}
        self.records = []
        self.ready = None

    def logs(self, *, timestamps, tail=None, since=None, stream=False, follow=False):
        if not timestamps or follow:
            raise AssertionError("Expected a bounded timestamped read")
        if not stream:
            return "".join(row["text"] for row in self.records[-tail:]).encode()
        data = "".join(row["text"] for row in self.records if NOW - row.get("age_hours", 0) * 3600 >= since)
        # Exercise the worker's handling of split records and an incomplete final line.
        raw = data.encode()
        return (raw[i : i + 7] for i in range(0, len(raw), 7))

    def exec_run(self, request, *, demux):
        if request != ["cat", "/run/ready"] or demux:
            raise AssertionError("Only a synthetic readiness read is supported")
        return (0, self.ready) if self.ready else (1, b"")

    def reload(self):
        pass

    def start(self):
        self.status = "running"

    def restart(self, *, timeout):
        self.status = "running"

    def stop(self, *, timeout):
        self.status = "exited"

    def remove(self, *, force, v):
        self.status = "removed"


class Inventory:
    def __init__(self, containers):
        self.containers = containers

    def get(self, name):
        from docker.errors import NotFound

        for container in self.containers:
            if container.status != "removed" and name in (container.name, container.id):
                return container
        raise NotFound(name)

    def list(self, *, all, filters):
        # All rows belong to the same managed proxy group, including stopped peers.
        return [c for c in self.containers if c.status != "removed"]


def configure(stack, worker, probe):
    proxy = worker.proxy_tunnel
    data = probe["fixture"]["proxied"]
    selected = data["copies"][0]
    labels = {proxy.LABEL_MANAGED: "true", proxy.LABEL_PROXY: str(selected["proxy_id"])}
    tunnel = Container(
        proxy.shared_tunnel_name(selected["proxy_id"]),
        "shared-id",
        {**labels, proxy.LABEL_SERVICE: proxy.SHARED_SLUG, proxy.LABEL_ROLE: proxy.ROLE_TUNNEL},
    )
    if not selected.get("not_ready"):
        facts = data["observations"]["demo/7"]
        tunnel.ready = json.dumps({"ip": facts["exit_ip"], "country": facts["country"]}).encode()
    containers = [] if selected.get("tunnel_missing") else [tunnel]
    markers = {}
    for row in data["copies"]:
        name = proxy.earner_name(row["slug"], row["proxy_id"])
        copy = Container(
            name, row["container_id"], {**labels, proxy.LABEL_SERVICE: row["slug"]}, row.get("status", "running")
        )
        copy.attrs["HostConfig"] = {"NetworkMode": f"container:{tunnel.id}"}
        copy.records = row.get("logs", [])
        containers.append(copy)
        if row.get("held"):
            markers.setdefault(proxy.HELD_MARKER, set()).add(name)
        if row.get("unfinished") or row.get("recovery_conflict"):
            markers.setdefault(proxy.FAILED_MARKER, set()).add(copy.id)
        if row.get("unfinished"):
            markers.setdefault(proxy.CREATED_MARKER, set()).add(f"{name}@none@{copy.id}")

    client = SimpleNamespace(containers=Inventory(containers))
    stack.enter_context(patch.object(worker.orchestrator, "_get_client", return_value=client))
    stack.enter_context(patch.object(worker.orchestrator, "time", SimpleNamespace(time=lambda: NOW)))
    stack.enter_context(patch.object(proxy, "_read_names", lambda path: set(markers.get(path, ()))))
    stack.enter_context(patch.object(proxy, "_write_names", markers.__setitem__))
    stack.enter_context(patch.object(proxy, "_flush_unchanged", return_value=None))

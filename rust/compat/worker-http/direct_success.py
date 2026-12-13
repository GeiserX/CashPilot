"""Direct lifecycle successes over a fresh, inert inventory per request.

The worker still selects copies, checks routes and restore state, compares image
references, filters log streams and assembles removal reports. Docker calls
only observe synthetic records or discard them from this request's inventory.
No real pulls, volumes, identities, approvals or fence changes are exercised.
"""

from types import SimpleNamespace
from unittest.mock import patch

DIRECT = "/api/containers/{slug}"
NOW = 100_000


def cases(add):
    def fixture(*copies, **observations):
        return {"_scenario": "direct_success", "lifecycle": {"copies": copies, **observations}}

    primary = {"instance": 1}
    extra = {"instance": 2}
    renamed = {"instance": 10, "name": "renamed-demo"}
    for action in ("start", "stop", "restart"):
        operation = f"POST {DIRECT}/{action}"
        add(operation, fixture=fixture(primary))
        # Only the requested copy exists, and it must be found by label.
        add(operation, query="?instance=10", fixture=fixture(renamed))

    check = f"POST {DIRECT}/image-check"
    add(check, fixture=fixture({"image_ref": "demo@sha256:pinned"}))
    add(check, fixture=fixture({"image_ref": "sha256:local"}))
    add(check, fixture=fixture({"image_ref": "demo:a"}, {**extra, "image_ref": "demo:b"}))
    add(
        check,
        fixture=fixture(
            {
                "image_ref": "demo:stable",
                "image_id": "old",
                "repo_digests": ["other@sha256:skip", "docker.io/library/demo@sha256:old"],
                "container_id": "first",
                "status": "running",
            },
            {
                "instance": 2,
                "image_ref": "demo:stable",
                "image_id": "second-build",
                "repo_digests": ["other@sha256:skip"],
                "container_id": "second",
                "status": "running",
                "set_aside": True,
            },
            {"instance": 3, "image_ref": "demo:obsolete", "status": "exited", "set_aside": True},
            latest_id="new",
            latest_digests=["index.docker.io/library/demo@sha256:new"],
        ),
    )

    logs = f"GET {DIRECT}/logs"
    chunks = [
        {"age_hours": 25, "text": "ready yesterday\n"},
        {"age_hours": 3, "text": "ready earlier\n"},
        {"age_hours": 1, "text": "starting\nrea"},
        {"age_hours": 1, "text": "dy café\nwaiting\nready now"},
    ]
    records = fixture({"logs": [{"text": "one\ntwo\nthree\n"}]}, {**extra, "logs": chunks})
    add(logs, query="?lines=2", fixture=records)
    add(logs, query="?instance=2&since_hours=0&match=%5B&lines=1", fixture=records)
    add(logs, query="?instance=2&since_hours=1.5&match=ready", fixture=records)
    add(logs, query="?instance=2&since_hours=48&match=ready", fixture=records)
    add(logs, query="?instance=2&since_hours=6&match=ready&lines=1", fixture=records)

    remove = f"DELETE {DIRECT}"
    add(remove, fixture=fixture(primary))
    add(remove, fixture=fixture(primary, extra, renamed))
    add(remove, fixture=fixture(extra, renamed))  # Retry after primary removal.
    instance = f"DELETE {DIRECT}/instances/{{instance}}"
    add(instance, instance=2, fixture=fixture(primary, extra))
    add(instance, instance=10, fixture=fixture(primary, renamed))


class Inventory:
    def __init__(self, orchestrator, copies):
        self.items = {}
        for copy in copies:
            number = copy.get("instance", 1)
            name = copy.get("name", "cashpilot-demo" if number == 1 else f"cashpilot-demo-{number}")
            if copy.get("set_aside"):
                name += orchestrator.REPLACED_SUFFIX
            self.items[name] = SimpleNamespace(
                name=name,
                id=copy.get("container_id", name),
                labels={
                    orchestrator.LABEL_SERVICE: "demo",
                    orchestrator.LABEL_MANAGED: "true",
                    orchestrator.LABEL_INSTANCE: str(number),
                },
                attrs={"Config": {"Image": copy.get("image_ref", "")}, "Image": copy.get("image_id", ""), "Mounts": []},
                status=copy.get("status", ""),
                start=lambda: None,
                stop=lambda *, timeout: None,
                restart=lambda *, timeout: None,
                remove=lambda *, force=False, name=name: self.items.pop(name),
                logs=log_reader(copy.get("logs", [])),
            )

    def get(self, name):
        from docker.errors import NotFound

        if name not in self.items:
            raise NotFound(name)
        return self.items[name]

    def list(self, *, filters, **kwargs):
        # Proxy cleanup requests a further label, absent from every direct copy.
        def matches(container, selector):
            key, _, value = selector.partition("=")
            return key in container.labels and (not value or container.labels[key] == value)

        return [c for c in self.items.values() if all(matches(c, label) for label in filters["label"])]


def log_reader(chunks):
    def logs(*, timestamps, stream=False, follow=False, since=None, tail=None):
        if stream:
            return (c["text"].encode() for c in chunks if NOW - c.get("age_hours", 0) * 3600 >= since)
        lines = "".join(c["text"] for c in chunks).splitlines(keepends=True)
        return "".join(lines[-tail:]).encode() if tail else b""

    return logs


def configure(stack, worker, probe):
    orchestrator = worker.orchestrator
    observations = probe["fixture"]["lifecycle"]
    copies = observations["copies"]
    images = {}
    for copy in copies:
        if "image_id" in copy:
            image_id = copy["image_id"]
            images[image_id] = SimpleNamespace(id=image_id, attrs={"RepoDigests": copy["repo_digests"]})
            images[copy["image_ref"]] = SimpleNamespace(
                id=observations["latest_id"], attrs={"RepoDigests": observations["latest_digests"]}
            )
    client = SimpleNamespace(
        containers=Inventory(orchestrator, copies),
        images=SimpleNamespace(get=images.__getitem__),
        api=SimpleNamespace(pull=lambda repository, **kwargs: ()),
    )
    stack.enter_context(patch.object(orchestrator, "_get_client", return_value=client))
    stack.enter_context(patch.object(orchestrator, "_restore_marks_on_disk", return_value={}))
    stack.enter_context(patch.object(worker.route_gate, "routed", return_value={}))
    stack.enter_context(patch.object(orchestrator, "identity_digest_key", None))
    stack.enter_context(patch.object(worker.proxy_tunnel, "_read_names", return_value=set()))
    stack.enter_context(patch.object(worker.lan_fence, "refresh_outside", return_value=None))
    if probe["method"] == "GET":
        stack.enter_context(patch.object(orchestrator, "time", SimpleNamespace(time=lambda: NOW)))

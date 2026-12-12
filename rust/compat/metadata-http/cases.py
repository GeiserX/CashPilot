"""The complete matrix is independent of the status and body returned by either side."""

import json
from dataclasses import dataclass
from pathlib import Path

INPUTS = json.loads(Path(__file__).with_name("inputs.json").read_text())


@dataclass(frozen=True)
class Step:
    name: str
    role: str | None
    status: int
    method: str
    path: str
    body: dict | None = None


@dataclass(frozen=True)
class Scenario:
    group: str
    seed: str
    steps: list[Step]

    @property
    def fixture(self):
        return INPUTS[self.group]["fixtures"][self.seed]

    def request(self):
        return dict(group=self.group, fixture=self.seed, steps=[dict(request=s.name, role=s.role) for s in self.steps])


def scenario(group, seed, *steps):
    forms = INPUTS[group]["requests"]
    return Scenario(group, seed, [Step(name, role, status, *forms[name]) for name, status, role in steps])


def owner(name, status=200):
    return name, status, "owner"


def denied(*names, owner_only=True):
    roles = (None, "fleet", "reader", "viewer", "writer") if owner_only else (None, "fleet", "reader")
    for name in names:
        for role in roles:
            yield name, 401 if role is None else 403, role


def proxy_inventory():
    group = "proxy-directory"
    read = owner("read")
    operations = ("needs", "add-copy", "reset", "stop", "retire")
    yield scenario(group, "empty", *(owner(name, 404) for name in operations))
    yield scenario(
        group,
        "capped",
        *denied(*operations),
        read,
        owner("start", 409),
        owner("add-copy", 409),
        owner("reset"),
        read,
        owner("reset"),
        owner("stop"),
        owner("start"),
        owner("invalid-command", 400),
        owner("retire"),
        read,
        owner("remove-used"),
        read,
    )
    yield scenario(group, "capped", owner("stop"), read, owner("reset"), read)
    yield scenario(group, "orphan", owner("retire"), read, owner("remove-used"), read)
    yield scenario(
        group,
        "inventory",
        owner("needs"),
        owner("recorded-needs"),
        owner("fallback-needs"),
        owner("refused-needs"),
        owner("unknown-needs", 404),
        owner("unknown-copy", 404),
        owner("unavailable-copy", 409),
        owner("refused-copy", 400),
        owner("missing-ack", 400),
        owner("add-copy"),
        read,
        owner("remove-used", 409),
        read,
    )
    yield scenario(
        group,
        "edits",
        ("create-row", 403, "writer"),
        owner("create-row"),
        read,
        ("edit-row", 403, "viewer"),
        owner("blank-name", 400),
        read,
        owner("edit-row"),
        read,
    )


def supporter_saves():
    group = "supporter"
    read, save = owner("read"), owner("save")
    yield scenario(group, "empty", owner("save", 400), read)
    yield scenario(group, "save-named", read, *denied("save"), read, save, read,
                   owner("invalid", 400), read, owner("remove"), read)
    yield scenario(group, "replace-unnamed", read, save, read, save, read)
    yield scenario(group, "replace-stale", read, save, read)
    yield scenario(group, "refused", read, owner("save", 400), read)


def ready():
    read = owner("read")
    group = "proxy-directory"
    yield scenario(
        group,
        "empty",
        read,
        *denied("read", "missing-name", "missing-text", "edit-missing", "remove"),
        owner("missing-name", 400),
        owner("bad-kind", 400),
        owner("missing-text", 400),
        owner("edit-missing", 404),
        owner("remove", 404),
        read,
    )
    yield scenario(
        group, "directory", read, owner("remove-used", 409), read, owner("remove"), owner("remove", 404), read
    )

    group = "compose"
    yield scenario(
        group,
        "empty",
        *denied("all", "single", "multi", owner_only=False),
        owner("all", 400),
        owner("empty-list", 400),
        owner("single", 404),
    )
    yield scenario(
        group,
        "catalog",
        owner("missing", 404),
        ("retired", 400, "writer"),
        ("bare", 400, "viewer"),
        owner("unknown-worker", 404),
        owner("bad-arch", 400),
        owner("bad-arch-multi", 400),
    )

    group = "score-history"
    yield scenario(
        group,
        "empty",
        read,
        *denied("read", owner_only=False),
        *denied("checks", "refresh"),
        owner("checks"),
        owner("unknown", 404),
    )
    for seed in ("disabled", "labels"):
        yield scenario(
            group,
            seed,
            read,
            ("read", 200, "viewer"),
            ("read", 200, "writer"),
            owner("refresh"),
            owner("unknown", 404),
            read,
        )

    group = "supporter"
    yield scenario(group, "empty", read, owner("invalid", 400), owner("blank", 400), owner("remove"), read)
    yield scenario(
        group,
        "named",
        read,
        *denied("read", "invalid", "remove"),
        read,
        owner("invalid", 400),
        read,
        owner("remove"),
        read,
        owner("remove"),
    )
    for seed in ("unnamed", "stale"):
        yield scenario(group, seed, read, owner("remove"), read)

    group = "identity-metadata"
    yield scenario(
        group,
        "empty",
        read,
        *denied("read", "reuse", "incomplete", "remove"),
        owner("incomplete", 400),
        owner("missing-field", 404),
        owner("remove", 404),
    )
    yield scenario(
        group,
        "ledger",
        owner("reuse"),
        owner("missing-field", 404),
        owner("remove-active", 409),
        owner("remove"),
        owner("remove", 404),
        owner("reuse"),
    )

    group = "enrollment"
    yield scenario(
        group,
        "empty",
        owner("status"),
        read,
        *denied("status", "read", "live", "revoke", "bad-name"),
        owner("bad-name", 503),
        owner("live", 404),
        owner("revoke", 404),
        read,
    )
    yield scenario(group, "configured", owner("status"))
    yield scenario(
        group,
        "history",
        owner("status"),
        read,
        owner("expired"),
        owner("used"),
        owner("live"),
        owner("revoke-used", 409),
        owner("revoke"),
        owner("live"),
        owner("revoke", 409),
        read,
    )
    yield from proxy_inventory()
    yield from supporter_saves()


def incomplete():
    # These are still strict comparisons and count toward the inventory denominator.
    yield scenario(
        "compose",
        "catalog",
        owner("single"),
        ("arm", 200, "viewer"),
        ("multi", 200, "writer"),
        owner("all"),
        owner("missing-list", 422),
        owner("bad-worker", 422),
    )
    yield scenario("identity-metadata", "ledger", owner("read"))
    yield scenario("score-history", "labels", owner("invalid", 422))
    yield scenario("enrollment", "configured", owner("bad-name", 400), owner("bad-mode", 400))


def select(group, suite):
    return [
        s
        for name, cases in (("ready", ready), ("incomplete", incomplete))
        if suite in (name, "all")
        for s in cases()
        if not group or group == s.group
    ]

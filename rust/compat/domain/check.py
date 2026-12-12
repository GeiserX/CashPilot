#!/usr/bin/env python3
"""Compare notification decisions and scheduler registrations with a pinned server."""

import argparse
import ast
import json
import runpy
import subprocess
import sys
from datetime import datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch


def assignment(tree, name):
    (value,) = [n.value for n in tree.body if isinstance(n, ast.Assign) and ast.unparse(n.targets[0]) == name]
    return value


def schedule(app):
    main = ast.parse((app / "main.py").read_text(encoding="utf-8"))
    updates = ast.parse((app / "update_check.py").read_text(encoding="utf-8"))
    # Read only the literal fallback. Never consult the runner's environment.
    collect = assignment(main, "COLLECT_INTERVAL_MIN")
    tick = assignment(updates, "SCHEDULER_TICK_SECONDS")
    if not (isinstance(tick, ast.BinOp) and isinstance(tick.op, ast.Mult)):
        raise ValueError(f"unknown update cadence: {ast.unparse(tick)}")
    constants = {
        "COLLECT_INTERVAL_MIN": int(ast.literal_eval(collect.args[0].args[1])),
        "update_check.SCHEDULER_TICK_SECONDS": ast.literal_eval(tick.left) * ast.literal_eval(tick.right),
    }

    def seconds(fields):
        values = {}
        for unit, node in fields.items():
            expr = ast.unparse(node)
            values[unit] = constants[expr] if expr in constants else ast.literal_eval(node)
        return int(timedelta(**values).total_seconds())

    calls = [
        n
        for n in ast.walk(main)
        if isinstance(n, ast.Call)
        and isinstance(n.func, ast.Attribute)
        and n.func.attr == "add_job"
        and ast.unparse(n.func.value) == "scheduler"
    ]
    if not calls:
        raise ValueError("no scheduler.add_job registrations found")
    jobs = []
    for call in sorted(calls, key=lambda n: n.lineno):
        if len(call.args) != 2 or ast.literal_eval(call.args[1]) != "interval":
            raise ValueError(f"unsupported registration at main.py:{call.lineno}")
        args = {kw.arg: kw.value for kw in call.keywords}
        job = ast.literal_eval(args.pop("id"))
        grace = ast.literal_eval(args.pop("misfire_grace_time"))
        coalesce = ast.literal_eval(args.pop("coalesce"))
        instances = ast.literal_eval(args.pop("max_instances"))
        start = args.pop("start_date", None)
        interval = first = seconds(args)
        if start is not None:
            if not (
                isinstance(start, ast.BinOp)
                and isinstance(start.op, ast.Add)
                and ast.unparse(start.left) == "datetime.now(UTC)"
                and isinstance(start.right, ast.Call)
                and ast.unparse(start.right.func) == "timedelta"
                and not start.right.args
            ):
                raise ValueError(f"{job}: unsupported start_date {ast.unparse(start)}")
            first = seconds({kw.arg: kw.value for kw in start.right.keywords})
        jobs.append(
            dict(
                id=job,
                interval_s=interval,
                first_s=first,
                grace_s=grace,
                coalesce=coalesce,
                single_instance=instances == 1,
            )
        )
    return jobs


def scenarios():
    yield "no-clock", {}, None
    yield "invalid-time", {"quiet": {"from": "24:00"}}, None
    yield "invalid-day", {"quiet": {"days": [True]}}, None
    yield "invalid-push", {"kinds": {"fleet": {"push": 1}}}, None
    muted = {"fleet": {"badge": False}, "collection": {"push": False}, "reminders": {"badge": False, "push": False}}
    for label, settings, times in [
        ("defaults", {}, ["20:59", "21:00", "08:59", "09:00"]),
        ("disabled", {"quiet": {"on": False}}, ["23:00"]),
        ("muted", {"kinds": muted}, ["12:00", "23:00"]),
        ("urgent", {"quiet": {"let_through": "urgent", "days": [6, 4, 6]}}, ["08:59", "09:00", "21:00"]),
        (
            "daytime",
            {"quiet": {"let_through": "none", "from": "12:15", "to": "13:05", "days": [0]}},
            ["12:14", "12:15", "13:04", "13:05"],
        ),
    ]:
        for time in times:
            # Monday morning tests the previous Sunday's overnight selection.
            yield f"{label}/{time}", settings, datetime.fromisoformat(f"2024-01-01T{time}")


def policy(prefs, raw, now, kinds):
    try:
        settings = prefs.normalize(raw)
    except ValueError as exc:
        return {"error": str(exc)}
    quiet = prefs.in_quiet_hours(now, settings) if now else None

    def decision(kind, urgent):
        if prefs.should_push(kind, now, urgent=urgent, settings=settings):
            return "send"
        return "defer" if quiet and kind in prefs.WAITS else "suppress"

    rows = {}
    for kind in kinds:
        group = prefs.group_of(kind)
        rows[kind] = {
            "group": group.id if group else None,
            "clock": prefs.needs_clock(kind, settings),
            "auto": decision(kind, kind in prefs.URGENT_KINDS),
            "normal": decision(kind, False),
            "urgent": decision(kind, True),
        }
    return {"settings": settings, "quiet": quiet, "badge_off": prefs.badge_off_kinds(settings), "kinds": rows}


def differences(expected, actual, path=""):
    if isinstance(expected, dict) and isinstance(actual, dict):
        for key in sorted(expected.keys() | actual.keys()):
            if key not in actual:
                yield f"{path}/{key} missing from Rust"
            elif key not in expected:
                yield f"{path}/{key} unexpected in Rust"
            else:
                yield from differences(expected[key], actual[key], f"{path}/{key}")
    elif isinstance(expected, list) and isinstance(actual, list):
        if len(expected) != len(actual):
            if path == "/jobs":
                expected = [job["id"] for job in expected]
                actual = [job.get("id") if isinstance(job, dict) else job for job in actual]
            yield f"{path} Python={expected} Rust={actual}"
            return
        for index, (left, right) in enumerate(zip(expected, actual, strict=True)):
            yield from differences(left, right, f"{path}/{left['id'] if path == '/jobs' else index}")
    elif type(expected) is not type(actual) or expected != actual:
        yield f"{path} Python={json.dumps(expected)} Rust={json.dumps(actual)}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    app = args.source / "app"
    # Labels are lazy and unused. Keep the rest of the server off sys.path.
    with patch.dict(sys.modules, {"app": SimpleNamespace(), "app.i18n": SimpleNamespace(t=str)}):
        prefs = SimpleNamespace(**runpy.run_path(str(app / "notify_prefs.py")))
    kinds = [kind for group in prefs.GROUPS for kind in group.kinds] + ["unknown"]
    cases, expected = {}, {"jobs": schedule(app), "policy": {}}
    for name, raw, now in scenarios():
        cases[name] = [raw, [now.weekday(), now.hour, now.minute] if now else None]
        expected["policy"][name] = policy(prefs, raw, now, kinds)
    result = subprocess.run(
        [args.candidate.resolve()],
        input=json.dumps([kinds, cases]),
        text=True,
        stdout=subprocess.PIPE,
        timeout=20,
        check=True,
        env={},
    )
    errors = list(differences(expected, json.loads(result.stdout)))
    if errors:
        sys.exit(f"{len(errors)} domain differences (first 20)\n" + "\n".join(errors[:20]))
    print(f"Matched {len(expected['jobs'])} jobs and {len(cases)} notification cases across {len(kinds)} kinds.")


if __name__ == "__main__":
    main()

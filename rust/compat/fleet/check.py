#!/usr/bin/env python3
"""Offline fleet contract. No imports of either application and no network client."""

import argparse
import json
import os
import re
import subprocess
import sys
from copy import deepcopy
from datetime import date
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = Path(__file__).resolve().parents[3]


def load(path):
    def invalid(value):
        raise ValueError(f"non-finite JSON number {value}")

    data = sys.stdin.read() if path == "-" else Path(path).read_text(encoding="utf8")
    return json.loads(data, parse_constant=invalid)


def check_sources(repo, revision, files):
    if not re.fullmatch("[0-9a-fA-F]{7,40}", revision):
        raise ValueError("expected a Git commit SHA")
    raw = subprocess.check_output(
        ["git", "-C", str(repo), "ls-tree", revision, "--", *files],
        env=dict(os.environ, GIT_NO_LAZY_FETCH="1"),
        text=True,
    )
    found = {line.split("\t")[1]: line.split()[2] for line in raw.splitlines()}
    for name, blob in files.items():
        if found.get(name) != blob:
            raise ValueError(f"{name} changed at {revision}, review its fixtures before repinning")


def heartbeat(trace):
    workers = {}
    for body in trace["requests"]:
        info = body.get("system_info", {})
        containers = body.get("containers", [])
        apps = body.get("apps", [])
        if (
            not isinstance(body.get("name"), str)
            or not isinstance(body.get("client_id", ""), str)
            or not isinstance(info, dict)
            or not isinstance(containers, list)
            or not isinstance(apps, list)
            or any(not isinstance(c, dict) for c in containers + apps)
        ):
            yield {"http": 422}
            continue
        cid = body.get("client_id") or body["name"]
        worker = workers.setdefault(cid, trace["first_worker_id"] + len(workers))
        response = {
            "status": "ok",
            "worker_id": worker,
            "features": ["desktop_commands"],
            "fleet_exits": [],
            "activity": {"enabled": False},
        }
        slugs = sorted({c["slug"] for c in containers + apps})
        if slugs:
            values = [
                {"slug": s, "usd": trace["measured_usd"].get(s), "shared_with_other_workers": s in trace["shared"]}
                for s in slugs
            ]
            known = [p["usd"] for p in values if p["usd"] is not None]
            response["earnings"] = {
                "currency": "USD",
                "window_days": 30,
                "platforms": values,
                "total_usd": sum(known) if known else None,
                "platforms_without_readings": [p["slug"] for p in values if p["usd"] is None],
            }
        ref = None if info.get("device_type") == "desktop" else trace["ui_version"]
        version = info.get("version", "")
        release = re.fullmatch(r"v?([0-9]+\.[0-9]+)(?:\.[0-9]+)*", version)
        skew = bool(ref and release and ".".join(ref.split(".")[:2]) != release[1])
        complete = info.get("containers_listed", bool(containers)) and info.get("proxied", []) is not None
        yield {
            "http": 200,
            "body": response,
            "client_id": cid,
            "complete": complete,
            "reference_version": ref,
            "version_skew": skew,
        }


def status(trace):
    for sample in trace["samples"]:
        values = {k: v for k, v in sample.items() if k not in ("inventory", "peer")}
        copies = sample["inventory"] or []
        values.update(container_count=len(copies), running_count=copies.count("running"))
        yield {"http": 200, "body": values}


def copy_events(trace):
    state, calls = "listed", 0
    for event in trace["events"]:
        result = {}
        if "initial" in event:
            if event["initial"] not in (503, 504):
                raise ValueError("expected a pending removal")
            calls, state = 1, "pending"
            result.update(http=202, status="removing")
        elif "heartbeat" in event:
            if event["heartbeat"] == trace["worker_id"] and state == "pending":
                state = "inflight"
                calls += 1
        else:
            if state != "inflight":
                raise ValueError("unsolicited callback")
            code = event["reply"]
            state = "pending" if code in (503, 504) else "gone" if code == 200 else "listed"
        yield dict(result, calls=calls, copy=state)


def activity(trace):
    enabled, missing, pending = False, 0, None
    for event in trace["events"]:
        pending = event.get("new", pending)
        if not event.get("transport_error"):
            setting = event["reply"].get("activity")
            if isinstance(setting, dict):
                missing = 0
                enabled = setting["enabled"]
                if not enabled or (setting.get("stored") is not False and event.get("delivered") == pending):
                    pending = None
            else:
                missing += 1
                if missing >= 3:
                    enabled, pending = False, None
        yield {"enabled": enabled, "pending": pending}


def commands(trace):
    takes = False
    for reply in trace["replies"]:
        url = trace["command_url"] if takes else ""
        features = reply.get("body", {}).get("features")
        ok = reply["status"] == 200
        after = ok and isinstance(features, list) and "desktop_commands" in features
        yield {"url": url, "again": ok and takes != after}
        takes = after


def desktop_send(trace):
    host = trace["host"]
    info = {"device_type": "desktop", "proxied": [], "containers_listed": True, "gpu_grants": {}}
    if trace["version"]:
        info["version"] = trace["version"]
    copies = []
    for c in trace["live"]:
        rx, tx = c.get("net_rx_bytes"), c.get("net_tx_bytes")
        if rx is None or tx is None:
            rx = tx = None
        item = {
            "slug": c["slug"],
            "instance": max(1, c.get("instance", 0)),
            "net_rx_bytes": rx,
            "net_tx_bytes": tx,
            "cpu_percent": c.get("cpu_percent"),
            "memory_mb": c.get("memory_mb"),
        }
        if c.get("container_id"):
            ident = c["container_id"]
            item["container_id"] = ident[:12] if re.fullmatch("[0-9a-fA-F]{64}", ident) else ident
        copies.append(item)
    readings = []
    for b in trace["balances"]:
        row = {"slug": b["platform"].strip(), "date": b["day"].strip(), "balance": b["balance"]}
        if b["currency"].strip():
            row["currency"] = b["currency"].strip()
        readings.append(row)
    return {
        "heartbeat": {
            "name": host,
            "client_id": host,
            "url": "",
            "apps": [],
            "system_info": info,
            "containers": copies,
        },
        "import": {"client_id": host, "readings": readings},
    }


def desktop_reply(trace):
    for body in trace["bodies"]:
        exits = body.get("fleet_exits")
        valid = isinstance(exits, list)
        ips = [x for x in exits if isinstance(x, str)] if valid else None
        earnings = body.get("earnings")
        if earnings is not None:
            earnings = (
                {"total_usd": earnings.get("total_usd")}
                if isinstance(earnings.get("platforms"), list)
                else "decode_error"
            )
        yield {"exits": {"sent": "fleet_exits" in body, "ok": valid, "ips": ips}, "earnings": earnings}


def import_rows(trace):
    responses, snapshots, unmapped, store = [], [], [], {}

    def receive(request):
        cid = request["client_id"].strip()
        rows = request.get("readings", [])
        if rows is None or len(rows) > 2000:
            return {"http": 422}
        if not cid:
            return {"http": 400}
        for row in rows:
            try:
                day = date.fromisoformat(row["date"])
            except ValueError:
                return {"http": 422}
            if day > date.fromisoformat(trace["today"]) or row["balance"] is None:
                return {"http": 422}
        skipped, count = set(), 0
        for row in rows:
            slug = row["slug"].strip()
            if slug not in trace["catalog"]:
                skipped.add(slug or "(blank)")
                unmapped.append(deepcopy(row))
                continue
            key = (slug, cid, row["date"])
            unit = (row.get("currency") or "USD").upper()
            rate = row.get("fx_rate_usd")
            if key in store and store[key][1] == unit:
                previous, _, old_rate = store[key]
                if rate is None or (previous == row["balance"] and old_rate is not None):
                    rate = old_rate
            store[key] = [row["balance"], unit, rate]
            count += 1
        return {"http": 200, "body": {"status": "ok", "imported": count, "skipped": sorted(skipped), "source": cid}}

    for request in trace["requests"]:
        responses.append(receive(request))
        snapshots.append([list(key) + store[key] for key in sorted(store)])
    return {"responses": responses, "snapshots": snapshots, "unmapped": unmapped}


def limits(trace):
    for n in trace["repeat"]:
        result = import_rows(
            {
                "today": "2026-01-31",
                "catalog": ["grass"],
                "requests": [{"client_id": trace["client_id"], "readings": [trace["reading"]] * n}],
            }
        )
        response = result["responses"][0]
        out = {"http": response["http"], "unique_days": len(result["snapshots"][0])}
        if "body" in response:
            out["imported"] = response["body"]["imported"]
        yield out


def handover(trace):
    marked = unsupported = False
    for replies in trace["attempts"]:
        if replies == "restart":
            unsupported = False
            continue
        chunks = []
        if not (marked or unsupported):
            for offset in range(0, trace["rows"], 1000):
                code = replies[len(chunks)]
                chunks.append(min(1000, trace["rows"] - offset))
                if code != 200:
                    unsupported = code == 404
                    break
            else:
                marked = True
        if len(chunks) != len(replies):
            raise ValueError("unexpected handover attempt")
        yield {"chunks": chunks, "marked": marked, "local_rows": trace["rows"]}


def reference(traces):
    models = {
        "heartbeat": heartbeat,
        "status": status,
        "copy_retry": copy_events,
        "copy_refused": copy_events,
        "activity": activity,
        "desktop_commands": commands,
        "desktop_reply": desktop_reply,
        "import_limit": limits,
        "handover": handover,
        "legacy_handover": handover,
    }
    return {
        **{name: list(fn(traces[name])) for name, fn in models.items()},
        "desktop_send": desktop_send(traces["desktop_send"]),
        "import": import_rows(traces["import"]),
    }


def compare(want, got, path):
    if isinstance(want, dict) and isinstance(got, dict):
        if want.keys() != got.keys():
            raise ValueError(f"{path} missing or unexpected fields {sorted(want.keys() ^ got.keys())}")
        for key in want:
            compare(want[key], got[key], f"{path}.{key}")
    elif isinstance(want, list) and isinstance(got, list):
        if len(want) != len(got):
            raise ValueError(f"{path} expected {len(want)} entries, received {len(got)}")
        for i, (a, b) in enumerate(zip(want, got, strict=True)):
            compare(a, b, f"{path}[{i}]")
    elif want != got or isinstance(want, bool) != isinstance(got, bool):
        raise ValueError(f"{path} differs from fixture")


def replay(transport):
    """Pass only synthetic stimuli to an injected offline transport."""
    traces = load(HERE / "traces.json")
    expected = load(HERE / "expected.json")
    compare(expected, transport(deepcopy(traces)), "fleet")
    return len(expected)


def main():
    pins = load(HERE / "sources.json")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=ROOT)
    parser.add_argument("--revision", default=pins["web"]["revision"])
    parser.add_argument("--desktop", type=Path, help="optional Desktop Git repository")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--emit", action="store_true", help="write stimuli as JSON to stdout")
    mode.add_argument("--actual", help="compare candidate JSON from PATH or - for stdin")
    args = parser.parse_args()
    check_sources(args.source, args.revision, pins["web"]["files"])
    if args.desktop:
        check_sources(args.desktop, pins["desktop"]["revision"], pins["desktop"]["files"])
    count = replay(reference)
    if args.emit:
        print(json.dumps(load(HERE / "traces.json")))
        return
    if args.actual:
        replay(lambda _: load(args.actual))
    print(
        f"fleet OK — {count} offline traces, web {args.revision[:8]}, "
        f"Desktop source {'verified' if args.desktop else 'unchecked'}, "
        f"candidate {'matched' if args.actual else 'not run'}"
    )


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, IndexError, subprocess.CalledProcessError) as exc:
        sys.exit(f"fleet failed — {exc}")

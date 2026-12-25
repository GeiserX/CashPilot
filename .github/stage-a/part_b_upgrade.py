#!/usr/bin/env python3
"""Part B: a server with 3.x data goes to 4.0, keeps everything, and can go back to 3.x."""

from __future__ import annotations

import json
import secrets
import uuid
from collections import Counter
from datetime import UTC, datetime, timedelta
from pathlib import Path

from stagea import ALPINE, HERE, NEW, OLD, RUN_LABEL, Http, Run, docker, guard, secret, server_version, sh, wait_for

OLD_IMAGE = f"drumsergio/cashpilot:{OLD}"
NEW_IMAGE = f"drumsergio/cashpilot:{NEW}"
#: Columns a running server rewrites, 3.x the same. Everything else must be byte for byte the same.
ALWAYS = {"collection_status": {"succeeded"}}  # the time of the last collection
#: The made-up workers report to 4.0 during the test. Used only after they did.
AFTER_REPORTS = ALWAYS | {"workers": {"containers", "system_info", "last_heartbeat"}, "usage_hourly": {"beats", "no_counters"}}

run = Run(
    "b", __doc__, {"lose-row": "every 3.x row is still there", "wrong-key": "4.0 starts on the 3.x data", "other-box": f"4.0 forgets the last placement as {OLD} does"},
    lambda p: p.add_argument("--snapshot", metavar="DIR", help="use a copy of real data (cashpilot.db, .fernet_key, ...) instead of made-up data"),
)


class Server:
    """The dashboard alone, on an --internal network: a copy of real data can reach no provider,
    no notification service and no worker, so it cannot sign in or send anything twice."""

    def __init__(self) -> None:
        self.tag = f"{RUN_LABEL}={run.id}"
        self.net, self.data, self.fleet = (f"cp-stage-a-{kind}-{run.id}" for kind in ("net", "data", "fleet"))
        self.name = f"cp-stage-a-ui-{run.id}"
        run.on_cleanup("volumes", lambda: docker("volume", "rm", "-f", self.data, self.fleet))
        run.on_cleanup("network", lambda: docker("network", "rm", self.net))
        run.on_cleanup("containers", self.remove_all)
        docker("network", "create", "--internal", "--label", self.tag, self.net)
        for vol in (self.data, self.fleet):
            docker("volume", "create", "--label", self.tag, vol)
        self.env = run.dir / "server.env"
        self.fleet_key, self.admin_key = secret(size=32), secret(size=32)
        self.env.touch(mode=0o600)
        self.env.write_text(f"CASHPILOT_API_KEY={self.fleet_key}\nCASHPILOT_ADMIN_API_KEY={self.admin_key}\nCASHPILOT_UPDATE_CHECK=false\n")

    def remove_all(self) -> None:
        for cid in docker("ps", "-aq", "--filter", f"label={self.tag}").split():
            docker("rm", "-f", "-v", cid)

    def start(self, image: str) -> str:
        docker("rm", "-f", self.name, check=False)
        docker("run", "-d", "--init", "--name", self.name, "--label", self.tag, "--network", self.net, "--env-file", str(self.env),
               "--security-opt", "no-new-privileges:true", "-v", f"{self.data}:/data", "-v", f"{self.fleet}:/fleet", image, timeout=300)

        def ready() -> str | None:
            c = json.loads(docker("inspect", self.name))[0]
            if not c["State"]["Running"]:
                raise RuntimeError("the server stopped: " + self.logs()[-400:])
            self.http = Http(f"http://{c['NetworkSettings']['Networks'][self.net]['IPAddress']}:8080")
            return self.http.call("GET", "/api/health", timeout=3)[0] == 200 and server_version(self.http, self.name)

        return wait_for(f"{image} healthy", ready, 60)

    def logs(self) -> str:
        res = sh("docker", "logs", self.name, check=False)
        return res.stdout + res.stderr

    def stop(self) -> None:
        docker("stop", "-t", "20", self.name)

    def tool(self, image: str, *args: str, entry: str, check: bool = True, stdin: str | None = None, env: dict[str, str] | None = None):
        extra = [x for k, v in (env or {}).items() for x in ("-e", f"{k}={v}")]
        return sh("docker", "run", "--rm", "-i", "--network", "none", "--label", self.tag, *extra, "-v", f"{self.data}:/data", "-v", f"{self.fleet}:/fleet",
                  "--entrypoint", entry, image, *args, check=check, stdin=stdin, timeout=180)

    def facts(self, folder: str = "/data", columns: dict | None = None) -> dict:
        res = self.tool(OLD_IMAGE, "-c", (HERE / "facts.py").read_text(), folder, entry="python",
                        env={"FACTS_KEY": hash_key, "FACTS_COLUMNS": json.dumps(columns) if columns else ""})
        return json.loads(res.stdout)


hash_key = secrets.token_hex(16)
SEED = r'''
import asyncio, json, sys
from app import database
async def main():
    seed = json.load(open("/data/.seed.json"))
    print(await database.upsert_earnings_many(seed["rows"]))
    await database.save_deployment(seed["placed"], "0" * 64, spec={"image": "example/earner:1.0", "env": {"NAME": "box"}}, worker_id=seed["worker"])
    # The shared connection runs in a thread that keeps Python alive until it is closed.
    await database.close_shared()
asyncio.run(main())
import sqlite3
with sqlite3.connect("/data/cashpilot.db", timeout=20) as db:  # a placement younger than 30 minutes cannot be forgotten
    db.execute("UPDATE deployments SET deployed_at = datetime('now', '-3 hours')")
    db.execute("UPDATE deployment_specs SET deployed_at = datetime('now', '-3 hours')")
'''
#: A service the catalog calls dead: one last reading, then a cash-out. From 4.0 on the cash-out is taken off its balance.
DEAD, LAST_READING, CASHED_OUT = "peer2profit", 20.0, 5.0
PLACED = "earnapp"


def lost(before: dict, after: dict, may_change: dict[str, set[str]] | None = None) -> dict[str, str]:
    """Tables with rows that changed or went away: how many, and in which columns."""
    out = {}
    for name, table in before["tables"].items():
        now = after["tables"].get(name)
        if now is None or now["missing"]:
            out[name] = "the table or a column is missing"
            continue
        # Config keys that start with "_" are the server's own stamps (last check, last run).
        want = Counter(h for own, h in table["rows"] if not own)
        gone = want - Counter(h for _, h in now["rows"])
        if gone:
            # A row that went away also changes the columns that name it, so it is never let through here.
            names = [c for c, old, new in zip(table["columns"], table["cells"], now["cells"], strict=True) if Counter(old) - Counter(new)]
            if set(names) <= (may_change or {}).get(name, set()) and names and len(now["rows"]) >= len(table["rows"]):
                continue
            out[name] = f"{sum(gone.values())} of {len(table['rows'])} rows, columns {', '.join(names)}"
    return out


def seed(srv: Server) -> dict:
    """Made-up accounts, entered the way a user does, through the 3.x server itself."""
    http, word = srv.http, lambda: secret(size=14)
    token = wait_for("setup token", lambda: next((line.split("owner account: ")[1].split()[0] for line in srv.logs().splitlines() if "owner account: " in line), None), 20)
    users = {"owner": (secret("anna-", 6), word()), "viewer": (secret("ben-", 6), word())}
    for role, (name, pw) in users.items():
        status, _ = http.call("POST", "/register", form={"username": name, "password": pw, "password_confirm": pw, "setup_token": token if role == "owner" else ""})
        if status not in (200, 303, 302):
            raise RuntimeError(f"register {role}: HTTP {status}")
    if not any(True for _ in http.jar):
        http.call("POST", "/login", form={"username": users["owner"][0], "password": users["owner"][1]})
    login = {}
    for slug in ("honeygain", "earnapp", "packetstream", "traffmonetizer"):
        login |= {f"{slug}_email": f"{slug}@example.invalid", f"{slug}_password": word(), f"{slug}_token": word()}
    http.ok("POST", "/api/config", {"data": login})
    for i, kind in enumerate(("socks5", "http", "socks5")):
        http.ok("POST", "/api/proxies", {"name": f"Exit {i}", "kind": kind, "host": f"proxy{i}.example.invalid", "port": 1080 + i, "username": f"u{i}", "password": word()})
    secret_note = word()
    custom = http.ok("POST", "/api/custom-services", {"name": "My node", "image": "example/node:1.0", "env": [{"key": "NODE_NOTE", "value": secret_note, "secret": False}, {"key": "NODE_TOKEN", "value": word(), "secret": True}]})["slug"]
    workers, fleet = [], Http(http.base, srv.fleet_key)
    for i, kind in enumerate(("docker", "docker", "android")):
        beat = {"name": f"box-{i}", "client_id": str(uuid.uuid4()), "containers": [{"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running", "image": "honeygain/honeygain:0.9.0", "labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}}], "apps": [], "system_info": {"os": "Linux", "arch": "x86_64", "device_type": kind, "version": OLD}}
        reply = fleet.ok("POST", "/api/workers/heartbeat", beat)
        http_worker = Http(http.base, reply["worker_key"])
        http_worker.ok("POST", "/api/workers/heartbeat", beat)
        workers.append({"beat": beat, "key": reply["worker_key"], "id": reply["worker_id"]})
    http.ok("POST", "/api/identities", {"slug": "honeygain", "worker_id": workers[0]["id"], "label": "HONEYGAIN_DEVICE", "value": "device-" + secrets.token_hex(4)})
    today = datetime.now(UTC).date()
    rows = [{"platform": slug, "balance": round((120 - day) * rate, 4), "currency": "USD", "date": (today - timedelta(days=day)).isoformat(), "fx_rate_usd": 1.0}
            for slug, rate in (("honeygain", 0.11), ("earnapp", 0.07), ("packetstream", 0.02), ("traffmonetizer", 0.031)) for day in range(120, -1, -1)]
    rows.append({"platform": DEAD, "balance": LAST_READING, "currency": "USD", "date": (today - timedelta(days=10)).isoformat(), "fx_rate_usd": 1.0})
    sh("docker", "exec", "-i", srv.name, "sh", "-c", "cat > /data/.seed.json", stdin=json.dumps({"rows": rows, "placed": PLACED, "worker": workers[0]["id"]}))
    wrote = docker("exec", "-w", "/app", srv.name, "python", "-c", SEED)
    docker("exec", srv.name, "rm", "/data/.seed.json")
    for i in range(3):
        http.ok("POST", "/api/earnings/payouts", {"platform": "honeygain", "amount": 20 + i, "currency": "USD", "method": "test", "date": (today - timedelta(days=30 * i + 1)).isoformat()})
    http.ok("POST", "/api/earnings/payouts", {"platform": DEAD, "amount": CASHED_OUT, "currency": "USD", "method": "test", "date": (today - timedelta(days=2)).isoformat()})
    return {"users": users, "workers": workers, "custom": custom, "note": secret_note, "readings": wrote}


def views(http: Http) -> dict:
    """What the owner sees. Compared between versions."""
    summary = http.ok("GET", "/api/earnings/summary")
    return {
        "total": round(float(summary["total"]), 2),
        "breakdown": sorted((r.get("platform") or r.get("slug"), round(float(r.get("balance") or 0), 2)) for r in http.ok("GET", "/api/earnings/breakdown")),
        "payouts": {kind: len(rows) for kind, rows in http.ok("GET", "/api/earnings/payouts").items()},
        "proxies": len(http.ok("GET", "/api/proxies")["proxies"]) if isinstance(http.ok("GET", "/api/proxies"), dict) else len(http.ok("GET", "/api/proxies")),
        "workers": sorted(w["name"] for w in http.ok("GET", "/api/workers")),
        "users": sorted((u["username"], u["role"]) for u in http.ok("GET", "/api/users")),
        "stored logins": sum(bool(v) for v in http.ok("GET", "/api/config")["_secrets"].values()),
    }


def after_cash_out(seen: dict) -> dict:
    """What 4.0 has to show for the made-up data: all as in 3.x, less the cash-out of the dead service."""
    return seen | {"total": round(seen["total"] - CASHED_OUT, 2), "breakdown": sorted((slug, round(value - CASHED_OUT, 2) if slug == DEAD else value) for slug, value in seen["breakdown"])}


def forget(srv: Server, image: str, box: dict, elsewhere: bool = False) -> dict:
    """The owner forgets the last placement of a service whose container is gone, while the other boxes are offline."""
    srv.stop()
    other = json.dumps([{"slug": PLACED, "name": f"cashpilot-{PLACED}", "status": "running"}])
    srv.tool(OLD_IMAGE, "-c", "import sqlite3, sys; d = sqlite3.connect('/data/cashpilot.db', timeout=20); d.execute(\"UPDATE workers SET status='offline', last_heartbeat=datetime('now', '-2 days') WHERE id != ?\", (int(sys.argv[1]),)); sys.argv[2] and d.execute('UPDATE workers SET containers=? WHERE id != ?', (sys.argv[2], int(sys.argv[1]))); d.commit()",
             str(box["id"]), other if elsewhere else "", entry="python")
    srv.start(image)
    info = box["beat"]["system_info"] | {"docker_available": True, "containers_listed": True, "proxied": [], "proxied_listed": True, "routes_read": True}
    Http(srv.http.base, box["key"]).ok("POST", "/api/workers/heartbeat", box["beat"] | {"containers": [], "system_info": info})
    status, reply = Http(srv.http.base, srv.admin_key).call("DELETE", f"/api/deployments/{PLACED}?worker_id={box['id']}")
    srv.stop()
    left = srv.tool(OLD_IMAGE, "-c", "import json, sqlite3, sys; d = sqlite3.connect('/data/cashpilot.db', timeout=20); print(json.dumps([d.execute(f'SELECT count(*) FROM {t} WHERE slug = ?', (sys.argv[1],)).fetchone()[0] for t in ('deployments', 'deployment_specs')]))", PLACED, entry="python")
    return {"answer": status, "reply": reply, "records left": json.loads(left.stdout)}


def sign_in(srv: Server, who: tuple[str, str]) -> None:
    srv.http.jar.clear()
    status, _ = srv.http.call("POST", "/login", form={"username": who[0], "password": who[1]})
    if status not in (302, 303) or not len(srv.http.jar):
        raise RuntimeError(f"HTTP {status}")


def body(run: Run) -> None:
    real = run.args.snapshot
    run.begin([
        f"start {OLD_IMAGE} on an --internal network (no internet, no published port)",
        f"use the copy in {real}" if real else "make two users, 12 logins, 3 proxies, 3 workers, a custom service, 485 readings, 4 payouts, a placement through it",
        f"stop it, start {NEW_IMAGE} on the same volume, compare every row, decrypted values included",
        "check /data/backups/pre-4.0.0, sign in, worker keys, dashboard numbers, cashpilot check",
        "write one payout under 4.0, restore the backup, start 3.x again, compare again, then upgrade once more",
    ])
    guard(run, fixed_names=False)
    srv, made = Server(), None
    if real:
        if not (Path(real) / "cashpilot.db").is_file() or not (Path(real) / ".fernet_key").is_file():
            raise RuntimeError("the snapshot needs cashpilot.db and .fernet_key")
        docker("run", "--rm", "--label", srv.tag, "--network", "none", "-v", f"{Path(real).resolve()}:/in:ro", "-v", f"{srv.data}:/data", ALPINE, "sh", "-c", "cp -a /in/. /data/")
    run.check(f"{OLD} starts", srv.start(OLD_IMAGE) == OLD)
    admin = Http(srv.http.base, srv.admin_key)
    if not real:
        made = run.attempt("made-up data entered through 3.x", lambda: seed(srv))
        if not made:
            return
        run.check("readings written", made["readings"] == "485", made["readings"])
    seen = views(admin)
    run.note(f"3.x shows: total {'(hidden)' if real else seen['total']}, {sum(seen['payouts'].values())} payouts, {seen['proxies']} proxies, {len(seen['workers'])} workers, {len(seen['users'])} users, {seen['stored logins']} stored logins")
    srv.stop()
    before = srv.facts()
    columns = {n: t["columns"] for n, t in before["tables"].items()}
    rows = {n: len(t["rows"]) for n, t in before["tables"].items() if t["rows"]}
    run.check("3.x data is whole and readable", before["integrity"] == "ok" and before["unreadable"] == 0 and before["encrypted"] > 0, f"{sum(rows.values())} rows in {len(rows)} tables, {before['encrypted']} encrypted values, schema {before['user_version']}")

    # --- up
    if run.args.broken == "wrong-key":
        srv.tool(OLD_IMAGE, "-c", "from cryptography.fernet import Fernet; open('/data/.fernet_key','wb').write(Fernet.generate_key())", entry="python")
    try:
        version = srv.start(NEW_IMAGE)
        run.check("4.0 starts on the 3.x data", version == NEW, version)
    except (RuntimeError, TimeoutError) as exc:
        run.check("4.0 starts on the 3.x data", False, str(exc)[-400:])
        return
    now = views(Http(srv.http.base, srv.admin_key))
    srv.stop()
    first = srv.facts(columns=columns)
    changed = lost(before, first, ALWAYS)
    run.check("the start of 4.0 changes no 3.x row", not changed, f"{sum(rows.values())} rows compared" if not changed else f"changed or lost: {changed}")
    run.check("4.0 starts a second time", srv.start(NEW_IMAGE) == NEW)
    want = after_cash_out(seen) if made else seen
    if made:
        run.check("the cash-out of a dead service comes off its balance and the total", (now["total"], now["breakdown"]) == (want["total"], want["breakdown"]) and now["total"] != seen["total"], f"total {seen['total']} -> {now['total']}")
    for key, value in want.items():
        run.check(f"dashboard: same {key}", now[key] == value, "" if real else f"{value}" if now[key] == value else f"{value} -> {now[key]}")
    res = sh("docker", "exec", srv.name, "cashpilot", "check", check=False)
    run.check("cashpilot check", res.returncode == 0, (res.stdout + res.stderr).strip()[-200:])
    if made:
        for role, who in made["users"].items():
            run.attempt(f"{role} signs in with the old password", lambda who=who: sign_in(srv, who))
        for w in made["workers"]:
            status, reply = Http(srv.http.base, w["key"]).call("POST", "/api/workers/heartbeat", w["beat"])
            run.check(f"worker {w['beat']['name']} keeps its key", status == 200 and reply.get("worker_id") == w["id"], f"HTTP {status}")
        sign_in(srv, made["users"]["owner"])
        text = json.dumps(srv.http.ok("GET", "/api/custom-services"))
        run.check("4.0 itself decrypts stored values", made["note"] in text)
        srv.http.ok("POST", "/api/earnings/payouts", {"platform": "honeygain", "amount": 99, "currency": "USD", "method": "after"})
    status = srv.tool(NEW_IMAGE, "restore-backup", "pre-4.0.0", entry="cashpilot", check=False)
    run.check("restore refuses while 4.0 runs", status.returncode != 0, (status.stdout + status.stderr).strip()[-160:])
    if run.args.broken == "lose-row":
        srv.tool(OLD_IMAGE, "-c", "import sqlite3; d=sqlite3.connect('/data/cashpilot.db', timeout=20); d.execute('DELETE FROM earnings WHERE rowid=(SELECT max(rowid) FROM earnings)'); d.commit()", entry="python")
    srv.stop()
    run.check("no panic in the 4.0 log", "panicked" not in srv.logs())
    after = srv.facts(columns=columns)
    gone = lost(before, after, AFTER_REPORTS if made else ALWAYS)
    run.check("every 3.x row is still there", not gone, f"{sum(rows.values())} rows compared" if not gone else f"changed or lost: {gone}")
    run.check("stored logins still decrypt", after["unreadable"] == 0 and after["encrypted"] >= before["encrypted"], f"{after['encrypted']} encrypted values, {after['unreadable']} unreadable")
    saved = srv.facts("/data/backups/pre-4.0.0")
    run.check("backup pre-4.0.0 holds the 3.x data", saved["integrity"] == "ok" and saved["user_version"] == before["user_version"] and not lost(before, saved), f"schema {saved['user_version']}")

    # --- and back
    res = srv.tool(NEW_IMAGE, "restore-backup", "pre-4.0.0", entry="cashpilot", check=False)
    run.check("restore-backup pre-4.0.0", res.returncode == 0, (res.stdout + res.stderr).strip()[-200:])
    back = srv.facts(columns=columns)
    run.check("restored data equals the 3.x data", not lost(before, back) and back["user_version"] == before["user_version"], str(lost(before, back) or ""))
    run.check(f"{OLD} starts again", srv.start(OLD_IMAGE) == OLD)
    admin = Http(srv.http.base, srv.admin_key)
    again = views(admin)
    run.check("3.x shows the same as before", again == seen, ", ".join(k for k in seen if seen[k] != again[k]))
    if made:
        run.attempt("owner signs in on 3.x again", lambda: sign_in(srv, made["users"]["owner"]))
    srv.stop()
    run.check("a second upgrade works after the rollback", srv.start(NEW_IMAGE) == NEW)
    run.check("and shows the same", views(Http(srv.http.base, srv.admin_key)) == want)
    if made:
        new = forget(srv, NEW_IMAGE, made["workers"][0], run.args.broken == "other-box")
        srv.tool(NEW_IMAGE, "restore-backup", "pre-4.0.0", entry="cashpilot")
        old = forget(srv, OLD_IMAGE, made["workers"][0])
        run.check(f"{OLD} forgets the last placement", old["answer"] == 200 and old["records left"] == [0, 0], str(old))
        run.check(f"4.0 forgets the last placement as {OLD} does", new == old, str(new))


if __name__ == "__main__":
    run.main(body)

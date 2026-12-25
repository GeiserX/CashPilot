#!/usr/bin/env python3
"""Part A: a new user installs 4.0 from the shipped compose file and runs one harmless service."""

import json

from stagea import HARMLESS, NEW, Run, Stack, close_stack, docker, guard, inspect, lifecycle, sh

run = Run("a", __doc__, {"no-proxy": "deploy", "no-image": "deploy"})


def body(run: Run) -> None:
    run.begin([
        f"start the shipped docker-compose.yml at {NEW} on 127.0.0.1:18180 (server, worker, socket proxy)",
        "check the three containers, first account with the setup token, wrong password, sign in",
        f"add {HARMLESS} as a custom service, pull it from Docker Hub, stop, start, restart, logs, remove",
        "remove the install, its volumes and networks",
    ])
    guard(run, fixed_names=True)
    docker("image", "rm", "-f", HARMLESS, check=False)
    pulled_before = sh("docker", "image", "inspect", HARMLESS, check=False).returncode == 0
    stack = Stack(run, NEW)
    if not run.attempt("compose up", stack.up):
        return
    version = run.attempt("server answers /api/health", stack.wait_healthy)
    run.check("server reports its version", version == NEW, version)
    for name in ("cashpilot-ui", "cashpilot-worker", "cashpilot-socket-proxy"):
        c = inspect(name)
        run.check(f"{name} runs", c and c["State"]["Running"] and c["RestartCount"] == 0, c and c["Config"]["Image"])
    worker = inspect("cashpilot-worker") or {}
    mounts = [m["Destination"] for m in worker.get("Mounts", [])]
    run.check("worker has no raw Docker socket", "/var/run/docker.sock" not in mounts and "/run/cashpilot-docker" in mounts, " ".join(mounts))
    status, _ = stack.http.call("POST", "/register", form={"username": "intruder", "password": "x" * 14, "password_confirm": "x" * 14, "setup_token": "wrong"})
    run.check("first account needs the setup token", status == 403, f"HTTP {status}")
    if not run.attempt("first account", stack.register_owner):
        return
    status, _ = stack.http.call("POST", "/login", form={"username": stack.user, "password": "wrong-" + stack.password})
    run.check("wrong password is refused", status == 401, f"HTTP {status}")
    run.attempt("sign in", stack.login)
    run.attempt("worker comes online", lambda: f"{stack.worker()['name']}")
    # Behind the socket proxy the worker cannot see containers from before 3.0. Its check says so in
    # one warning and exits 2, on a fresh install too. Any other finding is a failure.
    for name, tool, allowed in (("cashpilot-ui", "server", []), ("cashpilot-worker", "worker", ["docker"])):
        res = sh("docker", "exec", name, "cashpilot", "check", "--json", check=False)
        report = json.loads(res.stdout)
        keys = [w["key"] for w in report["warnings"]]
        run.check(f"cashpilot check ({tool})", not report["refusals"] and keys == allowed and res.returncode == (2 if allowed else 0), f"exit {res.returncode}, warnings: {keys}, refusals: {[r['key'] for r in report['refusals']]}")
    if run.args.broken == "no-proxy":
        docker("stop", "cashpilot-socket-proxy")
    run.check("test image was not here before the deploy", not pulled_before)
    image = "traefik/whoami:no-such-tag" if run.args.broken == "no-image" else HARMLESS
    lifecycle(run, stack, image=image)
    run.check("the image was really pulled", sh("docker", "image", "inspect", HARMLESS, check=False).returncode == 0)
    ui = sh("docker", "logs", "cashpilot-ui")
    run.check("no panic in the server log", "panicked" not in ui.stdout + ui.stderr)
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)

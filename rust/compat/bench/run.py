"""Run from the reviewed checkout on a disposable GitHub-hosted Linux runner."""

import argparse
import json
import os
import platform
import signal
import statistics
import subprocess
import sys
import time
import uuid
from contextlib import ExitStack, suppress
from pathlib import Path

BASE = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
ROLES = ("server", "worker")
REPEATS = 30 if os.getenv("GITHUB_EVENT_NAME") == "workflow_dispatch" else 3
READY_SECONDS = 30
SETTLE_SECONDS = 10
READINGS = 5
PREFIX = "cp-bench-" + uuid.uuid4().hex[:12]
OBSERVER = Path(__file__).with_name("observer.py")
LIMITS = [
    "--pull=never",
    "--no-healthcheck",
    "--cpus=1",
    "--memory=512m",
    "--memory-swap=512m",
    "--pids-limit=128",
    "--security-opt=no-new-privileges",
    "--tmpfs=/data:rw,size=64m,uid=1000,gid=1000,mode=0700",
]
METRICS = ("server_ready_ms", "worker_ready_ms", "first_accepted_heartbeat_ms", "server_rss_bytes", "worker_rss_bytes")


def command(*args, timeout=10):
    # Never include application output, build arguments or environment in the report.
    try:
        return subprocess.run(args, capture_output=True, text=True, check=True, timeout=timeout).stdout.strip()
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"{args[0]} {args[1]} timeout")
    except subprocess.CalledProcessError as exc:
        raise RuntimeError(f"{args[0]} {args[1]} exited {exc.returncode}")


def docker(*args, timeout=10):
    return command("docker", *args, timeout=timeout)


def build(stack, root, dockerfile, tag):
    recipe = (root / dockerfile).resolve()
    if not recipe.is_relative_to(root) or not recipe.is_file():
        raise RuntimeError(f"{tag} Dockerfile missing or outside checkout")
    image = f"{PREFIX}-{tag}"
    print(f"Building {tag}", flush=True)
    docker("build", "--quiet", "--platform=linux/amd64", "-t", image, "-f", recipe, root, timeout=600)
    stack.callback(docker, "image", "rm", image)
    image_id, size = docker("image", "inspect", "-f", "{{.Id}} {{.Size}}", image).split()
    return {
        "id": image_id,
        "bytes": int(size),
        "dockerfile": dockerfile,
        "source": command("git", "-C", root, "rev-parse", "HEAD"),
    }


def observe(observer, start, seconds, expected, sample):
    # The probe and host share Linux CLOCK_MONOTONIC. Polling the log only
    # affects when we move on, never the timestamps of measured events.
    deadline = start + seconds * 10**9
    seen = {}
    while True:
        for line in docker("logs", "--tail", "64", observer).splitlines():
            event, stamp, code = line.split()
            ns = int(stamp)
            if start <= ns <= deadline:
                if event in expected:
                    seen.setdefault(event, (ns - start) / 10**6)
                elif event in ("rejected", "error"):
                    sample["last_rejection_http"] = int(code)
        if expected <= seen.keys() or time.monotonic_ns() >= deadline:
            return seen
        time.sleep(0.2)


def rss(container):
    # docker top runs host ps and restricts output to this container's PIDs.
    rows = docker("top", container, "-eo", "pid,rss").splitlines()
    if not rows or rows[0].split() != ["PID", "RSS"]:
        raise RuntimeError("unexpected ps format")
    total = sum(int(line.split()[1]) for line in rows[1:])
    if total <= 0:
        raise RuntimeError("no resident processes")
    return total * 1024


def measure(stack, probe_image, images, sample):
    def create(role, *args):
        name = f"{PREFIX}-{sample['variant']}-{sample['repeat']}-{role}"
        try:
            docker("create", "--name", name, *LIMITS, *args)
        except RuntimeError as exc:
            # A timed-out client may have left the container behind.
            with suppress(RuntimeError):
                docker("rm", "-fv", name)
            raise RuntimeError(f"{role} creation failed ({exc})") from exc
        stack.callback(docker, "rm", "-fv", name)
        return name

    observer = create(
        "observer",
        "--network=none",
        "--user=1000:1000",
        "--entrypoint=python",
        probe_image,
        "-u",
        "-c",
        OBSERVER.read_text(),
    )
    start = time.monotonic_ns()
    docker("start", observer)
    if not observe(observer, start, 10, {"listening"}, sample):
        raise RuntimeError("observer did not start")

    common = [f"--network=container:{observer}", "--log-driver=none", "-e", "CASHPILOT_API_KEY=synthetic-bench-only"]
    server = create("server", *common, images["server"]["id"])
    worker = create(
        "worker",
        *common,
        "-e",
        "CASHPILOT_WORKER_NAME=bench-worker",
        "-e",
        "CASHPILOT_UI_URL=http://127.0.0.1:8090",
        "-e",
        "CASHPILOT_WORKER_URL=http://127.0.0.1:8081",
        "-e",
        "CASHPILOT_EGRESS_DETECT=off",
        images["worker"]["id"],
    )

    start = time.monotonic_ns()
    docker("start", server)
    sample["server_ready_ms"] = observe(observer, start, READY_SECONDS, {"server"}, sample).get("server")
    if sample["server_ready_ms"] is None:
        raise RuntimeError("server readiness timeout, worker skipped")

    start = time.monotonic_ns()
    docker("start", worker)
    events = observe(observer, start, READY_SECONDS, {"worker", "accepted"}, sample)
    sample["worker_ready_ms"] = events.get("worker")
    sample["first_accepted_heartbeat_ms"] = events.get("accepted")
    if len(events) != 2:
        raise RuntimeError("worker readiness or accepted heartbeat missing by deadline, idle sampling skipped")

    time.sleep(SETTLE_SECONDS)
    readings = sample["rss_readings_bytes"] = {role: [] for role in ROLES}
    for i in range(READINGS):
        if i:
            time.sleep(1)
        for role, container in zip(ROLES, (server, worker), strict=True):
            readings[role].append(rss(container))
    for role in ROLES:
        sample[f"{role}_rss_bytes"] = statistics.median(readings[role])


def save(report):
    summaries = report["summary"] = {}
    for variant in report["images"]:
        rows = [row for row in report["samples"] if row["variant"] == variant]
        summaries[variant] = {}
        for metric in METRICS:
            values = [row[metric] for row in rows if row[metric] is not None]
            summaries[variant][metric] = {
                "observed": len(values),
                "missing": REPEATS - len(values),
                "median": statistics.median(values) if len(values) == REPEATS else None,
            }
    path = Path("bench-report.json")
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(report, indent=2) + "\n")
    tmp.replace(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    for role in ROLES:
        parser.add_argument(f"--candidate-{role}", help="Dockerfile relative to the reviewed checkout")
    args = parser.parse_args()
    if not (
        platform.system() == "Linux"
        and platform.machine() == "x86_64"
        and os.getenv("GITHUB_ACTIONS") == "true"
        and os.getenv("BENCH_RUNNER") == "github-hosted"
        and os.getenv("GITHUB_EVENT_NAME") in {"workflow_dispatch", "pull_request"}
        and not os.getenv("DOCKER_HOST")
        and not os.getenv("DOCKER_CONTEXT")
    ):
        sys.exit("Requires a disposable GitHub-hosted Linux x64 runner with local Docker")

    root = args.baseline.resolve()
    candidates = {role: getattr(args, f"candidate_{role}") for role in ROLES}
    variants = ["baseline", "candidate"] if any(candidates.values()) else ["baseline"]
    report = {
        "schema": 1,
        "status": "incomplete",
        "baseline": BASE,
        "harness": os.getenv("GITHUB_SHA"),
        "run_id": os.getenv("GITHUB_RUN_ID"),
        "run_attempt": os.getenv("GITHUB_RUN_ATTEMPT"),
        "runner_image": os.getenv("ImageVersion"),  # noqa: SIM112 - GitHub runner variable
        "kernel": platform.release(),
        "repeats": REPEATS,
        "ready_timeout_s": READY_SECONDS,
        "settle_s": SETTLE_SECONDS,
        "images": {v: dict.fromkeys(ROLES) for v in variants},
        "samples": [
            {"variant": variant, "repeat": n, "status": "not_run", **dict.fromkeys(METRICS)}
            for n in range(1, REPEATS + 1)
            for variant in (variants if n % 2 else variants[::-1])
        ],
    }
    save(report)
    try:
        if command("git", "-C", root, "rev-parse", "HEAD") != BASE:
            raise RuntimeError("wrong baseline revision")
        if docker("context", "inspect", "--format", "{{.Endpoints.docker.Host}}") != "unix:///var/run/docker.sock":
            raise RuntimeError("expected local Docker")
        report["docker"] = docker("version", "--format", "{{.Server.Version}}")
        with ExitStack() as builds:
            baseline = report["images"]["baseline"]
            for role, recipe in zip(ROLES, ("Dockerfile", "Dockerfile.worker"), strict=True):
                baseline[role] = build(builds, root, recipe, f"baseline-{role}")
                save(report)
            if "candidate" in variants:
                for role, recipe in candidates.items():
                    report["images"]["candidate"][role] = (
                        build(builds, Path.cwd(), recipe, f"candidate-{role}") if recipe else baseline[role]
                    )
                    save(report)
            for sample in report["samples"]:
                print(f"Measuring {sample['variant']} repeat {sample['repeat']}", flush=True)
                sample["status"] = "incomplete"
                save(report)
                try:
                    with ExitStack() as containers:
                        measure(containers, baseline["server"]["id"], report["images"][sample["variant"]], sample)
                    sample["status"] = "ok"
                except RuntimeError as exc:
                    sample["error"] = str(exc)
                finally:
                    save(report)
        if all(row["status"] == "ok" for row in report["samples"]):
            report["status"] = "ok"
    except RuntimeError as exc:
        report["error"] = str(exc)
    finally:
        save(report)
    return int(report["status"] != "ok")


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    sys.exit(main())

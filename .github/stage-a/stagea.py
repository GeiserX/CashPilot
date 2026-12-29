"""Shared pieces of the Stage A host test: Docker calls, the safety guard, the HTTP client, results.

Python 3.10+ standard library only. Every secret is made at run time and lives only in memory and in
a 0600 .env inside the run's own folder, which is removed at the end.
"""

from __future__ import annotations

import argparse
import collections
import http.cookiejar
import json
import os
import re
import secrets
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, Callable

HERE = Path(__file__).resolve().parent
#: Label on the Docker daemon that prepare-docker.sh sets. Only a throwaway daemon carries it.
THROWAWAY = "cashpilot.stage-a=throwaway"
RUN_LABEL = "cashpilot.stage_a.run"
#: Names the shipped compose files and the worker always use, so one daemon holds one install.
FIXED_CONTAINERS = {"cashpilot-ui", "cashpilot-worker", "cashpilot-socket-proxy", "cashpilot-migrate", "cashpilot-updater", "cashpilot-fence"}
FIXED_NETWORKS = {"cashpilot-owned", "cashpilot-isolated"}
FIXED_VOLUMES = {"cashpilot-docker-api-owned"}

OLD = os.environ.get("OLD_VERSION", "3.7.5")
NEW = os.environ.get("NEW_VERSION", "4.0.0")
ALPINE = "alpine:3.22"
#: What a server says while the key of a new worker is not confirmed yet: its own answer, and the worker's refusal.
STILL_JOINING = ("has not finished joining", "refused the key this server uses")
HARMLESS = "traefik/whoami:v1.11.0"


_hidden: set[str] = set()


def secret(prefix: str = "", size: int = 24) -> str:
    """A made-up login name, password or key. redact() keeps it out of every line we print."""
    value = prefix + secrets.token_urlsafe(size)
    _hidden.add(value)
    return value


def hide(*values: str) -> None:
    """Keep values that the program under test made up out of our lines too."""
    _hidden.update(v for v in values if len(v) >= 8)


def redact(text: str) -> str:
    """Logs can be public, so no login, key or token goes into them, made-up ones included."""
    for value in sorted(_hidden, key=len, reverse=True):
        text = text.replace(value, "***")
    text = re.sub(r"(?i)(setup token[^:]*: ?|bearer |(?:password|token|key|secret)['\"]?[=:] ?['\"]?)[^\s'\",}]+", r"\1***", text)
    # Anything else that looks random: long, with upper case, lower case and digits.
    return re.sub(r"[A-Za-z0-9_\-]{24,}", lambda m: "***" if all(re.search(p, m[0]) for p in ("[a-z]", "[A-Z]", "[0-9]")) else m[0], text)


def sh(*args: str, check: bool = True, timeout: float = 120, stdin: str | None = None) -> subprocess.CompletedProcess[str]:
    res = subprocess.run(args, text=True, capture_output=True, timeout=timeout, input=stdin)
    if check and res.returncode:
        raise RuntimeError(f"{' '.join(args[:4])}... exit {res.returncode}: {(res.stderr or res.stdout).strip()[-600:]}")
    return res


def docker(*args: str, **kw: Any) -> str:
    return sh("docker", *args, **kw).stdout.strip()


def inspect(name: str) -> dict[str, Any] | None:
    res = sh("docker", "inspect", "--type", "container", name, check=False)
    return json.loads(res.stdout)[0] if res.returncode == 0 else None


def wait_for(what: str, probe: Callable[[], Any], seconds: float, every: float = 1.0) -> Any:
    """Poll until probe() is truthy. A probe that raises counts as 'not yet'."""
    end, last = time.monotonic() + seconds, ""
    while time.monotonic() < end:
        try:
            value = probe()
            if value:
                return value
        except Exception as exc:  # noqa: BLE001 - kept for the timeout message
            last = f" (last error: {type(exc).__name__}: {str(exc)[:200]})"
        time.sleep(every)
    raise TimeoutError(f"{what}: not within {seconds:.0f} s{last}")


class Http:
    """One client. Cookies are kept, redirects are not followed, an error status is a value."""

    def __init__(self, base: str, bearer: str = "") -> None:
        self.base, self.bearer = base.rstrip("/"), bearer
        self.jar = http.cookiejar.CookieJar()

        class Stay(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *a: Any, **k: Any) -> None:
                return None

        self.opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}), urllib.request.HTTPCookieProcessor(self.jar), Stay()
        )

    def call(self, method: str, path: str, body: Any = None, form: dict[str, str] | None = None, timeout: float = 30) -> tuple[int, Any]:
        headers, data = {}, None
        if form is not None:
            data, headers["Content-Type"] = urllib.parse.urlencode(form).encode(), "application/x-www-form-urlencoded"
        elif body is not None:
            data, headers["Content-Type"] = json.dumps(body).encode(), "application/json"
        if self.bearer:
            headers["Authorization"] = f"Bearer {self.bearer}"
        req = urllib.request.Request(self.base + path, data=data, method=method, headers=headers)
        try:
            with self.opener.open(req, timeout=timeout) as resp:
                status, raw = resp.status, resp.read()
        except urllib.error.HTTPError as err:
            status, raw = err.code, err.read()
        try:
            return status, json.loads(raw)
        except ValueError:
            return status, raw.decode("utf-8", "replace")

    def ok(self, method: str, path: str, body: Any = None, **kw: Any) -> Any:
        status, value = self.call(method, path, body, **kw)
        if status >= 300:
            raise RuntimeError(f"{method} {path.split('?')[0]}: HTTP {status}: {str(value)[:300]}")
        return value


class DryRun(Exception):
    """The plan was shown; there is nothing to run and nothing to clean up."""


def server_version(http: Http, container: str) -> str:
    """The release a server says it is. 3.x has no route for it, only the value its image was built with."""
    status, value = http.call("GET", "/api/version")
    if status == 200:
        return str(value["version"])
    env = dict(e.split("=", 1) for e in (inspect(container) or {})["Config"]["Env"])
    return env.get("CASHPILOT_VERSION", "")


#: Requests that the socket proxy of 4.0 refuses on purpose while a part runs: a pattern, and why it is right.
#: Every other refusal makes the part red.
REFUSED_ON_PURPOSE = {
    r"^GET /containers/cashpilot-ui/json: owner policy denied access to container \(403\)$": "the worker sees only containers it made itself; the page then says how to update the server by hand",
    r"^GET /volumes/ID: owner policy denied access to volume \(403\)$": "`cashpilot check` looks at the unnamed volume of the fence's helper container when that is alive just then; it holds nothing, and the answer stays the same warning and exit code",
}


class SocketLog:
    """Everything the socket proxy says while a part runs. Compose throws a container's log away when it makes the
    container again, so this follows the log from each start."""

    def __init__(self, folder: Path) -> None:
        self.folder, self.followers = folder, []
        folder.mkdir()
        self.events = subprocess.Popen(["docker", "events", "--filter", "type=container", "--filter", "event=start", "--format", "{{json .Actor}}"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        for cid in docker("ps", "-q", "--no-trunc", "--filter", "name=cashpilot-socket-proxy$").split():
            self.follow(cid, docker("inspect", "-f", "{{.Config.Image}}", cid))
        self.thread = threading.Thread(target=self.watch, daemon=True)
        self.thread.start()

    def watch(self) -> None:
        for line in self.events.stdout or ():
            actor = json.loads(line)
            if actor["Attributes"].get("name", "").endswith("cashpilot-socket-proxy"):
                self.follow(actor["ID"], actor["Attributes"].get("image", ""))

    def follow(self, cid: str, image: str) -> None:
        # A container that starts again shows its whole log again, so its file starts again too.
        with (self.folder / f"{cid[:12]} {image.replace('/', '_')}").open("w") as out:
            self.followers.append(subprocess.Popen(["docker", "logs", "-f", cid], stdout=out, stderr=subprocess.STDOUT))

    def close(self) -> None:
        self.events.terminate()
        self.thread.join(5)
        for proc in self.followers:
            try:
                proc.wait(3)
            except subprocess.TimeoutExpired:
                proc.terminate()

    def read(self) -> tuple[int, collections.Counter[str], collections.Counter[str]]:
        """How many requests were let through, what the proxy under test refused, and what an older one refused."""
        allowed, refused, older = 0, collections.Counter(), collections.Counter()
        for file in self.folder.iterdir():
            mine = not re.search(r":3\.|-control$", file.name)
            for line in file.read_text(errors="replace").splitlines():
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if not isinstance(row, dict) or "decision" not in row:
                    continue
                if row["decision"] != "deny":
                    allowed += 1
                    continue
                # The worker asks whether a name is free, and the proxy says 404 without asking Docker: no refusal.
                if row.get("method") == "GET" and row.get("status") == 404 and "could not resolve" in str(row.get("reason")):
                    continue
                path = re.sub(r"[0-9a-f]{64}", "ID", str(row.get("path")))
                (refused if mine else older)[f"{row.get('method')} {path}: {row.get('reason')} ({row.get('status')})"] += 1
        return allowed, refused, older


class Run:
    """The checks of one part. Exit code 0 only if every check passed and at least one ran."""

    def __init__(self, part: str, description: str, breaks: dict[str, str], extra: Callable[[argparse.ArgumentParser], None] | None = None) -> None:
        parser = argparse.ArgumentParser(description=description)
        parser.add_argument("--dry-run", action="store_true", help="show the plan, touch nothing")
        parser.add_argument("--break", dest="broken", choices=sorted(breaks), help="spoil the test on purpose; the run must FAIL")
        parser.add_argument("--allow-live", action="store_true", help="run although CashPilot containers of someone else are in this Docker")
        parser.add_argument("--keep-stack", metavar="FILE", help="leave the install running and note it in FILE")
        parser.add_argument("--use-stack", metavar="FILE", help="take over the install noted in FILE")
        parser.add_argument("--report", metavar="FILE", help="write the results as JSON")
        if extra:
            extra(parser)
        self.args = parser.parse_args()
        self.part, self.breaks = part, breaks
        self.id = f"{part}{secrets.token_hex(3)}"
        self.results: list[dict[str, str]] = []
        self.cleanups: list[tuple[str, Callable[[], Any]]] = []
        self.started = time.monotonic()
        self.dir = Path()
        self.finished = False

    def begin(self, plan: list[str]) -> None:
        if self.args.dry_run:
            print(f"part {self.part}: would do, on DOCKER_HOST={os.environ.get('DOCKER_HOST', '(default)')}:")
            for line in plan:
                print(f"  - {line}")
            print("  deliberate faults: " + "; ".join(f"--break {k} must fail '{v}'" for k, v in self.breaks.items()))
            raise DryRun
        for tool in ("docker",):
            if not shutil.which(tool):
                sys.exit(f"{tool} not found")
        for sig in (signal.SIGTERM, signal.SIGHUP):
            signal.signal(sig, lambda *_: sys.exit(143))
        self.dir = Path(tempfile.mkdtemp(prefix=f"cp-stage-a-{self.id}-"))
        os.chmod(self.dir, 0o755 if os.geteuid() == 0 else 0o700)
        self.on_cleanup("folder", lambda: shutil.rmtree(self.dir, ignore_errors=True))
        self.socket_log = SocketLog(self.dir / "socket-log")
        self.on_cleanup("log of the socket proxy", self.refusals)

    def on_cleanup(self, name: str, action: Callable[[], Any]) -> None:
        self.cleanups.append((name, action))

    def refusals(self) -> None:
        """Runs after the install is gone, so the logs are complete."""
        self.socket_log.close()
        if not any(self.socket_log.folder.iterdir()):
            return
        allowed, refused, older = self.socket_log.read()
        for what, number in older.items():
            self.note(f"an older socket proxy refused {number} x {what}")
        bad = []
        for what, number in refused.items():
            why = next((reason for pattern, reason in REFUSED_ON_PURPOSE.items() if re.search(pattern, what)), None)
            self.note(f"the socket proxy refused {number} x {what}" + (f" [on purpose: {why}]" if why else ""))
            if not why:
                bad.append(f"{number} x {what}")
        if not self.args.broken:
            self.check("the socket proxy refused nothing unexpected", allowed and not bad, "; ".join(bad) or f"{allowed} requests let through")

    def note(self, text: str) -> None:
        text = redact(text)
        print(f"[{self.part} {time.monotonic() - self.started:5.0f}s] {text}", flush=True)

    def record(self, status: str, name: str, detail: str) -> None:
        detail = redact(str(detail))
        self.results.append({"status": status, "name": name, "detail": detail})
        self.note(f"{status:<10} {name}{': ' + detail if detail else ''}")

    def check(self, name: str, good: Any, detail: str = "") -> bool:
        self.record("PASS" if good else "FAIL", name, str(detail)[:400])
        return bool(good)

    def attempt(self, name: str, action: Callable[[], Any]) -> Any:
        """Run a step that is itself a check: an exception is a FAIL, a value or None a PASS."""
        try:
            value = action()
        except Exception as exc:  # noqa: BLE001
            self.record("FAIL", name, f"{type(exc).__name__}: {str(exc)[:350]}")
            return None
        self.record("PASS", name, value if isinstance(value, str) else "")
        return True if value is None else value

    def not_tested(self, name: str, why: str) -> None:
        self.record("NOT TESTED", name, why)

    def keep_logs(self) -> None:
        """After a red check: the logs of the install, before it goes. Only where STAGE_A_KEEP_LOGS names a folder,
        because they are not masked."""
        folder = os.environ.get("STAGE_A_KEEP_LOGS")
        if not folder or not any(r["status"] == "FAIL" for r in self.results):
            return
        place = Path(folder) / f"{self.id}-{self.args.broken or 'good'}"
        place.mkdir(parents=True)
        (place / "results").write_text("".join(f"{r['status']} {r['name']}: {r['detail']}\n" for r in self.results))
        (place / "containers").write_text(sh("docker", "ps", "-a", "--no-trunc", check=False).stdout + Path("/proc/loadavg").read_text())
        for name in ("cashpilot-ui", "cashpilot-worker", "cashpilot-socket-proxy", "cashpilot-updater"):
            got = sh("docker", "logs", "-t", name, check=False)
            (place / name).write_text(got.stdout + got.stderr)
            (place / f"{name}.json").write_text(sh("docker", "inspect", name, check=False).stdout)
        self.note(f"logs kept in {place}")

    def main(self, body: Callable[["Run"], None]) -> None:
        code = 1
        if self.args.dry_run:
            try:
                body(self)
            except DryRun:
                sys.exit(0)
            sys.exit("the part did not stop at its plan")
        try:
            body(self)
            self.finished = True
        except KeyboardInterrupt:
            self.record("FAIL", "run", "interrupted")
        except Exception as exc:  # noqa: BLE001
            self.record("FAIL", "run finished", f"{type(exc).__name__}: {str(exc)[:500]}")
        finally:
            self.keep_logs()
            for name, action in reversed(self.cleanups):
                try:
                    action()
                except Exception as exc:  # noqa: BLE001
                    self.record("FAIL", f"cleanup of {name}", str(exc)[:300])
            count = {s: sum(r["status"] == s for r in self.results) for s in ("PASS", "FAIL", "NOT TESTED")}
            good = self.finished and count["PASS"] > 0 and count["FAIL"] == 0
            seconds = int(time.monotonic() - self.started)
            failed = [r["name"] for r in self.results if r["status"] == "FAIL"]
            if self.args.broken:
                # The fault must turn exactly the check red that watches it, not just something.
                want = self.breaks[self.args.broken]
                proved = want in failed and not any(name.startswith("control: ") for name in failed)
                print(f"RESULT {self.part} --break {self.args.broken}: {'PASS (went red as it must)' if proved else 'FAIL (the fault was not noticed)'} in {seconds} s")
                code = 0 if proved else 1
            else:
                print(f"RESULT {self.part}: {'PASS' if good else 'FAIL'} in {seconds} s, {count['PASS']} passed, {count['FAIL']} failed, {count['NOT TESTED']} not tested")
                code = 0 if good else 1
            if self.args.report:
                Path(self.args.report).write_text(
                    json.dumps({"part": self.part, "ok": code == 0, "broken": self.args.broken, "seconds": seconds, "old": OLD, "new": NEW, "results": self.results}, indent=1)
                )
        sys.exit(code)


def daemon_is_throwaway() -> bool:
    return THROWAWAY in json.loads(docker("info", "--format", "{{json .Labels}}") or "[]")


def cashpilot_objects(include_test_runs: bool = False) -> list[str]:
    """Every CashPilot container, volume and network in this Docker that no Stage A run made."""
    found = []
    ids = docker("ps", "-aq").split()
    for c in json.loads(docker("inspect", *ids)) if ids else []:
        name, labels = c["Name"].lstrip("/"), c["Config"].get("Labels") or {}
        if RUN_LABEL in labels and not include_test_runs:
            continue
        if name in FIXED_CONTAINERS or any(k.startswith("cashpilot.") for k in labels) or re.search(r"(^|/)cashpilot(-worker|-socket-proxy)?[:@]", c["Config"]["Image"]):
            found.append(f"container {name}")
    found += [f"network {n}" for n in docker("network", "ls", "--format", "{{.Name}}").split() if n in FIXED_NETWORKS]
    found += [f"volume {v}" for v in docker("volume", "ls", "--format", "{{.Name}}").split() if v in FIXED_VOLUMES]
    return found


def guard(run: Run, fixed_names: bool) -> None:
    """Refuse a Docker with a CashPilot of somebody else in it."""
    found = cashpilot_objects()
    if not found:
        return
    text = ", ".join(found[:8]) + (f" and {len(found) - 8} more" if len(found) > 8 else "")
    if fixed_names:
        raise RuntimeError(f"refused: this part needs the fixed CashPilot names, and this Docker already has {text}. No flag allows this; use another Docker.")
    if not (daemon_is_throwaway() or run.args.allow_live):
        raise RuntimeError(f"refused: this Docker has {text}. Use a throwaway Docker, or --allow-live if you mean it.")


def shipped_compose(version: str, name: str = "docker-compose.yml") -> str:
    """The compose file a user gets for this release, with the tags the release job writes into it."""
    folder = Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets"))
    if version.startswith("3."):
        return (folder / f"v{version}" / name).read_text()
    series = ".".join(version.split(".")[:2])
    text = (folder / "new" / name).read_text()
    return re.sub(r"(image: drumsergio/cashpilot[a-z-]*):[0-9][0-9.]*", rf"\g<1>:{series}", text)


def page_block(mark: str) -> str:
    """The one shell block of docs/backup-restore.md with this text in it."""
    page = (Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets")) / "new" / "backup-restore.md").read_text()
    hits = [b for b in re.findall(r"^```bash\n(.*?)^```", page, re.M | re.S) if mark in b]
    if len(hits) != 1:
        raise RuntimeError(f"{len(hits)} blocks on the page with {mark}")
    return hits[0]


def put_back_block() -> str:
    """The block "To put the old data back" of docs/backup-restore.md."""
    page = (Path(os.environ.get("STAGE_A_ASSETS", HERE / "assets")) / "new" / "backup-restore.md").read_text()
    hits = re.findall(r"To put the old data back(?:(?!```)[\s\S])*```bash\n([\s\S]*?)^```", page, re.M)
    if len(hits) != 1:
        raise RuntimeError(f"{len(hits)} blocks to put the old data back on the page")
    return hits[0]


class Stack:
    """One install from a shipped compose file, under its own project name, folder and host ports."""

    def __init__(self, run: Run, version: str, compose: str | None = None, folder: Path | None = None, state: dict[str, Any] | None = None) -> None:
        self.run = run
        if state:
            self.project, self.dir, self.port, self.env = state["project"], Path(state["dir"]), state["port"], state["env"]
            self.password, self.user = state["password"], state["user"]
            _hidden.update([self.password, self.user, *(v for k, v in self.env.items() if k.endswith(("KEY", "TOKEN")))])
        else:
            self.project = f"cpstagea{run.id}"
            self.dir = folder or run.dir / "install"
            self.port = int(os.environ.get("STAGE_A_PORT", "18180"))
            self.user, self.password = secret("owner-", 6), secret()
            self.env = {
                "CASHPILOT_UI_PORT": str(self.port),
                "CASHPILOT_FLEET_PORT": str(self.port + 263),
                "CASHPILOT_API_KEY": secret(size=32),
                "CASHPILOT_ADMIN_API_KEY": secret(size=32),
                "CASHPILOT_READONLY_API_KEY": secret(size=32),
                "CASHPILOT_METRICS_ENABLED": "true",
                "CASHPILOT_METRICS_TOKEN": secret(size=32),
                "CASHPILOT_COMPOSE_DIR": str(self.dir),
            }
            self.dir.mkdir(parents=True)
            self.write(compose or shipped_compose(version))
        self.http = Http(f"http://127.0.0.1:{self.port}")
        self.admin = Http(self.http.base, self.env["CASHPILOT_ADMIN_API_KEY"])
        run.on_cleanup("install", self.remove)

    def save(self, path: str) -> None:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as fh:
            json.dump({"project": self.project, "dir": str(self.dir), "port": self.port, "env": self.env, "password": self.password, "user": self.user}, fh)

    def write(self, compose: str) -> None:
        (self.dir / "docker-compose.yml").write_text(compose)
        env = self.dir / ".env"
        env.touch(mode=0o600)
        env.write_text("".join(f"{k}={v}\n" for k, v in self.env.items()))

    def compose(self, *args: str, check: bool = True, timeout: float = 420) -> subprocess.CompletedProcess[str]:
        return sh("docker", "compose", "-p", self.project, "--project-directory", str(self.dir), "-f", str(self.dir / "docker-compose.yml"), *args, check=check, timeout=timeout)

    def up(self) -> None:
        self.compose("up", "-d")

    def wait_healthy(self, seconds: float = 90) -> str:
        wait_for("/api/health of the server", lambda: self.http.call("GET", "/api/health")[0] == 200, seconds)
        return server_version(self.http, "cashpilot-ui")

    def setup_token(self) -> str:
        logs = sh("docker", "logs", "cashpilot-ui")
        found = re.findall(r"(?i)setup token to create the owner account: (\S+)", logs.stdout + logs.stderr)
        if not found:
            raise RuntimeError("no setup token in the server log")
        return found[-1]

    def register_owner(self) -> None:
        token = wait_for("setup token in the log", self.setup_token, 30)
        status, value = self.http.call("POST", "/register", form={"username": self.user, "password": self.password, "password_confirm": self.password, "setup_token": token})
        if status not in (200, 302, 303) or not len(self.http.jar):
            raise RuntimeError(f"HTTP {status}, no session: {str(value)[:200]}")

    def login(self) -> None:
        self.http.jar.clear()
        status, _ = self.http.call("POST", "/login", form={"username": self.user, "password": self.password})
        if status not in (302, 303) or not len(self.http.jar):
            raise RuntimeError(f"HTTP {status}, no session cookie")

    def worker(self, seconds: float = 150) -> dict[str, Any]:
        def online() -> Any:
            return next((w for w in self.http.ok("GET", "/api/workers") if w.get("status") == "online"), None)

        return wait_for("worker online", online, seconds, 2)

    def address_known(self, seconds: float = 90) -> None:
        """Wait until the server has the address of the worker that runs now. Only a heartbeat tells it,
        so after a worker was made again the old address can stay for up to a minute, shown as online."""
        def known() -> bool:
            nets = (inspect("cashpilot-worker") or {}).get("NetworkSettings", {}).get("Networks", {}).values()
            mine = {net["IPAddress"] for net in nets if net.get("IPAddress")}
            return any(urllib.parse.urlsplit(w.get("url") or "").hostname in mine for w in self.admin.ok("GET", "/api/workers"))

        wait_for("the server has the worker's new address", known, seconds)

    def add_custom(self, name: str, image: str, command: str = "") -> str:
        return self.http.ok("POST", "/api/custom-services", {"name": name, "image": image, "command": command, "mem_limit": "64m"})["slug"]

    def joined(self, method: str, path: str, body: Any = None, seconds: float = 15) -> Any:
        """The first command after a worker joined. It is refused until the worker's own key is confirmed, which
        its next heartbeat does at once. So ask again for a short time, and say how long it took."""
        began = time.monotonic()
        while True:
            status, value = self.http.call(method, path, body, timeout=300)
            took = time.monotonic() - began
            if status != 503 or not any(t in str(value) for t in STILL_JOINING) or took > seconds:
                break
            time.sleep(0.2)
        if took > 0.2 and status < 300:
            self.run.note(f"first command after the worker joined: refused with HTTP 503 at first, taken after {took:.1f} s")
        if status >= 300:
            raise RuntimeError(f"{method} {path}: HTTP {status} after {took:.1f} s: {str(value)[:300]}")
        return value

    def deploy(self, slug: str) -> dict[str, Any]:
        self.joined("POST", f"/api/deploy/{slug}", {})
        return wait_for(f"container cashpilot-{slug} running", lambda: (c := inspect(f"cashpilot-{slug}")) and c["State"]["Running"] and c, 60)

    def service(self, method: str, slug: str, action: str = "") -> Any:
        return self.http.ok(method, f"/api/services/{slug}" + (f"/{action}" if action else ""), timeout=120)

    def remove(self) -> None:
        """Remove this install and the earners and network its worker made. Nothing else can match:
        guard() proved that no such name existed when the run began."""
        self.compose("down", "-v", "--remove-orphans", "--timeout", "10", check=False)
        mine = docker("ps", "-aq", "--filter", "label=cashpilot.managed").split()
        mine += [n for n in FIXED_CONTAINERS if inspect(n)]
        for cid in mine:
            c = inspect(cid)
            if c and RUN_LABEL not in (c["Config"].get("Labels") or {}):
                docker("rm", "-f", "-v", c["Id"], check=False)
        for vol in docker("volume", "ls", "--format", "{{.Name}}").split():
            if vol in FIXED_VOLUMES or vol.startswith(("cashpilot-custom-", f"{self.project}_")):
                docker("volume", "rm", "-f", vol, check=False)
        for net in FIXED_NETWORKS:
            docker("network", "rm", net, check=False)
        shutil.rmtree(self.dir, ignore_errors=True)
        left = cashpilot_objects()
        if left:
            raise RuntimeError("still there: " + ", ".join(left))


def open_stack(run: Run, version: str = NEW) -> Stack:
    """A ready install with an owner: the one from --use-stack, or a new one."""
    if run.args.use_stack:
        path = Path(run.args.use_stack)
        stack = Stack(run, version, state=json.loads(path.read_text()))
        path.unlink()
        stack.login()
        return stack
    guard(run, fixed_names=True)
    stack = Stack(run, version)
    stack.up()
    stack.wait_healthy()
    stack.register_owner()
    stack.worker()
    return stack


def close_stack(run: Run, stack: Stack) -> None:
    """Hand the install to the next part if --keep-stack says so; the run no longer removes it."""
    if run.args.keep_stack and not run.args.broken:
        stack.save(run.args.keep_stack)
        run.cleanups = [c for c in run.cleanups if c[0] not in ("install", "folder")]


def lifecycle(run: Run, stack: Stack, label: str = "", image: str = HARMLESS) -> None:
    """Deploy one harmless container through the dashboard, then stop, start, restart and remove it."""
    p = f"{label}: " if label else ""
    slug = stack.add_custom(f"Stage {run.id}", image)
    name = f"cashpilot-{slug}"
    if not run.attempt(p + "deploy", lambda: stack.deploy(slug) and f"{name} runs {image}"):
        return
    first = inspect(name) or {}
    host = first["HostConfig"]
    run.check(p + "earner is locked down", "ALL" in (host["CapDrop"] or []) and any("no-new-privileges" in s for s in host["SecurityOpt"] or []) and not host["Privileged"], f"network {host['NetworkMode']}")
    state = lambda want: wait_for(f"running={want}", lambda: (c := inspect(name)) and c["State"]["Running"] is want, 30)  # noqa: E731
    run.attempt(p + "stop", lambda: (stack.service("POST", slug, "stop"), state(False)) and None)
    run.attempt(p + "start", lambda: (stack.service("POST", slug, "start"), state(True)) and None)
    before = (inspect(name) or {}).get("State", {}).get("StartedAt")
    run.attempt(p + "restart", lambda: (stack.service("POST", slug, "restart"), wait_for("new start time", lambda: (c := inspect(name)) and c["State"]["Running"] and c["State"]["StartedAt"] != before, 40)) and None)
    run.attempt(p + "logs", lambda: f"{len(stack.service('GET', slug, 'logs')['logs'])} characters")
    run.attempt(p + "remove", lambda: (stack.service("DELETE", slug), wait_for("container gone", lambda: inspect(name) is None, 30)) and None)

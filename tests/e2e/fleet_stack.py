"""The shipped docker-compose.yml with images built from given programs, for end-to-end checks.

Needs Docker with the compose plugin, a C compiler, and a folder with the Linux programs
cashpilot-server, cashpilot-worker and cashpilot-socket-proxy. Python's standard library only.

Use a throwaway Docker host: a CashPilotClub worker manages every container with its label, so
`Stack` refuses to start where one exists already. It removes what it made, also after an error.
"""

from __future__ import annotations

import http.cookiejar
import json
import re
import secrets
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PACKAGING = ROOT / "rust/packaging/docker"
COMPOSE = ROOT / "docker-compose.yml"
OWNED = "label=cashpilot.deployed-by=worker"
IMAGES = {role: f"cashpilot-e2e-{role}:local" for role in ("worker", "server", "socket-proxy")}
# The volumes and the network that docker-compose.yml names itself.
FIXED = {"volume": "cashpilot-docker-api-owned", "network": "cashpilot-owned"}
LISTS = {"container": ("ps", "--all"), "volume": ("volume", "ls"), "network": ("network", "ls")}


class Failed(Exception):
    """A step went wrong. The text says which one and why."""


def run(*command: object, check: bool = True, **options) -> str:
    """Run a command and give its output. Its error text goes into the failure."""
    words = [str(word) for word in command]
    done = subprocess.run(words, capture_output=True, text=True, **options)
    if check and done.returncode:
        text = " ".join(words)
        text = text if len(text) < 160 else f"{text[:60]} ... {text[-90:]}"
        raise Failed(f"`{text}` exited {done.returncode}: {done.stderr.strip()[-1500:]}")
    return done.stdout


def docker(*command: object, **options) -> str:
    return run("docker", *command, **options)


def wait(test, seconds: float):
    """Call `test` until it gives something, and give that, or None when the time is over."""
    end = time.monotonic() + seconds
    while True:
        found = test()
        if found or time.monotonic() > end:
            return found or None
        time.sleep(1)


def build_images(programs: Path) -> None:
    """Build the three images the way the release does, without the files of the new web app."""
    for role in IMAGES:
        if not (programs / f"cashpilot-{role}").is_file():
            raise Failed(f"{programs} has no cashpilot-{role}")
    with tempfile.TemporaryDirectory() as folder:
        for role, image in IMAGES.items():
            stage = Path(folder, role)
            stage.mkdir()
            shutil.copy(PACKAGING / ("Dockerfile" if role == "server" else f"Dockerfile.{role}"), stage / "Dockerfile")
            shutil.copy(programs / f"cashpilot-{role}", stage)
            (stage / f"cashpilot-{role}").chmod(0o755)  # A downloaded artifact loses this.
            if role == "socket-proxy":
                # The worker of the same build writes the rules of the proxy.
                command = ("--entrypoint", "/app/cashpilot-worker", IMAGES["worker"], "policy", "render")
                policy = docker("create", *command, "--out", "/tmp/policy").strip()
                try:
                    docker("start", "--attach", policy)
                    docker("cp", f"{policy}:/tmp/policy/.", stage)
                finally:
                    docker("rm", "--force", "--volumes", policy)
            else:
                for name in ("probe.sh", "entrypoint.sh", "cashpilot-cli.sh", "compat-python.sh"):
                    shutil.copy(PACKAGING / name, stage)
            if role == "worker":
                shim = programs / "cashpilot-env"
                if shim.is_file():
                    shutil.copy(shim, stage)
                else:
                    run("gcc", "-static", "-Os", "-s", "-o", stage / "cashpilot-env", ROOT / "app/shim/cashpilot-env.c")
            if role == "server":
                shutil.copytree(ROOT / "services", stage / "services")
                (stage / "scripts").mkdir()
                for name in ("cashpilot-gvisor", "cashpilot-vm"):
                    shutil.copy(ROOT / "scripts" / name, stage / "scripts")
                for name in ("i18n", "static"):
                    shutil.copytree(ROOT / "app" / name, stage / "app" / name)
                shutil.copy(ROOT / "app/themes.json", stage / "app")
                for name in ("dist-csr", "dist-hydrate"):
                    (stage / "web" / name).mkdir(parents=True)
                    (stage / "web" / name / "not-built-for-this-check").touch()
            docker("build", "--quiet", "--build-arg", "CASHPILOT_VERSION=0.0.0-e2e", "--tag", image, stage)


class Stack:
    """A server, the socket proxy and some workers. Use it in a `with` block.

    `workers` maps the number of each worker to its name. Number 1 is the worker of
    docker-compose.yml, and the others are copies of it with a data volume of their own.
    """

    ui_url, fleet_url = "http://cashpilot-ui:8080", "https://cashpilot-ui:8443"

    def __init__(self, programs: Path, workers: dict[int, str], isolation: str = "off"):
        self.programs, self.workers, self.isolation = programs, workers, isolation
        self.containers = {"ui": "cashpilot-ui"}
        self.containers |= {n: "cashpilot-worker" + (f"-{n}" if n > 1 else "") for n in workers}
        self.worker_env: dict[int, dict[str, str]] = {n: {} for n in workers}
        # The image of each role. fleet_mixed.py puts released ones in their place.
        self.images = dict(IMAGES)
        self.extra: list[str] = []
        self.folder = None

    def __enter__(self) -> Stack:
        names = {*self.containers.values(), "cashpilot-socket-proxy"}
        there = [name for name in docker("ps", "--all", "--format", "{{.Names}}").split() if name in names]
        for kind, listing in LISTS.items():
            # Everything with this label is removed at the end, so none may be there before.
            there += docker(*listing, "--quiet", "--filter", OWNED).split()
            if kind in FIXED and FIXED[kind] in docker(*listing, "--format", "{{.Name}}").split():
                there.append(FIXED[kind])
        if there:
            raise Failed(
                f"this Docker host has a CashPilotClub install ({', '.join(sorted(set(there)))}); use a throwaway host"
            )
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            self.port = free.getsockname()[1]
        self.ui = f"http://127.0.0.1:{self.port}"
        self.folder = Path(tempfile.mkdtemp(prefix="cashpilot-e2e."))
        self.project = f"cashpilot-e2e-{secrets.token_hex(4)}"
        try:
            build_images(self.programs)
        except BaseException:
            self.__exit__()
            raise
        return self

    def __exit__(self, *_) -> None:
        """Remove everything this stack made. The base images stay in Docker's cache."""
        if self.folder is None:
            return
        if (self.folder / "stack.json").exists():
            self._compose("down", "--volumes", "--remove-orphans", "--timeout", "5", check=False)
        for name in self.extra:
            docker("rm", "--force", "--volumes", name, check=False)
        # Nothing with this label was there before, so all of it is from these workers.
        for kind, listing in LISTS.items():
            for item in docker(*listing, "--quiet", "--filter", OWNED, check=False).split():
                docker(kind, "rm", "--force", item, check=False)
        docker("image", "rm", "--force", *IMAGES.values(), check=False)
        shutil.rmtree(self.folder)
        left = docker("ps", "--all", "--quiet", "--filter", OWNED, check=False).split()
        if left:
            print(f"::warning::could not remove the containers {' '.join(left)}", flush=True)

    def _compose(self, *command: object, check: bool = True) -> None:
        """Run Compose with docker-compose.yml and, over it, the images and workers of this stack."""
        services = {
            "cashpilot-ui": {"image": self.images["server"], "environment": {"CASHPILOT_UPDATE_CHECK": "false"}},
            "cashpilot-socket-proxy": {"image": self.images["socket-proxy"]},
        }
        volumes = {}
        for number, name in self.workers.items():
            settings = {
                "CASHPILOT_WORKER_NAME": name,
                "CASHPILOT_EGRESS_DETECT": "off",
                "CASHPILOT_ISOLATION": self.isolation,
                "CASHPILOT_HELPER_IMAGE": self.images["worker"],
            }
            service = {"image": self.images["worker"], "environment": settings | self.worker_env[number]}
            if number > 1:
                service["extends"] = {"file": str(COMPOSE), "service": "cashpilot-worker"}
                service["container_name"] = self.containers[number]
                service["volumes"] = [f"data-{number}:/data"]
                volumes[f"data-{number}"] = {"labels": {"cashpilot.deployed-by": "worker"}}
            services[self.containers[number]] = service
        for service in services.values():
            service["pull_policy"] = "never"
        # JSON is YAML, so this needs no YAML library.
        over = self.folder / "stack.json"
        over.write_text(json.dumps({"services": services, "volumes": volumes}))
        ports = self.folder / "ports.env"
        ports.write_text(f"CASHPILOT_BIND_ADDR=127.0.0.1\nCASHPILOT_UI_PORT={self.port}\n")
        where = ("--project-name", self.project, "--project-directory", self.folder, "--env-file", ports)
        docker("compose", *where, "--file", COMPOSE, "--file", over, *command, check=check)

    def up(self, *who) -> None:
        """Start these containers ("ui", 1) and what they depend on, or everything."""
        self._compose("up", "--detach", *(self.containers[one] for one in who))

    def change(self, number: int, settings: dict[str, str]) -> None:
        """Give a worker these extra settings and recreate its container, as an owner does."""
        self.worker_env[number] = settings
        self._compose("up", "--detach", "--no-deps", self.containers[number])

    def use(self, who, images: dict[str, str]) -> None:
        """Take these images and recreate only this container, as an update of one of them does."""
        self.images |= images
        self._compose("up", "--detach", "--no-deps", self.containers.get(who, who))

    def start(self, who) -> None:
        docker("start", self.containers[who])

    def stop(self, who) -> None:
        docker("stop", self.containers[who])

    def restart(self, who) -> None:
        docker("restart", self.containers[who])

    def logs(self, who) -> str:
        command = ["docker", "logs", self.containers[who]]
        return subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True).stdout

    def inside(self, who, *command: object, check: bool = True) -> str:
        return docker("exec", self.containers[who], *command, check=check)

    def healthy(self, who) -> bool:
        return docker("inspect", self.containers[who], "--format", "{{.State.Health.Status}}").strip() == "healthy"

    def worker_url(self, number: int) -> str:
        return f"http://{self.containers[number]}:8081"

    def plain_http(self, sender: int, url: str, method: str = "GET", with_key: bool = False, body: str = "") -> int:
        """The status of one plain HTTP request from inside a worker's container, or 0.

        With `with_key` it carries the sender's own worker key, which never leaves the container.
        """
        host, _, path = url.removeprefix("http://").partition("/")
        script = r"""
            [ "$5" = 1 ] && key="Authorization: Bearer $(cat /data/.worker_key)"$'\r\n'
            exec 3<>"/dev/tcp/$1/$2" || exit 7
            printf '%s /%s HTTP/1.1\r\nHost: %s\r\nConnection: close\r\nContent-Type: application/json\r\n' "$4" "$3" "$1" >&3
            printf '%sContent-Length: %s\r\n\r\n%s' "$key" "${#6}" "$6" >&3
            timeout 10 cat <&3"""
        words = (*host.split(":"), path, method, int(with_key), body)
        answer = re.match(r"HTTP/1\.1 (\d+)", self.inside(sender, "bash", "-c", script, "-", *words, check=False))
        return int(answer[1]) if answer else 0

    def run_beside(self, name: str, *options: object) -> None:
        """Start another container that goes away with this stack."""
        if name in docker("ps", "--all", "--format", "{{.Names}}").split():
            raise Failed(f"this Docker host already has a container {name}; use a throwaway host")
        self.extra.append(name)
        docker("run", "--detach", "--name", name, *options)


class Page:
    """The dashboard, used the way a browser uses it: with a session cookie."""

    def __init__(self, base: str):
        self.base = base
        cookies = urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar())
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), cookies)

    def _send(self, path: str, data: bytes | None, kind: str) -> tuple[int, str]:
        request = urllib.request.Request(self.base + path, data, {"Content-Type": kind} if kind else {})
        try:
            with self.opener.open(request, timeout=30) as answer:
                return answer.status, answer.read().decode(errors="replace")
        except urllib.error.HTTPError as error:
            return error.code, error.read().decode(errors="replace")
        except OSError as error:
            return 0, str(error)

    def get(self, path: str) -> tuple[int, str]:
        return self._send(path, None, "")

    def post(self, path: str, data: dict) -> tuple[int, str]:
        return self._send(path, json.dumps(data).encode(), "application/json")

    def sign_up(self, log) -> None:
        """Make the owner's account with the setup token from the server's log."""
        token = wait(lambda: re.search(r"(?i)setup token[^:\n]*: (\S+)", log()), 90)
        if not token:
            raise Failed("the server did not log its setup token within 90 seconds")
        if not wait(lambda: self.get("/login")[0], 60):
            raise Failed("the server's page does not answer")
        password = secrets.token_hex(12)
        self.owner = {"username": "owner", "password": password}
        self._form("/register", self.owner | {"password_confirm": password, "setup_token": token[1]})

    def sign_in(self) -> None:
        """Sign in with the account from sign_up, as in a new browser window."""
        if not wait(lambda: self.get("/login")[0], 90):
            raise Failed("the server's page does not answer")
        next(h.cookiejar for h in self.opener.handlers if hasattr(h, "cookiejar")).clear()
        self._form("/login", self.owner)

    def _form(self, path: str, form: dict[str, str]) -> None:
        code, text = self._send(path, urllib.parse.urlencode(form).encode(), "application/x-www-form-urlencoded")
        if code != 200 or self.get("/api/workers")[0] != 200:
            raise Failed(f"{path} did not sign the owner in: {code} {text[:300]}")

    def workers(self) -> dict[str, dict]:
        """The workers by name. Empty while the server does not answer."""
        code, text = self.get("/api/workers")
        return {worker["name"]: worker for worker in json.loads(text)} if code == 200 else {}

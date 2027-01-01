#!/usr/bin/env python3
"""The live view of a managed browser, with a real server, worker, fence and Chrome.

    tests/e2e/browser_view.py <folder with the Linux programs> <image of the browser> <folder for the result>

It starts the shipped docker-compose.yml, adds a browser in the dashboard as an owner does, and
opens it, uses it and takes its worker away. Every guard stays as shipped. No provider account
and no sign-in: the browser opens example.com.

fleet_stack.py says what it needs. This needs Playwright too, and a Google Chrome for it.
The last folder gets RESULT.md, screenshots, the logs and the rules of the fence. Exit 0: every
point was seen. It takes about 22 minutes, 15 of them for a view that nobody uses.
--skip-idle leaves those 15 out and says so in the result.
"""

from __future__ import annotations

import argparse
import contextlib
import http.server
import json
import re
import secrets
import socket
import subprocess
import sys
import threading
import time
from collections.abc import Callable
from pathlib import Path

from fleet_stack import IMAGES, Failed, Stack, docker
from playwright.sync_api import Page, sync_playwright

# A worker takes the browser image of its own version, and fleet_stack.py builds this one.
BROWSER_IMAGE = "drumsergio/cashpilot-browser-chrome:0.0.0-e2e"
STOP_LIMIT = 10
IDLE_MINUTES = 15
WORKER, UI = "cashpilot-worker", "cashpilot-ui"
POST = "async p => { const r = await fetch(p, {method: 'POST'}); return [r.status, await r.json()] }"
SOCKET = """u => new Promise(done => { const s = new WebSocket(u);
  s.onopen = () => { s.close(); done('open') }; s.onerror = () => done('refused') })"""

POINTS = """(() => { const c = document.querySelector('#cpb-screen canvas');
  return c.getContext('2d').getImageData(0, 0, c.width, c.height).data })()"""
REMEMBER = f"() => {{ window.seenBefore = {POINTS} }}"
CHANGED = f"""() => {{ const now = {POINTS}, old = window.seenBefore; let n = 0;
  if (now.length !== old.length) return 1;
  for (let i = 0; i < now.length; i += 4)
    if (Math.abs(now[i] - old[i]) + Math.abs(now[i + 1] - old[i + 1]) + Math.abs(now[i + 2] - old[i + 2]) > 24) n += 1;
  return n * 4 / now.length }}"""


def ask(*command: str) -> tuple[int, str]:
    """Docker's exit code and answer, for a question whose answer may be no."""
    done = subprocess.run(["docker", *command], capture_output=True, text=True, timeout=90)
    return done.returncode, (done.stdout + done.stderr).strip()


def until(look: Callable[[], object], seconds: float, every: float = 1.0):
    """The first true answer of `look`, or None. An error while something restarts is a no."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        with contextlib.suppress(Exception):
            if found := look():
                return found
        time.sleep(every)
    return None


def addresses(container: str) -> list[str]:
    return ask("inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}", container)[1].split()


def gateways(network: str) -> list[str]:
    return ask("network", "inspect", "-f", "{{range .IPAM.Config}}{{.Gateway}} {{end}}", network)[1].split()


def host_address() -> str:
    """This host's own address on its network. Connecting a UDP socket sends nothing."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        probe.connect(("192.0.2.1", 9))
        return probe.getsockname()[0]


class Live:
    def __init__(self, stack: Stack, out: Path, skip_idle: bool) -> None:
        self.stack, self.out, self.skip_idle = stack, out, skip_idle
        self.rows: list[tuple[str, str, str]] = []
        self.began = time.monotonic()
        self.password = secrets.token_hex(12)
        self.worker = 0
        self.browser = self.container = ""

    # --- what was seen ---------------------------------------------------------------------

    def say(self, text: str) -> None:
        print(f"[{time.monotonic() - self.began:6.1f}] {text}", flush=True)

    def point(self, what: str, ok: object, detail: str = "") -> bool:
        self.rows.append((what, "seen" if ok else "NOT SEEN", detail))
        self.say(f"{'seen    ' if ok else 'NOT SEEN'} {what} | {detail}")
        return bool(ok)

    def step(self, what: str, run: Callable[[], None]) -> None:
        """One step must not hide the next ones."""
        try:
            run()
        except Failed:
            raise
        except Exception as err:
            self.point(what, False, f"the check stopped: {str(err).splitlines()[0][:300]}")

    def shot(self, page: Page, name: str) -> None:
        page.screenshot(path=str(self.out / f"{name}.png"))

    def report(self) -> int:
        lines = ["| What | Result | Detail |", "|---|---|---|"]
        lines += [
            "| " + " | ".join(cell.replace("|", "/").replace("\n", " ") for cell in row) + " |" for row in self.rows
        ]
        (self.out / "RESULT.md").write_text("\n".join(lines) + "\n")
        print("\n".join(lines))
        return int(not self.rows or any(result == "NOT SEEN" for _, result, _ in self.rows))

    def keep_logs(self) -> None:
        names = ask("ps", "--all", "--format", "{{.Names}}")[1].split()
        for name in names:
            if name.startswith("cashpilot-"):
                (self.out / f"{name}.log").write_text(ask("logs", name)[1] + "\n")

    # --- people ----------------------------------------------------------------------------

    def person(self, chrome) -> Page:
        context = chrome.new_context(viewport={"width": 1280, "height": 860}, color_scheme="dark")
        context.add_cookies([{"name": "cp-lang", "value": "en", "url": self.stack.ui}])
        page = context.new_page()
        page.set_default_timeout(20000)
        return page

    def send(self, page: Page, path: str, **form: str) -> None:
        answer = page.request.post(self.stack.ui + path, form=form, headers={"Origin": self.stack.ui}, max_redirects=0)
        if answer.status != 303:
            raise Failed(f"POST {path} for {form.get('username')}: {answer.status}")

    def sign_up(self, page: Page, name: str, token: str = "") -> None:
        again = {"password": self.password, "password_confirm": self.password}
        self.send(page, "/register", username=name, setup_token=token, **again)

    def sign_in(self, page: Page, name: str) -> None:
        self.send(page, "/login", username=name, password=self.password)

    # --- the browser -----------------------------------------------------------------------

    @property
    def api(self) -> str:
        return f"/api/workers/{self.worker}/desktops/{self.browser}"

    def state(self, page: Page) -> dict:
        return page.request.get(self.stack.ui + self.api).json()

    def running_again(self, page: Page) -> object:
        return until(lambda: self.state(page).get("status") == "running", 120, 2)

    def view(self, page: Page) -> float:
        """Opens the page with the screen. The seconds until the picture was there, or 0."""
        began = time.monotonic()
        page.goto(f"{self.stack.ui}/browsers/{self.worker}/{self.browser}")
        canvas = page.locator(".browser-view.is-connected #cpb-screen canvas")
        if until(canvas.count, 60, 0.3):
            return time.monotonic() - began
        self.say(f"the page says: {self.words(page)}")
        return 0

    @staticmethod
    def words(page: Page) -> str:
        return " / ".join(page.locator("#browser-state").inner_text().split("\n"))

    @staticmethod
    def remember(page: Page) -> None:
        page.evaluate(REMEMBER)

    @staticmethod
    def changed(page: Page) -> bool:
        """At least 1 of 200 points differs. A cursor that blinks is far less, a menu far more."""
        return page.evaluate(CHANGED) >= 0.005

    @staticmethod
    def ended(page: Page, seconds: float) -> object:
        return until(lambda: not page.locator(".browser-view.is-connected").count(), seconds, 0.5)

    # --- the steps -------------------------------------------------------------------------

    def join(self, owner: Page) -> None:
        owner.goto(f"{self.stack.ui}/fleet")
        key = re.search(r"CASHPILOT_UI_KEY=([0-9a-f]{64})", owner.content())
        if not key:
            raise Failed("the Fleet page shows no server key")
        self.stack.worker_env[1] = {"CASHPILOT_UI_KEY": key[1], "CASHPILOT_UI_FLEET_URL": self.stack.fleet_url}
        self.stack.up()
        workers = until(lambda: owner.request.get(f"{self.stack.ui}/api/workers").json(), 90)
        if not workers:
            raise Failed("no worker reported")
        self.worker = workers[0]["id"]
        # A new worker that starts with the server's key pairs by itself.
        pinned = until(lambda: ask("exec", WORKER, "test", "-e", "/data/.ui_pin")[0] == 0, 150, 3)
        owner.reload()
        self.shot(owner, "01-fleet")
        self.point("the worker is paired with the server", pinned, "it holds the server's pin")

    def fence(self, owner: Page) -> None:
        def applied():
            worker = next(w for w in owner.request.get(f"{self.stack.ui}/api/workers").json() if w["id"] == self.worker)
            found = re.search(r'"fence": \{[^}]*"state": "applied"[^}]*\}', json.dumps(worker))
            return found and found[0]

        state = until(applied, 120, 3)
        nft = ["run", "--rm", "--network", "host", "--cap-drop", "ALL", "--cap-add", "NET_ADMIN", "--user", "0:0"]
        rules = ask(*nft, "--entrypoint", "nft", IMAGES["worker"], "list", "ruleset")[1]
        (self.out / "fence-rules.txt").write_text(rules + "\n")
        tables = re.findall(r"table \S+ cashpilot\S*", rules)
        self.point("the fence comes up in a real worker", state and tables, f"{tables}, {state}")

    def add(self, owner: Page) -> None:
        owner.goto(f"{self.stack.ui}/browsers")
        owner.locator("[data-action=add]").first.click()
        owner.locator("#browser-add-name").fill("Live check")
        self.shot(owner, "02-add")
        began = time.monotonic()
        owner.locator("#browser-add [type=submit]").click()
        card = owner.locator("#browsers-live article", has_text="Live check")
        card.wait_for(timeout=60000)
        self.browser = card.get_attribute("data-desktop-id") or ""
        until(lambda: self.state(owner).get("status") not in ("starting", None), 300, 2)
        state = self.state(owner)
        owner.goto(f"{self.stack.ui}/browsers")
        owner.wait_for_timeout(1500)
        self.shot(owner, "03-list")
        names = ask("ps", "-a", "--filter", "label=cashpilot.browser", "--format", "{{.Names}}")[1].split()
        network = names and ask("inspect", "-f", "{{.HostConfig.NetworkMode}}", names[0])[1]
        up = state.get("status") == "running" and network == "cashpilot-isolated"
        why = f"{time.monotonic() - began:.0f} s, network {network}, {state.get('status')} {state.get('status_detail') or ''}"
        if not self.point("the browser starts through the fence", up, why):
            raise Failed("no browser")
        self.container = names[0]
        self.say("its own check: " + ask("exec", self.container, "/usr/local/bin/cashpilot-browser-check")[1])

    def use(self, owner: Page) -> None:
        opened = self.view(owner)
        if not self.point("the live view opens from the server's page", opened, f"{opened:.1f} s"):
            return
        owner.wait_for_timeout(3000)
        self.shot(owner, "04-view")
        box = owner.locator("#cpb-screen canvas").bounding_box()
        self.remember(owner)
        # The right button opens a menu in any page, whatever the page is.
        owner.mouse.click(box["x"] + box["width"] * 0.5, box["y"] + box["height"] * 0.6, button="right")
        clicked = until(lambda: self.changed(owner), 10)
        self.shot(owner, "05-click")
        self.point("it takes a click", clicked, "a menu opens, see 05-click.png")
        owner.keyboard.press("Escape")
        owner.keyboard.press("Control+l")
        owner.wait_for_timeout(1500)
        self.remember(owner)
        owner.keyboard.type("example.com", delay=60)
        owner.keyboard.press("Enter")
        loaded = until(lambda: self.changed(owner), 30)
        owner.wait_for_timeout(5000)
        self.shot(owner, "06-typed")
        self.point("it takes typing", loaded, "example.com opens, see 06-typed.png")
        owner.goto(f"{self.stack.ui}/browsers")
        left = until(lambda: "vnc-stdio" not in ask("top", self.container)[1], 15)
        self.point("it closes when the page is left", left, "no viewer process is left in the browser's container")

    def refuse(self, owner: Page, reader: Page, stranger: Page) -> None:
        ticket = self.api + "/stream-ticket"
        reader.goto(f"{self.stack.ui}/browsers")
        self.shot(reader, "07-reader")
        buttons = reader.locator("#browsers-live button").count()
        status = reader.evaluate(POST, ticket)[0]
        reader.goto(f"{self.stack.ui}/browsers/{self.worker}/{self.browser}")
        sent_back = reader.url.endswith("/browsers")
        stranger.goto(f"{self.stack.ui}/login")
        unsigned = stranger.evaluate(POST, ticket)[0]
        stream = f"{self.stack.ui.replace('http', 'ws', 1)}{self.api}/stream?ticket="
        sockets = [
            p.evaluate(SOCKET, stream + owner.evaluate(POST, ticket)[1]["ticket"]) for p in (reader, stranger, owner)
        ]
        ok = (status, unsigned, buttons, sent_back) == (403, 401, 0, True) and sockets == ["refused", "refused", "open"]
        detail = f"ticket: reader {status}, signed out {unsigned}; buttons {buttons}; sent back {sent_back}; "
        detail += f"a socket with the owner's ticket: reader, signed out, owner = {', '.join(sockets)}"
        self.point("a second person without rights is refused", ok, detail)

    def reach(self) -> None:
        worker, server = addresses(WORKER)[0], addresses(UI)[0]
        listener = http.server.ThreadingHTTPServer(("0.0.0.0", 0), http.server.BaseHTTPRequestHandler)  # noqa: S104
        threading.Thread(target=listener.serve_forever, daemon=True).start()
        port, owned = listener.server_port, gateways("cashpilot-owned")
        targets = {"the worker": (worker, 8081), "the server": (server, 8080), "the fleet port": (server, 8443)}
        targets |= {
            f"this host at {ip}": (ip, port) for ip in {*gateways("cashpilot-isolated"), *owned, host_address()}
        }
        targets["the metadata address"] = ("169.254.169.254", 80)
        script = 'timeout 4 bash -c "exec 3<>/dev/tcp/$0/$1"'

        def opens(container: str, ip: str, number: int) -> bool:
            return ask("exec", container, "bash", "-c", script, ip, str(number))[0] == 0

        reached = [name for name, (ip, number) in targets.items() if opens(self.container, ip, number)]
        # The same test must be able to say yes, or a broken one would pass.
        controls = [opens(self.container, "example.com", 443), opens(UI, worker, 8081), opens(UI, owned[0], port)]
        listener.shutdown()
        detail = f"reached: {reached or 'nothing'} of {list(targets)}; controls that must open: "
        detail += f"internet from the browser {controls[0]}, worker and host from the server {controls[1:]}"
        self.point("the worker cannot be reached from the browser's container", not reached and all(controls), detail)

    def idle(self, page: Page, began: float) -> None:
        what = "the view ends when its time is over"
        if not began:
            if self.skip_idle:
                self.rows.append((what, "not tried", "--skip-idle"))
            else:
                self.point(what, False, "the view did not open")
            return
        over = self.ended(page, began + (IDLE_MINUTES + 1.5) * 60 - time.monotonic())
        minutes = (time.monotonic() - began) / 60
        self.shot(page, "08-idle")
        in_time = over and minutes > IDLE_MINUTES - 0.5
        self.point(what, in_time, f"after {minutes:.1f} minutes without a key or the mouse: {self.words(page)}")

    def halt(self, what: str) -> None:
        began = time.monotonic()
        docker("stop", "--time", "30", WORKER)
        took = time.monotonic() - began
        code = ask("inspect", "-f", "{{.State.ExitCode}}", WORKER)[1]
        ok = took <= STOP_LIMIT and code == "0"
        self.point(f"the worker stops within {STOP_LIMIT} s of SIGTERM, {what}", ok, f"{took:.1f} s, exit code {code}")

    def stops(self, owner: Page) -> None:
        def born() -> str:
            return ask("inspect", "-f", "{{.State.Status}} {{.State.StartedAt}}", self.container)[1]

        owner.goto(f"{self.stack.ui}/browsers")
        owner.wait_for_timeout(3000)
        before = born()
        self.halt("no view open")
        kept = born() == before
        docker("start", WORKER)
        back = self.running_again(owner)
        self.point("the browser keeps running while its worker restarts", kept and back and born() == before, before)
        hold = 'exec 3<>"/dev/tcp/$0/8081"; sleep 60'
        ask("exec", "-d", UI, "bash", "-c", hold, addresses(WORKER)[0])
        owner.wait_for_timeout(3000)
        self.halt("a silent connection open")
        docker("start", WORKER)
        self.running_again(owner)
        if not self.view(owner):
            raise RuntimeError("the view did not open again")
        self.halt("a view open")
        self.point("the view ends when the worker stops", self.ended(owner, 40), self.words(owner))
        self.shot(owner, "09-worker-stopped")
        owner.locator("#browser-again").click()
        owner.wait_for_timeout(9000)
        self.shot(owner, "10-retry-without-worker")
        self.say(f"Retry without a worker: {self.words(owner)}")
        docker("start", WORKER)
        self.running_again(owner)

    def gone(self, owner: Page) -> None:
        cuts = [
            ("is killed", ["kill", WORKER]),
            ("loses its network", ["network", "disconnect", "cashpilot-owned", WORKER]),
        ]
        for number, (how, command) in enumerate(cuts, 11):
            if not self.view(owner):
                raise RuntimeError("the view did not open again")
            began = time.monotonic()
            ask(*command)
            over = self.ended(owner, 90)
            took = time.monotonic() - began
            self.point(f"the view ends when the worker {how}", over, f"{took:.1f} s: {self.words(owner)}")
            self.shot(owner, f"{number}-worker-gone")
            docker("start", WORKER)
            if number == 11:
                self.running_again(owner)

    def run(self) -> None:
        # The server first, alone: its key goes into the settings of the worker.
        self.stack._compose("up", "--detach", UI, "cashpilot-socket-proxy")
        found = until(lambda: re.search(r"(?i)setup token[^:\n]*: (\S+)", self.stack.logs("ui")), 90)
        if not found:
            raise Failed("the server did not log its setup token")
        with sync_playwright() as play:
            chrome = play.chromium.launch(channel="chrome")
            owner, reader, stranger = (self.person(chrome) for _ in range(3))
            if not until(lambda: owner.request.get(f"{self.stack.ui}/login").ok, 60):
                raise Failed("the server does not answer")
            self.sign_up(owner, "owner", found[1])
            self.sign_in(owner, "owner")
            self.sign_up(owner, "reader")
            self.sign_in(reader, "reader")
            self.step("the worker is paired with the server", lambda: self.join(owner))
            self.step("the fence comes up in a real worker", lambda: self.fence(owner))
            self.step("the browser starts through the fence", lambda: self.add(owner))
            if not self.container:
                raise Failed("no browser")
            self.step("the live view takes a click and typing", lambda: self.use(owner))
            # Left alone while the next steps run, which do not touch the worker.
            alone = owner.context.new_page()
            began = time.monotonic() if not self.skip_idle and self.view(alone) else 0.0
            self.step("a second person without rights is refused", lambda: self.refuse(owner, reader, stranger))
            self.step("the worker cannot be reached from the browser's container", self.reach)
            self.step("the view ends when its time is over", lambda: self.idle(alone, began))
            alone.close()
            self.step("the worker stops in time", lambda: self.stops(owner))
            self.step("the view ends when the worker goes away", lambda: self.gone(owner))
            chrome.close()


def main() -> int:
    options = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    options.add_argument("programs", type=Path)
    options.add_argument("browser_image")
    options.add_argument("out", type=Path)
    options.add_argument("--skip-idle", action="store_true")
    chosen = options.parse_args()
    chosen.out.mkdir(parents=True, exist_ok=True)
    try:
        for role in IMAGES:
            if not (chosen.programs / f"cashpilot-{role}").is_file():
                raise Failed(f"{chosen.programs} has no cashpilot-{role}")
        docker("tag", chosen.browser_image, BROWSER_IMAGE)
        return check(chosen)
    except Failed as err:
        print(f"::error::the live view was not checked: {err}", flush=True)
        return 1


def check(chosen: argparse.Namespace) -> int:
    with Stack(chosen.programs, {1: "garage"}, isolation="auto") as stack:
        live = Live(stack, chosen.out.resolve(), chosen.skip_idle)
        try:
            live.run()
        except Failed as err:
            live.point("the check could go on", False, str(err))
        finally:
            live.keep_logs()
    return live.report()


if __name__ == "__main__":
    sys.exit(main())

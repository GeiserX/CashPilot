"""A real browser against the seeded demo UI, for the tests whose truth is the keyboard.

``scripts/ui_demo_seed.py --serve`` seeds a throwaway instance (every name,
number and login invented) and serves it; Playwright drives Chromium against
it. Locally a browser that cannot start skips the test; under CI it fails, so
the run never passes by testing nothing.

    uv run playwright install chromium   # once, where no Chrome is installed

Set CASHPILOT_UI_SHOTS to a directory to keep screenshots of what was tested,
and CASHPILOT_UI_TEST_PORT to pin the first of the three ports the demo takes.
"""

from __future__ import annotations

import contextlib
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
DEMO_USER = "demo"
DEMO_PASSWORD = "demo-password-1"
_CHROME = ("/usr/bin/google-chrome", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")


def _unavailable(why: str):
    if os.environ.get("CI"):
        pytest.fail(f"the browser tests cannot run under CI: {why}")
    pytest.skip(why)


def _free_base() -> int:
    """Three ports in a row nobody listens on: the demo takes PORT, PORT+1 and PORT+2."""
    pinned = os.environ.get("CASHPILOT_UI_TEST_PORT")
    if pinned:
        return int(pinned)
    for _ in range(50):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            base = s.getsockname()[1]
        if base > 65000:
            continue
        try:
            for port in (base + 1, base + 2):
                with socket.socket() as s:
                    s.bind(("127.0.0.1", port))
        except OSError:
            continue
        return base
    raise RuntimeError("no three free ports in a row")


def _wait_up(url: str, proc: subprocess.Popen, deadline: float) -> None:
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"the demo server exited with {proc.returncode}")
        try:
            with urllib.request.urlopen(url, timeout=2) as resp:
                if resp.status == 200:
                    return
        except OSError:
            pass
        time.sleep(0.25)
    raise RuntimeError(f"{url} did not answer in time")


def stop_server(proc: subprocess.Popen, timeout: float = 30) -> None:
    """Stop the demo server started with start_new_session=True.

    SIGTERM first, so the wrapper stops its two companion servers itself. If it
    has not exited in time, kill the wrapper with everything it started.
    """
    proc.terminate()
    try:
        proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        # Killing only the wrapper would skip its cleanup and leave both
        # companions serving while the teardown removes their data.
        with contextlib.suppress(ProcessLookupError):
            os.killpg(proc.pid, signal.SIGKILL)
        proc.wait(timeout=10)


@pytest.fixture(scope="module")
def demo_url(tmp_path_factory):
    """The seeded owner UI, served for this module's tests and stopped after them."""
    base = _free_base()
    data = tmp_path_factory.mktemp("ui-demo") / "data"
    env = {
        **os.environ,
        # Two demo instances on one machine (another test run, a dev server)
        # must not fight over the fleet listener's port.
        "CASHPILOT_FLEET_PORT": "off",
        "CASHPILOT_DEMO_START_TIMEOUT": "180",
    }
    log = open(data.parent / "serve.log", "wb")  # noqa: SIM115 -- closed in the teardown below
    proc = subprocess.Popen(
        [sys.executable, str(ROOT / "scripts/ui_demo_seed.py"), str(data), "--serve", str(base)],
        cwd=ROOT,
        env=env,
        stdout=log,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    try:
        _wait_up(f"http://127.0.0.1:{base}/login", proc, time.monotonic() + 240)
        yield f"http://127.0.0.1:{base}"
    except RuntimeError as err:
        log.flush()
        tail = (data.parent / "serve.log").read_text(errors="replace")[-3000:]
        pytest.fail(f"{err}\n{tail}")
    finally:
        stop_server(proc)
        log.close()
        for suffix in ("-fresh", "-empty"):
            shutil.rmtree(f"{data}{suffix}", ignore_errors=True)


@pytest.fixture(scope="module")
def browser():
    try:
        from playwright.sync_api import Error as PlaywrightError
        from playwright.sync_api import sync_playwright
    except ImportError:
        _unavailable("playwright is not installed (uv sync --extra dev)")
    with sync_playwright() as pw:
        attempts = [{"channel": "chrome"}] if any(Path(p).exists() for p in _CHROME) else []
        attempts.append({})
        last = None
        for options in attempts:
            try:
                browser = pw.chromium.launch(**options)
                break
            except PlaywrightError as err:
                last = err
        else:
            _unavailable(f"no Chromium could start ({last}); run: uv run playwright install chromium")
        yield browser
        browser.close()


@pytest.fixture
def page(browser, demo_url):
    """A logged-in owner page, in the dark default theme."""
    context = browser.new_context(color_scheme="dark", viewport={"width": 1280, "height": 860})
    page = context.new_page()
    page.set_default_timeout(30_000)
    page.goto(f"{demo_url}/login")
    page.fill("input[name=username]", DEMO_USER)
    page.fill("input[name=password]", DEMO_PASSWORD)
    with page.expect_navigation():
        page.press("input[name=password]", "Enter")
    yield page
    context.close()


def shot(page, name: str) -> None:
    """Keep a screenshot when CASHPILOT_UI_SHOTS names a directory."""
    where = os.environ.get("CASHPILOT_UI_SHOTS")
    if where:
        Path(where).mkdir(parents=True, exist_ok=True)
        page.screenshot(path=str(Path(where) / f"{name}.png"))

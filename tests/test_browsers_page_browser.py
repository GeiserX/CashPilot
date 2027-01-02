"""Chrome or Chromium: the Browsers page (app/static/js/browsers.js) while its list changes.

The Rust server draws this page, and the demo server has none, so a small copy of its markup
stands in for it. The script is the real one.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from tests.ui_browser import browser  # noqa: F401 -- fixture

pytestmark = pytest.mark.timeout(120)

SCRIPT = (Path(__file__).resolve().parents[1] / "app/static/js/browsers.js").read_text(encoding="utf-8")
BASE = """
  window.t = key => key; window.CP_URL = path => path; window.calls = [];
  window.CP = {
    api: async (path, options) => { calls.push(`${options.method} ${path}`); return { id: 'default' }; },
    askConfirm: () => new Promise(done => { window.answer = done; }),
  };"""
CARD = """<article data-worker-id="1" data-desktop-id="default"><h2>Chrome</h2>
  <div class="cpb-actions"><button data-action="delete">Delete</button></div></article>"""
FIELDS = """<input name="name" value="Chrome"><select name="worker"><option value="1">box</option></select>
  <p id="browser-add-error" hidden></p>"""
REFRESH = "document.dispatchEvent(new Event('visibilitychange'))"


def _html(cards: str = "", fields: str = "") -> str:
    submit = '<button type="submit">Add</button>' if fields else ""
    return f"""<!doctype html><script>{BASE}</script>
      <p id="browsers-stale" hidden></p>
      <div id="browsers-live"><button data-action="add">Add a browser</button>{cards}</div>
      <dialog id="browser-add"><form method="dialog">{fields or "<p>No worker</p>"}
        <button type="button" data-browser-add="close">Close</button>{submit}</form></dialog>
      <script>{SCRIPT}</script>"""


@pytest.fixture
def shown(browser):  # noqa: F811 -- the fixture above
    """A page, and what the server sends for the next copy of it."""
    page = browser.new_page()
    page.set_default_timeout(5_000)
    page.failures = []
    page.on("pageerror", lambda error: page.failures.append(str(error)))

    def server(html: str) -> None:
        page.unroute("**/*")
        page.route("**/*", lambda route: route.fulfill(body=html, content_type="text/html"))

    yield page, server
    page.close()


def test_a_worker_that_comes_later_can_get_a_browser_without_a_reload(shown):
    page, server = shown
    server(_html())
    page.goto("http://cashpilot.test/browsers")
    page.click("[data-action=add]")
    page.click("[data-browser-add=close]")
    server(_html(fields=FIELDS))
    page.evaluate(REFRESH)
    page.wait_for_selector("#browser-add [name=worker]", state="attached")
    page.click("[data-action=add]")
    page.click("#browser-add [type=submit]")
    page.wait_for_function("calls.length")
    assert page.evaluate("calls") == ["POST /api/workers/1/desktops"]
    page.wait_for_function("!document.getElementById('browser-add').open")
    assert page.failures == []


def test_an_open_dialog_keeps_what_was_typed(shown):
    page, server = shown
    server(_html(fields=FIELDS))
    page.goto("http://cashpilot.test/browsers")
    page.click("[data-action=add]")
    page.fill("#browser-add [name=name]", "Mine")
    server(_html(cards=CARD, fields=FIELDS.replace("box", "other")))
    page.evaluate(REFRESH)
    page.wait_for_selector("article", state="attached")
    assert page.input_value("#browser-add [name=name]") == "Mine"


def test_a_browser_that_went_away_during_the_question_stops_nothing(shown):
    page, server = shown
    server(_html(cards=CARD))
    page.goto("http://cashpilot.test/browsers")
    page.click("[data-action=delete]")
    server(_html())
    page.evaluate(REFRESH)
    page.wait_for_selector("article", state="detached")
    page.evaluate("answer(true)")
    server(_html(cards=CARD))
    page.evaluate(REFRESH)
    page.wait_for_selector("article")  # The list still follows the server.
    assert page.evaluate("calls") == []
    assert page.failures == []

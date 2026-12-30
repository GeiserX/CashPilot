"""Chrome or Chromium: a page that is shown again checks its session (app/static/js/session.js).

Playwright starts the browser with its page cache off, so these tests turn it on and
check first that the page really came back from it. The demo server sends no
``Cache-Control`` on pages, so the script is what is tested here; the header has
its own test in rust/apps/server/tests/s5_ui_pages.rs.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from tests.ui_browser import _CHROME, DEMO_PASSWORD, DEMO_USER, _unavailable, demo_url  # noqa: F401 -- fixture

pytestmark = pytest.mark.timeout(600)

SHOWN = "addEventListener('pageshow', e => { if (e.persisted) console.log('kept ' + location.pathname); });"


@pytest.fixture
def context():
    try:
        from playwright.sync_api import Error, sync_playwright
    except ImportError:
        _unavailable("playwright is not installed (uv sync --extra dev)")
    with sync_playwright() as pw:
        try:
            # A full browser: the headless shell has no page cache.
            channel = "chrome" if any(Path(p).exists() for p in _CHROME) else "chromium"
            browser = pw.chromium.launch(channel=channel, ignore_default_args=["--disable-back-forward-cache"])
        except Error as err:
            _unavailable(f"no Chromium could start ({err}); run: uv run playwright install chromium")
        context = browser.new_context()
        context.add_init_script(SHOWN)
        yield context
        browser.close()


def _tab(context):
    tab = context.new_page()
    tab.kept = []
    tab.on("console", lambda m: tab.kept.append(m.text) if m.text.startswith("kept ") else None)
    return tab


def _sign_in(tab, url, user=DEMO_USER):
    tab.goto(f"{url}/login")
    tab.fill("input[name=username]", user)
    tab.fill("input[name=password]", DEMO_PASSWORD)
    with tab.expect_navigation():
        tab.press("input[name=password]", "Enter")


def _sign_out(tab):
    tab.click("#avatar-toggle")
    tab.click(".avatar-dropdown-logout")
    tab.wait_for_url("**/login")


def _submit_only(tab, send):
    """The sign-out form is submitted, and the tab never opens the page after it."""
    tab.evaluate(
        """async (send) => {
          const form = document.querySelector('form[action$="/logout"]');
          form.addEventListener('submit', (event) => event.preventDefault());
          form.querySelector('button').click();
          if (send) await fetch(form.action, { method: 'POST', redirect: 'manual' });
        }""",
        send,
    )


def _marks(tab):
    return tab.evaluate("() => Object.keys(localStorage).filter((key) => key.startsWith('cp-signing-out')).length")


def _back(tab):
    tab.evaluate("() => { setTimeout(() => history.back(), 50); }")


def _shown(tab):
    """The tab comes to the front. Headless tabs always say they are visible."""
    tab.evaluate("() => { document.dispatchEvent(new Event('visibilitychange')); }")


def test_a_page_shown_again_is_loaded_once_from_the_server(context, demo_url):  # noqa: F811 -- fixture
    tab = _tab(context)
    _sign_in(tab, demo_url)
    tab.goto(f"{demo_url}/settings")
    tab.goto(f"{demo_url}/fleet")
    loads = []
    tab.on("request", lambda r: loads.append(r.url) if r.is_navigation_request() else None)
    with tab.expect_response(f"{demo_url}/settings") as answer:
        _back(tab)
    assert not answer.value.from_service_worker
    tab.wait_for_timeout(1500)
    assert tab.kept == ["kept /settings"]
    assert loads == [f"{demo_url}/settings"]
    assert tab.evaluate("() => getComputedStyle(document.body).visibility") == "visible"


def test_a_page_shown_again_without_a_session(context, demo_url):  # noqa: F811 -- fixture
    tab = _tab(context)
    _sign_in(tab, demo_url)
    tab.goto(f"{demo_url}/settings")
    _sign_out(tab)
    with tab.expect_console_message(lambda m: m.text == "kept /settings"):
        _back(tab)
    tab.wait_for_url(lambda url: "/login" in url, timeout=10000)
    tab.wait_for_function("() => document.body.className === 'gate'")


def test_a_page_shown_again_with_another_account(context, demo_url):  # noqa: F811 -- fixture
    tab = _tab(context)
    _sign_in(tab, demo_url)
    tab.goto(f"{demo_url}/fleet")
    context.clear_cookies()
    other = context.new_page()
    _sign_in(other, demo_url, "guest")
    tab.goto(f"{demo_url}/catalog")
    _back(tab)
    tab.wait_for_url("**/fleet", timeout=10000)
    tab.wait_for_function("() => document.querySelector('.avatar-dropdown-name')?.textContent === 'guest'")
    assert tab.kept == ["kept /fleet"]


def test_a_page_shown_again_without_a_network_stays_hidden(context, demo_url):  # noqa: F811 -- fixture
    tab = _tab(context)
    _sign_in(tab, demo_url)
    tab.goto(f"{demo_url}/settings")
    _sign_out(tab)
    context.set_offline(True)
    _back(tab)
    tab.wait_for_timeout(1500)
    assert tab.evaluate(
        "() => !document.querySelector('.avatar-dropdown-name') || getComputedStyle(document.body).visibility === 'hidden'"
    )


def test_a_second_tab_asks_after_a_sign_out(context, demo_url):  # noqa: F811 -- fixture
    first, second = _tab(context), _tab(context)
    _sign_in(first, demo_url)
    second.goto(f"{demo_url}/settings")
    _sign_out(first)
    second.wait_for_url(lambda url: "/login" in url, timeout=10000)


def test_a_second_tab_asks_when_the_first_one_closed_early(context, demo_url):  # noqa: F811 -- fixture
    first, second = _tab(context), _tab(context)
    _sign_in(first, demo_url)
    second.goto(f"{demo_url}/settings")
    _submit_only(first, True)
    assert _marks(second) == 1
    first.close()
    _shown(second)
    second.wait_for_url(lambda url: "/login" in url, timeout=10000)


def test_a_tab_keeps_its_draft_when_no_tab_signed_out(context, demo_url):  # noqa: F811 -- fixture
    tab = _tab(context)
    _sign_in(tab, demo_url)
    tab.goto(f"{demo_url}/settings")
    tab.evaluate("() => { document.getElementById('chpw-current').value = 'half'; }")
    context.clear_cookies()
    other = context.new_page()
    other.goto(f"{demo_url}/login")
    _shown(tab)
    tab.wait_for_timeout(1500)
    assert tab.url == f"{demo_url}/settings"
    assert tab.input_value("#chpw-current") == "half"


def test_only_the_sign_in_page_takes_the_mark_away(context, demo_url):  # noqa: F811 -- fixture
    tab = _tab(context)
    _sign_in(tab, demo_url)
    _submit_only(tab, False)
    tab.goto(f"{demo_url}/register")
    assert _marks(tab) == 1
    tab.goto(f"{demo_url}/fleet")
    _sign_out(tab)
    assert _marks(tab) == 0

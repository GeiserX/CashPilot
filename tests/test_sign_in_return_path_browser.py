"""F100 in Chromium: a bookmarked /settings#set-notifications survives the sign-in, fragment included.

The fragment never reaches the server, so the sign-in page puts it back on the
form's return path; this checks that script runs under the page's CSP.
"""

from __future__ import annotations

import pytest

from tests.ui_browser import DEMO_PASSWORD, DEMO_USER, browser, demo_url  # noqa: F401 -- fixtures

pytestmark = pytest.mark.timeout(600)


def test_a_bookmark_survives_the_sign_in(browser, demo_url):  # noqa: F811 -- fixtures
    context = browser.new_context()
    tab = context.new_page()
    try:
        tab.goto(f"{demo_url}/settings#set-notifications")
        assert tab.url == f"{demo_url}/login?next=%2Fsettings#set-notifications"
        tab.fill("input[name=username]", DEMO_USER)
        tab.fill("input[name=password]", DEMO_PASSWORD)
        with tab.expect_navigation():
            tab.press("input[name=password]", "Enter")
        assert tab.url == f"{demo_url}/settings#set-notifications"
    finally:
        context.close()

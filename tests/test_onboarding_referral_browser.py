"""Onboarding runs without app.js. Its own Copy control must work from the keyboard."""

from __future__ import annotations

import pytest

from app import catalog, i18n
from tests.ui_browser import browser, demo_url, shot  # noqa: F401 -- fixtures

pytestmark = pytest.mark.timeout(600)


@pytest.mark.parametrize("locale", ["en", "ja"])
def test_dawn_explains_and_copies_the_manual_code(browser, demo_url, locale):  # noqa: F811
    dawn = catalog.get_service("dawn")
    ref = dawn["referral"]
    code = ref["code_entry"]
    assert code == ref["code"]
    messages = i18n.catalog(locale)
    args = {"name": dawn["name"], "code": code}
    # The demo serves a separate instance with no registered users on the next port.
    host, port = demo_url.rsplit(":", 1)
    with browser.new_context(color_scheme="dark", locale=locale) as context:
        page = context.new_page()
        page.goto(f"{host}:{int(port) + 1}/onboarding", wait_until="domcontentloaded")
        page.evaluate("goToStep(3)")
        row = page.locator('.onboarding-provider-row[data-slug="dawn"]')
        assert row.locator("a").get_attribute("href") == ref["signup_url"]
        instruction = messages["app.ref.type_code_html"].format(**args)
        assert instruction in row.inner_html()
        copy = row.get_by_role("button", name=messages["app.ref.copy_label"].format(**args), exact=True)
        assert copy.inner_text() == messages["app.ref.copy"]
        automatic = page.locator('.onboarding-provider-row[data-slug="honeygain"]')
        assert automatic.is_visible()
        assert automatic.locator("button").count() == 0

        # Keep the test out of the system clipboard.
        page.evaluate("""Object.defineProperty(navigator, 'clipboard', {
            configurable: true, value: {writeText: async text => { window.copied = text; }}
        })""")
        copy.press("Enter")
        assert page.evaluate("window.copied") == code
        assert row.get_by_role("status").inner_text() == messages["app.copied"]
        shot(page, f"onboarding-dawn-{locale}")

        # A LAN install over HTTP may not have the Clipboard API.
        page.evaluate("Object.defineProperty(navigator, 'clipboard', {value: undefined})")
        prompts = []

        def accept(dialog):
            prompts.append((dialog.message, dialog.default_value))
            dialog.dismiss()

        page.once("dialog", accept)
        copy.click()
        assert prompts == [(messages["app.copy_this"], code)]
        assert row.get_by_role("status").inner_text() == ""

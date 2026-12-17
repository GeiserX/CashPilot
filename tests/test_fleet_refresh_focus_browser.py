"""F103: Fleet's minute refresh redraws the Boxes table, and focus must stay in the field being edited.

The refresh kept a typed but unsaved wattage, but the input it was typed in was
replaced, so focus fell to <body> mid-edit and the next keystroke went nowhere.
This runs in Chromium against the seeded demo (tests/ui_browser.py), with the
page's clock driven forward so the real 60-second refresh fires.
"""

from __future__ import annotations

import pytest

from tests.ui_browser import browser, demo_url, page, shot  # noqa: F401 -- fixtures

pytestmark = pytest.mark.timeout(600)

WATTS = "#fleet-workers input.power-watts"


def test_a_refresh_keeps_focus_in_the_field_being_edited(page, demo_url):  # noqa: F811 -- fixtures
    page.clock.install()
    page.goto(f"{demo_url}/fleet")
    field = page.locator(WATTS).first
    field.wait_for(state="visible")
    field_id = field.get_attribute("id")
    field.click()
    field.fill("21")
    before = field.element_handle()
    assert page.evaluate("() => document.activeElement.id") == field_id

    page.clock.run_for(61_000)
    page.wait_for_function("el => !el.isConnected", arg=before)
    shot(page, "fleet-refresh-focus")

    assert page.evaluate("() => document.activeElement.id") == field_id, "focus fell out of the field"
    assert page.locator(f"#{field_id}").input_value() == "21", "the draft was lost"
    page.keyboard.press("Backspace")
    assert page.locator(f"#{field_id}").input_value() == "2", "the next keystroke did not reach the field"

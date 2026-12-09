"""The setup wizard's service cards work from the keyboard.

Step 2 of /setup lists the services of the picked categories as cards. They
were plain <div>s with a click handler: Tab never reached them, so a keyboard
user could not pick a service at all. Each card now holds a real checkbox, as
the categories step does. This runs in Chromium against the seeded demo
(tests/ui_browser.py): Tab reaches the cards in order, Space ticks and unticks
one, the state is the checkbox's, and the focus ring shows.
"""

from __future__ import annotations

import pytest

from tests.ui_browser import browser, demo_url, page, shot  # noqa: F401 -- fixtures

pytestmark = pytest.mark.timeout(600)

FOCUSED_CARD = """() => {
  const el = document.activeElement;
  const card = el && el.closest('#wizard-services .service-card');
  return card ? card.dataset.slug : null;
}"""


def _to_services_step(tab, url):
    tab.goto(f"{url}/setup")
    # The demo account saved bandwidth and DePIN on step 1.
    tab.locator(".category-card.selected").first.wait_for(state="visible")
    tab.click("#wizard-next")
    tab.locator("#wizard-services .service-card").first.wait_for(state="visible")


def _state(tab, slug):
    return tab.evaluate(
        """(slug) => {
          const card = document.querySelector(`#wizard-services .service-card[data-slug="${slug}"]`);
          const box = card.querySelector('input[type="checkbox"]');
          return { selected: card.classList.contains('selected'), checked: box ? box.checked : null };
        }""",
        slug,
    )


def test_tab_reaches_the_cards_and_space_ticks_them(page, demo_url):  # noqa: F811
    _to_services_step(page, demo_url)
    page.locator("#wizard-services").scroll_into_view_if_needed()
    page.evaluate("document.activeElement && document.activeElement.blur()")
    first = None
    for _ in range(80):
        page.keyboard.press("Tab")
        first = page.evaluate(FOCUSED_CARD)
        if first:
            break
    assert first, "Tab never reached a service card"
    order = page.evaluate("[...document.querySelectorAll('#wizard-services .service-card')].map(c => c.dataset.slug)")
    assert first == order[0], f"Tab skipped to {first}, the first card is {order[0]}"
    assert _state(page, first) == {"selected": False, "checked": False}

    # The focus ring shows on the card while its box has the focus.
    outline = page.evaluate("getComputedStyle(document.activeElement.closest('.service-card')).outlineStyle")
    assert outline == "solid", outline
    shot(page, "wizard-card-focus")

    page.keyboard.press("Space")
    assert _state(page, first) == {"selected": True, "checked": True}
    shot(page, "wizard-card-focus-selected")
    page.keyboard.press("Space")
    assert _state(page, first) == {"selected": False, "checked": False}

    # The next Tab is the next card, in order.
    page.keyboard.press("Tab")
    assert page.evaluate(FOCUSED_CARD) == order[1]
    page.keyboard.press("Space")
    assert _state(page, order[1]) == {"selected": True, "checked": True}


def test_a_click_still_picks_a_card_and_ticks_its_box(page, demo_url):  # noqa: F811
    _to_services_step(page, demo_url)
    card = page.locator("#wizard-services .service-card").nth(2)
    slug = card.get_attribute("data-slug")
    card.click()
    assert _state(page, slug) == {"selected": True, "checked": True}
    card.click()
    assert _state(page, slug) == {"selected": False, "checked": False}
    card.click()
    # Next with that one service picked goes to the setup step.
    page.click("#wizard-next")
    page.locator("#wizard-setup-forms").wait_for(state="visible")

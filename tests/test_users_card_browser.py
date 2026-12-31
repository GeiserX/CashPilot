"""The Users card on Settings, driven in a real browser (app/static/js/users.js).

An owner adds an account, changes its role, resets its password and deletes it,
with the mouse and with the keyboard only. Nobody else gets the card or the API.
"""

from __future__ import annotations

import pytest

from tests.ui_browser import DEMO_PASSWORD, DEMO_USER, browser, demo_url  # noqa: F401 -- fixtures

pytestmark = pytest.mark.timeout(600)

FIRST = "first-password-1"
SECOND = "second-password-2"


def _sign_in(browser, url, user=DEMO_USER, password=DEMO_PASSWORD, **context):  # noqa: F811
    page = browser.new_context(**context).new_page()
    page.goto(f"{url}/login")
    page.fill("input[name=username]", user)
    page.fill("input[name=password]", password)
    page.press("input[name=password]", "Enter")
    page.wait_for_url(lambda u: "/login" not in u)
    return page


def _settings(page, url):
    page.goto(f"{url}/settings#set-users")
    page.wait_for_selector("#users-list .user-row")


def _row(page, name):
    return page.locator(".user-row", has=page.get_by_text(name, exact=True))


def _add(page, name, password=FIRST):
    page.fill("#users-add-name", name)
    page.fill("#users-add-pw", password)
    page.fill("#users-add-pw2", password)
    page.press("#users-add-pw2", "Enter")


def _says(page, text):
    page.locator("#users-status", has_text=text).wait_for()


def test_an_owner_adds_changes_resets_and_deletes_a_user(browser, demo_url):  # noqa: F811
    owner = _sign_in(browser, demo_url)
    _settings(owner, demo_url)

    # The own row offers only what the server allows for it.
    own = _row(owner, DEMO_USER)
    assert own.get_by_role("button").all_inner_texts() == ["Change password"]
    assert own.locator("select").count() == 0

    # A refusal of the server's is shown, and what was typed stays.
    _add(owner, "no spaces")
    alert = owner.locator("#users-add [role=alert]")
    alert.filter(has_text="Username must be").wait_for()
    assert owner.input_value("#users-add-name") == "no spaces"
    _add(owner, "short", "short")
    alert.filter(has_text="at least 10").wait_for()

    _add(owner, "casey")
    _says(owner, "casey was added as a viewer")
    row = _row(owner, "casey")
    assert row.locator("select").input_value() == "viewer"
    casey = _sign_in(browser, demo_url, "casey", FIRST)

    # Another role: the old session ends.
    change = row.get_by_role("button", name="Change role")
    assert change.is_disabled()
    row.locator("select").select_option("writer")
    change.click()
    _says(owner, "casey now has the role writer")
    assert casey.request.get(f"{demo_url}/api/preferences").status == 401

    # A new password: the old one no longer signs in, the new one does.
    casey = _sign_in(browser, demo_url, "casey", FIRST)
    row.get_by_role("button", name="Reset password").click()
    owner.fill("#user-pw", SECOND)
    owner.fill("#user-pw2", "something-else")
    owner.press("#user-pw2", "Enter")
    row.locator("[role=alert]", has_text="do not match").wait_for()
    owner.fill("#user-pw2", SECOND)
    owner.get_by_role("button", name="Set new password").click()
    _says(owner, "casey has a new password")
    assert casey.request.get(f"{demo_url}/api/preferences").status == 401
    casey = _sign_in(browser, demo_url, "casey", SECOND)

    # Delete asks first; Cancel keeps the account.
    row.get_by_role("button", name="Delete user").click()
    owner.locator("#ask-dialog [data-ask=no]").click()
    assert row.count() == 1
    row.get_by_role("button", name="Delete user").click()
    owner.locator("#ask-dialog [data-ask=yes]").click()
    _says(owner, "casey was deleted")
    assert row.count() == 0
    assert casey.request.get(f"{demo_url}/api/preferences").status == 401
    for page in (owner, casey):
        page.context.close()


def test_the_keyboard_alone_makes_a_second_owner_on_a_phone(browser, demo_url):  # noqa: F811
    page = _sign_in(browser, demo_url, viewport={"width": 360, "height": 740})
    _settings(page, demo_url)
    _add(page, "a-very-long-name-with-32-letters")
    _says(page, "was added")
    # Nothing in the card is wider than the phone.
    wide = page.evaluate(
        "() => [...document.querySelectorAll('#set-users, #set-users *')]"
        ".filter(e => e.getBoundingClientRect().right > innerWidth + 1).map(e => e.outerHTML.slice(0, 80))"
    )
    assert wide == []
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")

    row = _row(page, "a-very-long-name-with-32-letters")
    row.locator("select").focus()
    page.keyboard.press("o")
    page.keyboard.press("Tab")
    assert page.evaluate("document.activeElement.textContent") == "Change role"
    page.keyboard.press("Enter")
    _says(page, "now has the role owner")
    assert page.evaluate("document.activeElement.matches('[data-user-role]')")

    # Escape closes the reset form and gives the focus back to its button.
    row.get_by_role("button", name="Reset password").press("Enter")
    assert page.evaluate("document.activeElement.id") == "user-pw"
    page.keyboard.press("Escape")
    assert page.evaluate("document.activeElement.textContent") == "Reset password"
    assert row.locator("form").count() == 0

    row.get_by_role("button", name="Delete user").press("Enter")
    # The dialog starts on Cancel.
    page.keyboard.press("Tab")
    page.keyboard.press("Enter")
    _says(page, "was deleted")
    assert page.evaluate("document.activeElement.id") == "h-users"
    page.context.close()


def test_nobody_else_gets_the_card_or_the_api(browser, demo_url):  # noqa: F811
    guest = _sign_in(browser, demo_url, "guest")
    answer = guest.request.get(f"{demo_url}/settings")
    assert answer.status == 403
    assert "set-users" not in answer.text()
    same = {"Origin": demo_url}
    assert guest.request.get(f"{demo_url}/api/users").status == 403
    assert guest.request.patch(f"{demo_url}/api/users/1", data={"role": "viewer"}, headers=same).status == 403
    assert guest.request.delete(f"{demo_url}/api/users/1", headers=same).status == 403
    new = {"new_password": SECOND}
    assert guest.request.post(f"{demo_url}/api/users/1/password", data=new, headers=same).status == 403
    form = {"username": "sneaky", "password": FIRST, "password_confirm": FIRST}
    assert guest.request.post(f"{demo_url}/register", form=form, headers=same).status == 403
    guest.context.close()

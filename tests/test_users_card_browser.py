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
    owner.fill("[id^=user-pw-]:not(div)", SECOND)
    owner.fill("[id^=user-pw2-]", "something-else")
    owner.press("[id^=user-pw2-]", "Enter")
    row.locator("[role=alert]", has_text="do not match").wait_for()
    owner.fill("[id^=user-pw2-]", SECOND)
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
    assert page.evaluate("document.activeElement.id").startswith("user-pw-")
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


def _hold(page, pattern, method):
    """Keep back every request of this kind. The list fills as they arrive."""
    held = []
    page.route(pattern, lambda r: held.append(r) if r.request.method == method else r.continue_())
    return held


def _until(page, held, count=1):
    for _ in range(100):
        if len(held) >= count:
            return
        page.wait_for_timeout(50)
    raise AssertionError(f"{len(held)} of {count} requests arrived")


def _press_again(row, role):
    """Pick a role and press Change role at once. A button that is off ignores the press."""
    row.evaluate(
        """(el, role) => {
          const pick = el.querySelector('select');
          pick.value = role;
          pick.dispatchEvent(new Event('change', { bubbles: true }));
          el.querySelector('[data-user-do="role"]').click();
        }""",
        role,
    )


def _roles(page, url):
    return {u["username"]: u["role"] for u in page.request.get(f"{url}/api/users").json()}


def _controls(row):
    return row.evaluate("el => [...el.querySelectorAll('select, button')].map(c => c.disabled)")


def test_a_second_role_change_waits_for_the_first(browser, demo_url):  # noqa: F811
    page = _sign_in(browser, demo_url)
    _settings(page, demo_url)
    _add(page, "robin")
    _says(page, "robin was added")
    row = _row(page, "robin")
    held = _hold(page, "**/api/users/*", "PATCH")
    _press_again(row, "writer")
    _until(page, held)
    _press_again(row, "owner")
    # Another action draws the list again: this row stays off.
    _add(page, "sasha")
    _says(page, "sasha was added")
    _press_again(row, "owner")
    page.wait_for_timeout(300)
    assert len(held) == 1
    assert _controls(row) == [True] * 4
    assert _controls(_row(page, "sasha")) == [False, True, False, False]

    held[0].continue_()
    _says(page, "robin now has the role writer")
    assert _roles(page, demo_url)["robin"] == "writer"
    assert row.locator("select").input_value() == "writer"
    assert _controls(row) == [False, True, False, False]
    page.context.close()


def test_a_failed_role_change_shows_the_role_the_server_has(browser, demo_url):  # noqa: F811
    page = _sign_in(browser, demo_url)
    _settings(page, demo_url)
    _add(page, "toni")
    _says(page, "toni was added")
    row = _row(page, "toni")
    select = row.locator("select")
    held = _hold(page, "**/api/users/*", "PATCH")

    def change(role):
        held.clear()
        select.select_option(role)
        row.get_by_role("button", name="Change role").click()
        _until(page, held)
        assert _controls(row) == [True] * 4
        return held.pop()

    def settled(role):
        row.locator("select:enabled").wait_for()
        assert select.input_value() == role == _roles(page, demo_url)["toni"]
        assert _controls(row) == [False, True, False, False]
        assert page.evaluate("document.activeElement.matches('[data-user-role]')")

    def prompted():
        # The prompt takes the focus a moment after it opens.
        page.locator("#stepup-password:focus").wait_for()

    def refuse(route, error, message):
        route.fulfill(status=403, json={"detail": {"error": error, "message": message}})

    change("writer").abort()
    _says(page, "etwork")
    settled("viewer")

    change("writer").fulfill(status=403, json={"detail": "Not allowed here"})
    _says(page, "Not allowed here")
    settled("viewer")

    # The password prompt closed without an answer: no message, the old role.
    refuse(change("owner"), "step_up_required", "Enter your password to continue.")
    prompted()
    assert _controls(row) == [True] * 4
    page.click("#stepup-cancel")
    settled("viewer")
    assert page.inner_text("#users-status") == ""

    # The own password is wrong.
    refuse(change("owner"), "step_up_required", "Enter your password to continue.")
    prompted()
    page.fill("#stepup-password", "wrong")
    page.click("#stepup-submit")
    _until(page, held)
    assert _controls(row) == [True] * 4
    refuse(held.pop(), "step_up_failed", "That password is wrong")
    _says(page, "That password is wrong")
    settled("viewer")

    # The change arrived, only its answer was lost: the list shows the new role.
    lost = change("writer")
    lost.fetch()
    lost.abort()
    settled("writer")
    page.context.close()


def test_a_second_password_or_delete_waits_for_the_first(browser, demo_url):  # noqa: F811
    page = _sign_in(browser, demo_url)
    _settings(page, demo_url)
    _add(page, "kim")
    _says(page, "kim was added")
    row = _row(page, "kim")

    def type_password(password):
        page.fill("[id^=user-pw-]:not(div)", password)
        page.fill("[id^=user-pw2-]", password)
        page.press("[id^=user-pw2-]", "Enter")

    held = _hold(page, "**/api/users/*/password", "POST")
    toggle = row.get_by_role("button", name="Reset password")
    toggle.click()
    type_password(SECOND)
    _until(page, held)
    # Closing and opening the form again must not give a second button.
    page.keyboard.press("Escape")
    toggle.evaluate("b => b.click()")
    assert row.locator("form").count() == 1
    assert row.locator("form button:enabled").count() == 0
    page.press("[id^=user-pw2-]", "Enter")
    page.wait_for_timeout(300)
    assert len(held) == 1
    held.pop().abort()
    row.locator("form [role=alert]", has_text="etwork").wait_for()
    assert page.input_value("[id^=user-pw-]:not(div)") == SECOND
    page.press("[id^=user-pw2-]", "Enter")
    _until(page, held)
    held.pop().continue_()
    _says(page, "kim has a new password")
    assert page.evaluate("document.activeElement.textContent") == "Reset password"
    _sign_in(browser, demo_url, "kim", SECOND).context.close()

    held = _hold(page, "**/api/users/*", "DELETE")
    row.get_by_role("button", name="Delete user").click()
    page.locator("#ask-dialog [data-ask=yes]").click()
    _until(page, held)
    _add(page, "lou")
    _says(page, "lou was added")
    assert _controls(row) == [True] * 4
    held.pop().abort()
    _says(page, "etwork")
    assert _controls(row) == [False, True, False, False]
    row.get_by_role("button", name="Delete user").click()
    page.locator("#ask-dialog [data-ask=yes]").click()
    _until(page, held)
    held.pop().continue_()
    _says(page, "kim was deleted")
    assert row.count() == 0
    page.context.close()


def test_a_reset_on_its_way_keeps_its_form_and_its_error(browser, demo_url):  # noqa: F811
    """Another reset, a new list and another user's answer leave each form alone."""
    page = _sign_in(browser, demo_url)
    _settings(page, demo_url)
    for name in ("ari", "bea"):
        _add(page, name)
        _says(page, f"{name} was added")
    ari, bea = _row(page, "ari"), _row(page, "bea")
    held = _hold(page, "**/api/users/*/password", "POST")

    def open_reset(row):
        row.get_by_role("button", name="Reset password").click()

    def send(row):
        first, second = row.locator("form input").all()
        first.fill(SECOND)
        second.fill(SECOND)
        second.press("Enter")

    # A form that nobody sent closes when another one opens.
    open_reset(bea)
    open_reset(ari)
    assert bea.locator("form").count() == 0

    # One that is being sent stays, also when the list is drawn again.
    send(ari)
    _until(page, held)
    open_reset(bea)
    assert ari.locator("form").count() == 1
    bea.locator("form input").first.press_sequentially("half")
    _press_again(_row(page, "guest"), "writer")
    _says(page, "guest now has the role writer")
    assert _controls(ari) == [True] * 6
    for row in (ari, bea):
        assert row.get_by_role("button", name="Reset password").get_attribute("aria-expanded") == "true"
    # Typing goes on where it was.
    page.keyboard.type("-typed")
    assert bea.locator("form input").first.input_value() == "half-typed"

    # The reset fails: its own form says why, and a new list keeps that too.
    held.pop().abort()
    alert = ari.locator("form [role=alert]", has_text="etwork")
    alert.wait_for()
    assert bea.locator("form [role=alert]").inner_text() == ""
    _press_again(_row(page, "guest"), "viewer")
    _says(page, "guest now has the role viewer")
    assert alert.count() == 1
    assert ari.locator("form input").first.input_value() == SECOND

    # Sent again, it works: only its own form closes, and the other keeps the keyboard.
    ari.locator("form input").last.press("Enter")
    _until(page, held)
    bea.locator("form input").first.focus()
    held.pop().continue_()
    _says(page, "ari has a new password")
    assert ari.locator("form").count() == 0
    assert bea.locator("form input").first.input_value() == "half-typed"
    page.keyboard.type("!")
    assert bea.locator("form input").first.input_value() == "half-typed!"
    _sign_in(browser, demo_url, "ari", SECOND).context.close()
    page.context.close()


def test_a_reset_that_fails_after_the_list_is_lost_still_says_why(browser, demo_url):  # noqa: F811
    page = _sign_in(browser, demo_url)
    _settings(page, demo_url)
    _add(page, "cleo")
    _says(page, "cleo was added")
    row = _row(page, "cleo")
    held = _hold(page, "**/api/users/*/password", "POST")
    row.get_by_role("button", name="Reset password").click()
    for field in row.locator("form input").all():
        field.fill(SECOND)
    page.keyboard.press("Enter")
    _until(page, held)
    page.route("**/api/users", lambda r: r.abort())
    _press_again(_row(page, "guest"), "writer")
    page.locator("#users-list .text-fail").wait_for()
    held.pop().fulfill(status=409, json={"detail": "The reset was refused"})
    _says(page, "The reset was refused")
    page.context.close()


def test_the_list_loads_when_nothing_has_the_focus(browser, demo_url):  # noqa: F811
    page = _sign_in(browser, demo_url)
    page.add_init_script("Object.defineProperty(document, 'activeElement', { get: () => null })")
    _settings(page, demo_url)
    assert page.locator("#users-list .text-fail").count() == 0
    page.context.close()

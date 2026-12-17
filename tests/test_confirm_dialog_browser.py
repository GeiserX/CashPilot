"""Enter, Enter on a box row's Remove must not delete a node identity.

Remove on a box row asks twice: remove the container, then also delete its
data volume. With the browser's confirm() both questions had OK as the
default button, so Enter, Enter removed a Mysterium or Storj node and deleted
the volume that holds its identity, for good. askConfirm (app/static/js/app.js)
starts a dangerous question on Cancel, and the data question unlocks only when
the slug is typed.

This runs in Chromium against the seeded demo (tests/ui_browser.py). The
DELETE never reaches a box: the page's request is answered here, so the test
sees exactly what the dashboard would have sent. A native confirm() still in
the path is accepted, as Enter on its default OK button would.
"""

from __future__ import annotations

import json

import pytest

from tests.ui_browser import browser, demo_url, page, shot  # noqa: F401 -- fixtures

pytestmark = pytest.mark.timeout(600)

SLUG = "mysterium"
REMOVE = f'#service-detail-body [data-action="removeService"][data-a1="{SLUG}"]:not([data-a4])'
DIALOG = "dialog#ask-dialog"


def _record_deletes(tab):
    """Answer every DELETE of a service as a success, and return the list of their URLs."""
    sent = []

    def answer(route):
        if route.request.method != "DELETE":
            route.continue_()
            return
        sent.append(route.request.url)
        route.fulfill(
            status=200,
            content_type="application/json",
            body=json.dumps({"status": "removed", "containers": [f"cashpilot-{SLUG}"]}),
        )

    tab.route("**/api/services/**", answer)
    # Enter on a native confirm() presses its default button, OK.
    tab.on("dialog", lambda d: d.accept())
    return sent


def _open_detail(tab, url):
    tab.goto(f"{url}/")
    tab.wait_for_function("() => typeof CP !== 'undefined' && typeof CP.openServiceDetail === 'function'")
    tab.evaluate(f"CP.openServiceDetail('{SLUG}')")
    tab.locator(REMOVE).first.wait_for(state="visible")
    return tab.locator(REMOVE).first


def _with_volumes(sent):
    return [url for url in sent if "delete_volumes=true" in url]


def test_enter_enter_on_a_box_rows_remove_keeps_the_data(page, demo_url):  # noqa: F811
    sent = _record_deletes(page)
    remove = _open_detail(page, demo_url)
    remove.focus()
    page.keyboard.press("Enter")
    page.wait_for_timeout(300)
    opened = page.locator(DIALOG).evaluate("d => d.open") if page.locator(DIALOG).count() else False
    shot(page, "confirm-danger-remove")
    for _ in range(5):
        page.keyboard.press("Enter")
        page.wait_for_timeout(300)
    assert _with_volumes(sent) == [], f"Enter by reflex deleted the node's data: {sent}"
    # Cancel had the focus each time, so nothing at all was removed.
    assert sent == [], sent
    # Not passing by asking nothing: the question was shown.
    assert opened, "Remove asked no question"


def test_escape_closes_the_question_and_not_the_service_page(page, demo_url):  # noqa: F811
    sent = _record_deletes(page)
    remove = _open_detail(page, demo_url)
    remove.click()
    page.locator(DIALOG).wait_for(state="visible")
    page.keyboard.press("Escape")
    page.locator(DIALOG).wait_for(state="hidden")
    assert page.locator("#service-detail-modal.open").count() == 1, "Escape also closed the service page"
    assert page.evaluate("document.activeElement && document.activeElement.dataset.action") == "removeService"
    assert sent == []


def test_the_data_goes_only_once_the_slug_is_typed(page, demo_url):  # noqa: F811
    sent = _record_deletes(page)
    remove = _open_detail(page, demo_url)
    remove.click()
    dialog = page.locator(DIALOG)
    dialog.wait_for(state="visible")
    # The first question: remove the container. Its red button says yes.
    dialog.locator('[data-ask="yes"]').click()
    # The second: delete the data too. It starts on Cancel with Delete locked.
    typed = dialog.locator(".ask-typed-input")
    typed.wait_for(state="visible")
    delete = dialog.locator('[data-ask="yes"]')
    assert page.evaluate("document.activeElement.dataset.ask") == "no"
    assert delete.is_disabled()
    assert SLUG in dialog.locator(".ask-typed-label code").inner_text()
    typed.click()
    page.keyboard.press("Enter")
    page.wait_for_timeout(300)
    assert dialog.evaluate("d => d.open"), "Enter in an empty box answered the question"
    typed.type(SLUG[:-1])
    page.keyboard.press("Enter")
    page.wait_for_timeout(300)
    assert delete.is_disabled() and dialog.evaluate("d => d.open")
    assert sent == [], sent
    typed.type(SLUG[-1])
    assert delete.is_enabled()
    shot(page, "confirm-typed-delete-data")
    page.keyboard.press("Enter")
    page.wait_for_function("() => !document.getElementById('ask-dialog').open")
    page.wait_for_timeout(300)
    assert len(sent) == 1, sent
    assert _with_volumes(sent) == sent, f"the typed yes did not send the data delete: {sent}"


def test_a_plain_question_starts_on_ok(page, demo_url):  # noqa: F811
    _open_detail(page, demo_url)
    page.wait_for_timeout(500)  # the service page's fade-in, for the screenshot
    page.evaluate(
        "() => { window._asked = CP.askConfirm({ text: 'Redeploy mysterium on box-a with its saved settings?\\n"
        "The container is made again; its data volume stays.' }); }"
    )
    page.locator(DIALOG).wait_for(state="visible")
    assert page.evaluate("document.activeElement.dataset.ask") == "yes"
    # Above the service page, which stays open under it.
    assert page.locator("#service-detail-modal.open").count() == 1
    shot(page, "confirm-plain-redeploy")
    page.keyboard.press("Enter")
    assert page.evaluate("window._asked") is True


def test_worker_uninstall_link_is_only_shown_for_remote_workers(page, demo_url):  # noqa: F811
    page.goto(f"{demo_url}/fleet")
    button = page.locator(".btn-remove-worker").first
    dialog = page.locator(DIALOG)
    link = dialog.locator(".ask-text a")
    for name, client_id in [("remote", "w1"), ("local", "w2"), ("renamed", "local")]:
        # Exercise the same dialog repeatedly. A remote link must not survive reuse.
        button.evaluate(
            """(btn, [name, id]) => {
                btn.dataset.workerName = name;
                btn.dataset.workerClient = id;
                btn.click();
            }""",
            [name, client_id],
        )
        dialog.wait_for(state="visible")
        if name == "remote":
            assert link.is_visible()
            assert link.get_attribute("href").endswith("/uninstall/#a-fleet-every-machine-runs-its-own-uninstall")
            assert "uninstall the worker" in link.inner_text()
        else:
            assert link.count() == 0
        page.keyboard.press("Escape")
        dialog.wait_for(state="hidden")

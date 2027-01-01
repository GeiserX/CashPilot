"""Real Settings page, invented owner data and intercepted account API only."""

import pytest

from tests.ui_browser import browser, demo_url, page, shot  # noqa: F401

pytestmark = pytest.mark.timeout(600)
API = "/api/earnings/accounts"
IDS = ["opaque-source-alpha", "opaque-source-beta"]


def totals(n, earned):
    return {"balances": {"USD": n, "EUR": 0.000001}, "accrued_usd": earned, "unpriced": []}


def open_mapping(tab, url, *, linked=False, failure=None):
    sent = []
    accounts = [
        {
            "id": key,
            "platform": "Orbit",
            "source": name,
            "canonical_id": "shared-group" if linked else None,
            "account_id": f"account-{key}",
            "currency": "USD",
            "balance": 12,
            "first_date": "2026-01-01",
            "last_date": "2026-01-03",
        }
        for key, name in zip(IDS, ("Studio", "Cabin"), strict=True)
    ]
    accounts.append(dict(accounts[0], platform="Other", source="Loft", id="opaque-other", canonical_id=None))

    def respond(route):
        request = route.request
        if request.method == "GET":
            return route.fulfill(json={"accounts": accounts})
        data = request.post_data_json
        action = request.url.split("/")[-1]
        sent.append((action, data))
        if action == "apply":
            return route.fulfill(status=failure or 200, json={"ok": not failure})
        if failure == 500:
            return route.fulfill(status=500, json={"detail": "private diagnostic"})
        history = data["scope"] == "history"
        days = [
            {
                "date": f"2026-01-0{i + 1}",
                "before": totals(2 * balance, 2 if i else 0),
                "after": totals(balance, 1 if i else 0),
            }
            for i, balance in enumerate([10, 11, 12])
        ]
        return route.fulfill(
            json={
                "before": totals(24, 4),
                "after": totals(12, 2) if history else totals(24, 4),
                "changes": days if history else [],
                "effective_date": "2026-01-01" if history else "2026-01-04",
                "token": "reviewed-version",
            }
        )

    tab.route(f"**{API}**", respond)
    tab.goto(f"{url}/settings")
    assert tab.locator('a[href="#set-accounts"]').count() == 1
    card = tab.locator("#set-accounts")
    card.get_by_role("checkbox", name="Studio").wait_for()
    return card, sent


def test_owner_reviews_before_approval(page, demo_url):  # noqa: F811
    card, sent = open_mapping(page, demo_url)
    page.locator('a[href="#set-accounts"]').click()
    assert card.inner_text().count("12 USD") == 3
    first = card.get_by_role("checkbox", name="Studio")
    first.focus()
    assert sent == [] and card.get_by_role("checkbox", checked=True).count() == 0
    page.keyboard.press("Space")
    assert card.get_by_role("checkbox", name="Other").is_disabled()
    assert card.get_by_role("button", name="Preview").is_disabled()
    page.keyboard.press("Tab")
    page.keyboard.press("Space")
    page.keyboard.press("Tab")
    assert card.get_by_role("radio", name="Future").is_checked()
    page.keyboard.press("ArrowDown")
    page.keyboard.press("Tab")
    page.keyboard.press("Enter")
    review = card.locator("#mapping-review")
    review.wait_for()
    assert sent == [("preview", {"ids": IDS, "scope": "history"})]
    rows = review.locator("tbody tr").all_inner_texts()
    assert len(rows) == 4
    assert "earnings since the first reading" in rows[0]
    assert review.locator("tbody tr").first.locator("td").all_inner_texts() == [
        "0.000001 EUR\n24 USD",
        "0.000001 EUR\n12 USD",
        "4 USD",
        "2 USD",
    ]
    for i, row in enumerate(rows[1:]):
        assert f"2026-01-0{i + 1}" in row
        assert f"{20 + 2 * i} USD" in row and f"{10 + i} USD" in row
    review.evaluate("el => el.scrollIntoView({block:'center'})")
    shot(page, "account-history-dark")
    page.keyboard.press("Tab")
    assert page.evaluate("document.activeElement.innerText") == "Cancel"
    page.keyboard.press("Tab")
    page.keyboard.press("Enter")
    card.get_by_text("Saved", exact=False).wait_for()
    assert sent[1:] == [("apply", {"ids": IDS, "scope": "history", "token": "reviewed-version", "approve": True})]


def test_late_initial_summary_cannot_overwrite_approved_total(page, demo_url):  # noqa: F811
    # Hold the first response until the approval refresh has already rendered.
    page.add_init_script("""
        const fetchBeforeMapping = window.fetch;
        window.fetch = (url, ...args) => {
          if (!String(url).endsWith('/api/earnings/summary')) return fetchBeforeMapping(url, ...args);
          const response = total => ({ ok: true, json: async () => ({ total }) });
          if (window.finishInitialSummary) return Promise.resolve(response(12));
          return new Promise(resolve => { window.finishInitialSummary = () => resolve(response(24)); });
        };
    """)
    card, _ = open_mapping(page, demo_url)
    # Every wait_for_function here takes a function. Playwright runs a bare expression
    # through eval() again at each check, and the page's security policy blocks that.
    page.wait_for_function("() => typeof window.finishInitialSummary === 'function'")
    for name in ("Studio", "Cabin"):
        card.get_by_role("checkbox", name=name).check()
    card.get_by_role("radio", name="Include").check()
    card.get_by_role("button", name="Preview").click()
    card.get_by_role("button", name="Approve").click()
    card.get_by_text("Saved", exact=False).wait_for()
    page.wait_for_function("() => document.getElementById('topbar-total').textContent === CP.formatCurrency(12)")
    page.evaluate("window.finishInitialSummary()")
    assert page.locator("#topbar-total").inner_text() == page.evaluate("CP.formatCurrency(12)")


def test_future_cancel_and_selection_changes(page, demo_url):  # noqa: F811
    page.set_viewport_size({"width": 360, "height": 800})
    card, sent = open_mapping(page, demo_url)
    for name in ("Studio", "Cabin"):
        card.get_by_role("checkbox", name=name).check()
    preview = card.get_by_role("button", name="Preview")
    preview.click()
    review = card.locator("#mapping-review")
    review.get_by_text("2026-01-04", exact=False).wait_for()
    assert review.locator("tbody tr").count() == 1
    assert review.locator("tbody td").all_inner_texts() == [
        "0.000001 EUR\n24 USD",
        "0.000001 EUR\n24 USD",
        "4 USD",
        "4 USD",
    ]
    assert sent == [("preview", {"ids": IDS, "scope": "future"})]
    assert card.evaluate("e => e.scrollWidth <= e.clientWidth")
    review.evaluate("el => el.scrollIntoView({block:'center'})")
    shot(page, "account-future-narrow")
    card.get_by_role("radio", name="Include").check()
    assert not review.is_visible()
    preview.click()
    review.wait_for()
    card.get_by_role("checkbox", name="Studio").uncheck()
    assert not review.is_visible()
    card.get_by_role("checkbox", name="Studio").check()
    preview.click()
    card.get_by_role("button", name="Cancel").click()
    assert not review.is_visible()
    assert card.get_by_role("checkbox", checked=True).count() == 0
    assert [action for action, _ in sent] == ["preview"] * 3


@pytest.mark.parametrize("failure", [409, 500])
def test_separate_and_reject_failed_or_expired_preview(page, demo_url, failure):  # noqa: F811
    card, sent = open_mapping(page, demo_url, linked=True, failure=failure)
    card.get_by_role("checkbox", name="Cabin").check()
    card.get_by_role("button", name="Preview").click()
    if failure == 409:
        card.get_by_role("button", name="Approve").click()
        card.get_by_text("expired", exact=False).wait_for()
    else:
        card.get_by_text("Could not", exact=False).wait_for()
    assert sent[0] == ("preview", {"ids": [IDS[1]], "scope": "future"})
    assert len(sent) == (2 if failure == 409 else 1)
    assert not card.locator("#mapping-review").is_visible()
    assert "private diagnostic" not in card.inner_text()
    assert card.get_by_role("button", name="Preview").is_enabled()


def test_late_preview_cannot_restore_approval_after_an_edit(page, demo_url):  # noqa: F811
    card, sent = open_mapping(page, demo_url)
    for name in ("Studio", "Cabin"):
        card.get_by_role("checkbox", name=name).check()
    delayed = []

    def hold(route):
        delayed.append(route)
        page.evaluate("n => window.heldPreviews = n", len(delayed))

    page.route(f"**{API}/preview", hold)
    preview = card.get_by_role("button", name="Preview")
    preview.click()
    page.wait_for_function("() => window.heldPreviews === 1")
    card.get_by_role("radio", name="Include").check()
    preview.click()
    page.wait_for_function("() => window.heldPreviews === 2")
    response = dict(
        token="current",
        before=totals(24, 4),
        after=dict(totals(12, 2), unpriced=["Orbit"], accrued_native={"XMR": 0.125}),
        changes=[],
        effective_date="2026-01-01",
    )
    delayed[1].fulfill(json=response)
    review = card.locator("#mapping-review")
    review.get_by_text("0.125 XMR", exact=False).wait_for()
    assert "missing USD rates" in review.inner_text()
    with page.expect_event("requestfinished", predicate=lambda request: request == delayed[0].request):
        delayed[0].fulfill(json=dict(response, token="stale", effective_date="2026-01-04"))
    card.get_by_role("button", name="Approve").click()
    card.get_by_text("Saved", exact=False).wait_for()
    assert sent == [("apply", {"ids": IDS, "scope": "history", "token": "current", "approve": True})]

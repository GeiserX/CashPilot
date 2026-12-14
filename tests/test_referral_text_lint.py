"""scripts/referral_text_lint.py: the referral rule on everything a referral provider's card shows."""

import copy
import json
import pathlib
import re
import shutil

import pytest
import yaml

from scripts import referral_text_lint as lint

ROOT = pathlib.Path(__file__).resolve().parents[1]
SIGNUP = "https://link.repocket.com/b1zM"
DOMAINS = {"repocket.com"}
DOCS = "https://geiserx.github.io/CashPilot/guides/repocket/"

#: The real rules file, and a copy where Honeygain's hosts are only declared,
#: so its front page fails unless a test verifies it.
REAL_RULES = lint.load_rules(ROOT / "services")
RULES = {
    **copy.deepcopy(REAL_RULES),
    "account_hosts": {
        **REAL_RULES["account_hosts"],
        "honeygain": [
            {"host": "dashboard.honeygain.com", "status": "declared"},
            {"host": "www.honeygain.com", "status": "declared"},
        ],
    },
}


def provider(signup=SIGNUP, domains=DOMAINS, name="Repocket"):
    return lint.Provider(
        slug="x",
        name=name,
        signup=signup,
        canonical_signup=lint.canonical_url(signup),
        domains=frozenset(domains),
        signup_paths=(),
        front_page_hosts=frozenset(),
    )


def check(text, name="Repocket", signup=SIGNUP, domains=DOMAINS):
    return lint.check_text("t", text, provider(signup, domains, name))


def service_check(service, rules=RULES):
    return lint.check_service("s", service, rules)


def test_the_real_catalog_passes():
    found, checked = lint.lint(ROOT / "services")
    assert checked > 1000
    assert found == []


# ---------------------------------------------------------------------------
# canonical_url: one parser for every URL check.
# ---------------------------------------------------------------------------
@pytest.mark.parametrize(
    ("raw", "host", "path", "route"),
    [
        ("https://app.grass。io/x", "app.grass.io", "/x", None),
        ("https://app.grass．io/x", "app.grass.io", "/x", None),
        ("https://app.grass｡io/x", "app.grass.io", "/x", None),
        ("https://APP.Grass.IO./x", "app.grass.io", "/x", None),
        ("https://a.example:443/x", "a.example", "/x", None),
        ("https://a.example/%72egister", "a.example", "/register", None),
        ("https://a.example/./register", "a.example", "/register", None),
        ("https://a.example/x/..", "a.example", "/", None),
        ("https://a.example/x/../register", "a.example", "/register", None),
        ("https://a.example", "a.example", "/", None),
        ("https://a.example/#/payout?x=1", "a.example", "/", "/payout"),
        ("https://a.example/#/x/../%72egister", "a.example", "/", "/register"),
        ("https://a.example/#top", "a.example", "/", None),
    ],
)
def test_canonical_url_reads_an_address_as_a_browser_does(raw, host, path, route):
    url = lint.canonical_url(raw)
    assert url, url
    assert (url.host, url.path, url.route) == (host, path, route)


@pytest.mark.parametrize(
    "raw",
    [
        "http://a.example/x",
        "a.example/x",
        "https://user@a.example/x",
        "https://a.example:99999/x",
        "https://a.example:x/x",
        "https:///x",
        "javascript:alert(1)",
        # P5: what a browser may read differently is refused, not guessed at.
        "https://a.example\\@b.example/x",
        "https://a.example/x\\..\\register",
        "https://a.example/%2Fx",
        "https://a.example/x%2f..%2fregister",
        "https://a.example/%5Cregister",
        "https://a.example/payout;jsessionid=1",
        "https://a.example/#!/register",
        "https://bücher.example/x",
        "https://app.graß.io/x",
        "https://app.ｇrass.io/x",
        "https://[::1]/payout",
    ],
)
def test_canonical_url_refuses_what_is_not_a_plain_https_address(raw):
    url = lint.canonical_url(raw)
    assert isinstance(url, lint.Invalid) and not url


# ---------------------------------------------------------------------------
# Text a reader sees.
# ---------------------------------------------------------------------------
@pytest.mark.parametrize(
    ("text", "name"),
    [
        ("Sign in at app.repocket.com and copy the key.", "Repocket"),
        ("app.repocket.com에서 로그인하세요.", "Repocket"),
        (f'<a href="{SIGNUP}">Sign up:app.repocket.com</a>', "Repocket"),
        ("Open app.re<b>pocket</b>.com.", "Repocket"),
        ("로그인https://app.repocket.com/signup", "Repocket"),
        ("Open //app.repocket.com/x.", "Repocket"),
        ("Open //evil.example/x.", "Repocket"),
        ("Open https://localhost@app.repocket.com.", "Repocket"),
        ("Open http://localhost@evil.example.", "Repocket"),
        ("Open http://evil.example@localhost:4449.", "Repocket"),
        ("Go to Repocket.com/register.", "Repocket.com"),
        (f'<a data-href="{SIGNUP}" href="https://app.repocket.com">the app</a>', "Repocket"),
        (f"See {DOCS},https://evil.example/x", "Repocket"),
        (f"See {DOCS}x/@evil.example/", "Repocket"),
        (f'<a href="{SIGNUP}" title="app.repocket.com">Sign up</a>', "Repocket"),
        (f'Sign up with <a href="{SIGNUP}">https://evil.example/x</a>.', "Repocket"),
        (f'Sign up with <a href="{SIGNUP}">repocket.com</a>.', "Repocket"),
        ('See <a href="https://app.repocket.com/dashboard">the dashboard</a>.', "Repocket"),
        (f'See <a href="{SIGNUP}!">the signup</a>.', "Repocket"),
        (f"Sign up at {SIGNUP}X.", "Repocket"),
        (f"Sign up at x{SIGNUP}.", "Repocket"),
        ("Read https://evil.example/guide first.", "Repocket"),
        ("Visit www.example.org.", "Repocket"),
        ("Write to support@REPOCKET.COM.", "Repocket"),
        # Dots and percent-encoding a browser reads as plain ones.
        ("Sign in at app.repocket。com.", "Repocket"),
        ("Sign in at app.repocket．com.", "Repocket"),
        ("Sign in at app.%72epocket.com.", "Repocket"),
    ],
)
def test_an_address_beside_the_referral_link_fails(text, name):
    assert check(text, name), text


@pytest.mark.parametrize(
    "text",
    [
        f"See {DOCS} and {DOCS}#keys.",
        "The node answers at http://127.0.0.1:4449; open http://localhost:4449/x.",
        "Repocket pays monthly.",
    ],
)
def test_our_docs_and_local_addresses_pass(text):
    assert not check(text), check(text)


@pytest.mark.parametrize(
    "text",
    [
        f'Sign up with <a href="{SIGNUP}">this link</a>.',
        f'Sign up with <a href="{SIGNUP}">link.repocket.com/b1zM</a>.',
        f'Sign up with <a href="{SIGNUP}">{SIGNUP}</a>.',
        f"Sign up with {SIGNUP}.",
        "Sign up with link.repocket.com/b1zM, then sign in.",
        f"（{SIGNUP}）で登録",
        f'See <a href="{DOCS}">the guide</a>.',
    ],
)
def test_text_shown_in_every_state_holds_no_link_and_no_signup(text):
    """Catalog text shows whatever the service's state; only the signup section
    draws the referral link, and it hides it once the service is in use."""
    assert check(text), text


def test_the_schemeless_signup_url_with_a_query_fails():
    signup = "https://shop.deeper.network?sca_ref=12020100.q8Vxm3SliA"
    text = "Buy the box at shop.deeper.network?sca_ref=12020100.q8Vxm3SliA."
    assert check(text, "Deeper Network", signup, {"deeper.network"})


def test_the_provider_name_passes_only_standing_alone():
    def earn(text):
        return check(text, "Earn.fm", "https://earn.fm/ref/X", {"earn.fm"})

    assert not earn("Earn.fm pays monthly. I like Earn.fm.")
    assert not earn("報酬を受け取ります。Earn.fm は")
    assert earn("See Earn.fm/payouts.")
    assert earn("See earn.fm/payouts.")
    assert earn("See app.Earn.fm.")
    assert earn("See app.earn。fm.")


GRASS = {
    "slug": "grass",
    "name": "Grass",
    "website": "https://app.grass.io/register?referralCode=X",
    "referral": {"signup_url": "https://app.grass.io/register?referralCode=X", "code": "X"},
}


@pytest.mark.parametrize("address", ["app.grass。io", "app.%67rass.io", "www.getgrass.io", "getgrass.io/x"])
def test_full_width_percent_and_alias_hosts_fail(address):
    """The aliases come from the rules file: getgrass.io is Grass's too."""
    assert service_check({**GRASS, "description": f"Sign in at {address}."}, REAL_RULES)


def test_the_aliases_live_in_the_rules_file():
    from tests import referral_links

    assert REAL_RULES["provider_domains"]["grass"] == ["getgrass.io"]
    assert referral_links.ACCOUNT_DOMAINS["grass"] == ("getgrass.io",)


# ---------------------------------------------------------------------------
# Every string in a referral provider's service file, at any depth.
# ---------------------------------------------------------------------------
PROXYBASE = {
    "slug": "proxybase-xyz",
    "name": "ProxyBase",
    "website": "https://proxybase.xyz",
    "description": "Share bandwidth.",
    "referral": {"signup_url": "https://proxybase.xyz/?ref=GX", "code": "GX"},
    "cashout": {"dashboard_url": "https://proxybase.xyz/console"},
    "docker": {
        "image": "proxybase/proxybase:1.0",
        "env": [{"key": "API_URL", "default": "https://api.proxybase.xyz"}],
    },
}


def test_an_operational_config_default_passes():
    assert service_check(PROXYBASE) == []


def test_downloads_the_app_handles_pass_but_a_new_download_field_fails():
    binary = {"native": {"binaries": [{"os": "linux", "url": "https://proxybase.xyz/bin/node.tar.gz"}]}}
    installer = {"guest": {"macos": {"download": "https://proxybase.xyz/app.dmg"}}}
    page = {"guest": {"windows": {"download_page": "https://proxybase.xyz/download"}}}
    other = {"guest": {"linux": {"download_page": "https://proxybase.xyz/download"}}}
    assert service_check({**PROXYBASE, **binary}) == []
    assert service_check({**PROXYBASE, **installer}) == []
    assert service_check({**PROXYBASE, **page}) == []
    assert any("does not classify" in line for line in service_check({**PROXYBASE, **other}))


def test_a_provider_address_planted_in_a_shown_field_fails():
    assert service_check({**PROXYBASE, "description": "Get the key at proxybase.xyz/console."})


def test_a_provider_address_planted_in_an_unknown_field_fails():
    assert service_check({**PROXYBASE, "docker": {**PROXYBASE["docker"], "notes_for_users": ["proxybase.xyz/console"]}})


@pytest.mark.parametrize(
    "field",
    [
        {"landing_url": "https://proxybase.xyz/?ref=GX"},
        {"cashout": {"dashboard_url": "https://proxybase.xyz/?ref=GX", "help_url": "https://proxybase.xyz/help"}},
        {"mirror": "https://proxybase.xyz/?ref=GX"},
        {"payout": {"source": "https://proxybase.xyz/terms"}},
    ],
)
def test_a_new_unclassified_url_field_fails(field):
    found = service_check({**PROXYBASE, **field})
    assert any("does not classify" in line for line in found), found


def test_an_enum_named_like_a_source_is_text():
    assert service_check({**PROXYBASE, "payout": {"address_source": "app"}}) == []


HONEYGAIN = {
    "slug": "honeygain",
    "name": "Honeygain",
    "website": "https://www.honeygain.com",
    "referral": {"signup_url": "https://r.honeygain.me/SERGI0", "code": "SERGI0"},
    "cashout": {"dashboard_url": "https://dashboard.honeygain.com/payout/request"},
}
SIGNUP_HG = HONEYGAIN["referral"]["signup_url"]


def test_a_dashboard_url_in_a_claim_clause_fails():
    assert service_check(
        {**HONEYGAIN, "daily_reward": {"auto_claim": {"clause": "Claim at https://dashboard.honeygain.com/."}}}
    )


# Signup surfaces: exactly the signup URL, compared canonically.
@pytest.mark.parametrize(
    ("website", "ok"),
    [
        (SIGNUP_HG, True),
        ("https://R.HONEYGAIN.ME./SERGI0", True),
        ("https://r.honeygain.me/./SERGI0", True),
        ("https://www.honeygain.com", False),
        ("https://localhost/signup", False),
        (SIGNUP_HG + "!", False),
        (SIGNUP_HG + "?x=1", False),
        ("http://r.honeygain.me/SERGI0", False),
        ("https://r.honeygain.me:99999/SERGI0", False),
        ("Sign up at " + SIGNUP_HG, False),
    ],
)
def test_the_website_is_exactly_the_signup_url_where_it_shows(website, ok):
    found = service_check({**HONEYGAIN, "cashout": {}, "website": website})
    assert (found == []) is ok, found


def test_the_website_is_not_checked_where_the_dashboard_link_hides_it():
    assert HONEYGAIN["website"] != SIGNUP_HG
    assert service_check(HONEYGAIN) == []


# Account links: a page behind the sign-in, never the signup URL.
@pytest.mark.parametrize(
    "url",
    [
        "https://dashboard.honeygain.com",
        "https://dashboard.honeygain.com/",
        "https://www.honeygain.com",
        "https://dashboard.honeygain.com/signup",
        "https://dashboard.honeygain.com/Register/step-2",
        "https://dashboard.honeygain.com/r/abc",
        "https://dashboard.honeygain.com/referral?x=1",
        "https://dashboard.honeygain.com/invite",
        "https://dashboard.honeygain.com/#/",
        "https://dashboard.honeygain.com/#/signup",
        "https://dashboard.honeygain.com/SERGI0",
        "http://dashboard.honeygain.com/payout",
        "https://x@dashboard.honeygain.com/payout",
        "dashboard.honeygain.com/payout",
        # Codex's bypasses of the string checks.
        "https://dashboard.honeygain.com/signup#/dashboard",
        "https://dashboard.honeygain.com/%72egister",
        "https://dashboard.honeygain.com/./register",
        "https://dashboard.honeygain.com/x/..",
        "https://dashboard.honeygain.com/#/register?ref=OTHER",
        "https://dashboard.honeygain.com:99999/payout",
        "https://dashboard.honeygain.com./",
        "https://dashboard.honeygain。com/",
        # P4: the referral link itself, and hosts the rules do not list.
        SIGNUP_HG,
        "https://r.honeygain.me/OTHER",
        "https://outside.example/payout",
        "https://[::1]/payout",
        "https://dashboard.honeygain.com:8443/payout",
        "https://honeygain.com.outside.example/payout",
        # P5: a query naming a signup, and forms the parser refuses.
        "https://dashboard.honeygain.com/payout?ref=OTHER",
        "https://dashboard.honeygain.com/payout?invite=1",
        "https://dashboard.honeygain.com/#/payout?signup=1",
        "https://dashboard.honeygain.com/payout%2F..%2Fsignup",
        "https://dashboard.honeygain.com/payout;x=1",
        "https://dashboard.honeygain.com/#!/payout",
        "https://dashboard.honeygain.com\\payout",
    ],
)
@pytest.mark.parametrize("field", ["dashboard", "daily_reward", "device_link", "support", "obligation"])
def test_an_account_link_to_a_front_or_signup_page_fails(url, field):
    service = {
        "dashboard": {**HONEYGAIN, "cashout": {"dashboard_url": url}},
        "daily_reward": {**HONEYGAIN, "daily_reward": {"url": url}},
        "device_link": {**HONEYGAIN, "device_link": {"url": url}},
        "support": {**HONEYGAIN, "support_url": url},
        "obligation": {**HONEYGAIN, "obligations": [{"id": "x", "url": url}]},
    }[field]
    assert service_check(service), (field, url)


@pytest.mark.parametrize(
    "url",
    [
        "https://dashboard.honeygain.com/payout/request",
        "https://dashboard.honeygain.com/signups",
        "https://www.honeygain.com/contact",
    ],
)
def test_an_account_link_behind_the_sign_in_passes(url):
    service = {
        **HONEYGAIN,
        "cashout": {"dashboard_url": url},
        "support_url": url,
        "obligations": [{"id": "x", "url": url}],
    }
    assert service_check(service) == []


def test_earnfm_payout_route_passes():
    earnfm = {
        "slug": "earnfm",
        "name": "Earn.fm",
        "website": "https://earn.fm",
        "referral": {"signup_url": "https://earn.fm/ref/SERGG8I5", "code": "SERGG8I5"},
        "cashout": {"dashboard_url": "https://app.earn.fm/#/payout"},
    }
    assert service_check(earnfm) == []
    assert service_check({**earnfm, "cashout": {"dashboard_url": "https://app.earn.fm/#/register?ref=OTHER"}})


# Account hosts: verified (checked signed out, with evidence) or declared.
def verified(slug, host, seen=None):
    entry = {
        "host": host,
        "status": "verified",
        "date": "2026-12-14",
        "evidence": {"url": seen or f"https://{host}/", "shows": "a sign-in form"},
    }
    others = [e for e in RULES["account_hosts"].get(slug) or [] if e["host"] != host]
    return {**RULES, "account_hosts": {**RULES["account_hosts"], slug: [*others, entry]}}


def refused(tmp_path, rules):
    (tmp_path / lint.RULES_FILE).write_text(yaml.safe_dump(rules), encoding="utf-8")
    with pytest.raises(ValueError):
        lint.load_rules(tmp_path)


def test_a_front_page_passes_only_on_a_verified_host():
    front = {**HONEYGAIN, "daily_reward": {"url": "https://dashboard.honeygain.com/"}}
    assert service_check(front)
    assert service_check(front, verified("honeygain", "dashboard.honeygain.com")) == []
    # Verified for another provider, or another host: still the front page.
    assert service_check(front, verified("bytebenefit", "dashboard.honeygain.com"))
    assert service_check(front, verified("honeygain", "www.honeygain.com"))
    # Verification covers the front page only, never a signup path on it.
    signup = {**HONEYGAIN, "daily_reward": {"url": "https://dashboard.honeygain.com/#/signup"}}
    assert service_check(signup, verified("honeygain", "dashboard.honeygain.com"))


def test_a_front_page_on_a_declared_host_fails():
    """Control: declared means taken from the catalog, never checked signed out."""
    assert RULES["account_hosts"]["honeygain"][0] == {"host": "dashboard.honeygain.com", "status": "declared"}
    front = {**HONEYGAIN, "cashout": {"dashboard_url": "https://dashboard.honeygain.com/"}}
    assert service_check(front)


def test_a_deep_path_on_a_declared_host_passes():
    """Control: a page behind the sign-in needs only a listed host."""
    deep = {**HONEYGAIN, "cashout": {"dashboard_url": "https://dashboard.honeygain.com/payout/request"}}
    assert service_check(deep) == []


def test_a_front_page_needs_the_front_page_as_evidence():
    """Kryptex was checked at /login; its front page is a landing page with a signup."""
    front = {**HONEYGAIN, "daily_reward": {"url": "https://dashboard.honeygain.com/"}}
    deep_seen = verified("honeygain", "dashboard.honeygain.com", "https://dashboard.honeygain.com/login")
    assert service_check(front, deep_seen)
    assert service_check({**front, "daily_reward": {"url": "https://dashboard.honeygain.com/payout"}}, deep_seen) == []
    kryptex = lint.provider_of(
        {"slug": "kryptex-xmr", "referral": {"signup_url": "https://www.kryptex.com/?ref=x", "code": "x"}}, REAL_RULES
    )
    assert any(host == "www.kryptex.com" for host in kryptex.account_hosts)
    assert all(host != "www.kryptex.com" for host in kryptex.front_page_hosts)


@pytest.mark.parametrize("missing", ["date", "url", "shows"])
def test_a_verified_host_without_evidence_is_refused(tmp_path, missing):
    rules = verified("honeygain", "dashboard.honeygain.com")
    entry = rules["account_hosts"]["honeygain"][-1]
    if missing == "date":
        del entry["date"]
    else:
        del entry["evidence"][missing]
    refused(tmp_path, rules)


@pytest.mark.parametrize("status", [None, "", "checked", "Verified"])
def test_an_account_host_without_a_known_status_is_refused(tmp_path, status):
    # Full evidence, so only the status can refuse it.
    entry = {**verified("honeygain", "dashboard.honeygain.com")["account_hosts"]["honeygain"][-1]}
    entry.pop("status")
    if status is not None:
        entry["status"] = status
    refused(tmp_path, {**RULES, "account_hosts": {"honeygain": [entry]}})


def test_evidence_from_another_host_is_refused(tmp_path):
    refused(tmp_path, verified("honeygain", "dashboard.honeygain.com", "https://www.honeygain.com/"))


def test_the_old_account_only_list_is_refused(tmp_path):
    """A stale copy of the rules must fail, not lose its front pages quietly."""
    refused(tmp_path, {**RULES, "account_only_hosts": {}})


def test_every_real_verified_host_has_evidence():
    entries = [entry for hosts in REAL_RULES["account_hosts"].values() for entry in hosts]
    statuses = {entry["status"] for entry in entries}
    assert statuses <= {"verified", "declared"}
    real = [entry for entry in entries if entry["status"] == "verified"]
    assert any(entry["host"] == "www.kryptex.com" for entry in real)
    for entry in real:
        assert str(entry["date"]).strip()
        assert all(str(entry["evidence"][key]).strip() for key in ("url", "shows"))


# Signup, invite and landing paths per provider.
def provider_service(slug, signup, **extra):
    return {"slug": slug, "name": slug, "website": signup, "referral": {"signup_url": signup, "code": "C"}, **extra}


@pytest.mark.parametrize(
    ("slug", "signup", "red", "green"),
    [
        (
            "earnapp",
            "https://earnapp.com/i/TSMD9wSm",
            "https://earnapp.com/i/OTHER",
            "https://earnapp.com/r/${EARNAPP_UUID}",
        ),
        (
            "passiveapp",
            "https://www.passiveapp.com/r/C",
            "https://www.passiveapp.com/i/OTHER",
            "https://www.passiveapp.com/dashboard",
        ),
        (
            "uprock",
            "https://link.uprock.com/i/33e8492e",
            "https://link.uprock.com/i/OTHER",
            "https://link.uprock.com/account",
        ),
        ("nodle", "https://join.nodle.com/p/C", "https://join.nodle.com/p/OTHER", "https://join.nodle.com/account"),
        ("wipter", "https://wipter.com/register?via=C", "https://wipter.com/en", "https://wipter.com/dashboard"),
    ],
)
def test_each_providers_own_paths(slug, signup, red, green):
    assert service_check(provider_service(slug, signup, device_link={"url": red}))
    assert service_check(provider_service(slug, signup, device_link={"url": green})) == []


def test_a_default_path_dropped_for_one_provider_still_counts_for_the_rest():
    assert service_check({**HONEYGAIN, "device_link": {"url": "https://dashboard.honeygain.com/r/${UUID}"}})


def test_the_signup_paths_live_in_the_catalog_data(tmp_path):
    assert "/signup" in RULES["signup_paths"]["default"]
    assert RULES["signup_paths"]["providers"]["earnapp"] == {"add": ["/i/*"], "drop": ["/r/*"]}
    with pytest.raises(FileNotFoundError):
        lint.load_rules(tmp_path)
    (tmp_path / lint.RULES_FILE).write_text("signup_paths: {}\n", encoding="utf-8")
    with pytest.raises(ValueError):
        lint.load_rules(tmp_path)


# Citations: only the declared source fields and rating text.
def test_a_citation_may_name_the_provider():
    terms = "https://www.honeygain.com/terms-of-use/"
    cited = {
        **HONEYGAIN,
        "rating": {"cons": [{"text": "See honeygain.com/terms.", "source": terms}]},
        "obligations": [{"id": "x", "source": terms}],
        "mining": {"dev_fee_source": terms},
        "daily_reward": {"source": terms, "auto_claim": {"source": terms}},
        "requirements": {"proxy_risk": {"source": terms}},
    }
    assert service_check(cited) == []
    assert not lint.RATING_TEXT.match("rating.notes.longevity")
    assert lint.RATING_TEXT.match("rating.cons.2.text")


def test_every_class_is_disjoint_and_every_exclusion_names_a_reason():
    classes = [lint.SIGNUP_FIELDS, lint.ACCOUNT_LINKS, lint.CITATIONS, set(lint.EXCLUDED)]
    assert sum(len(c) for c in classes) == len(set().union(*classes))
    assert all(reason.strip() for reason in lint.EXCLUDED.values())


# ---------------------------------------------------------------------------
# How the app draws citations.
# ---------------------------------------------------------------------------
HELPER = """  function citationLink(url, labelHtml, kind) {
    const cls = { rules: 'mw-rules' }[kind] || 'citation-link';
    return `<a class="${cls}" href="${escapeHtml(url)}">${labelHtml}</a>`;
  }
"""


def web_app(tmp_path, js=HELPER, en=None):
    root = tmp_path / "web"
    (root / "app/static/js").mkdir(parents=True)
    (root / "app/i18n").mkdir(parents=True)
    (root / "app/templates").mkdir(parents=True)
    (root / "app/static/js/app.js").write_text(js, encoding="utf-8")
    (root / "app/i18n/en.json").write_text(json.dumps(en or {"a": "plain"}), encoding="utf-8")
    return root


def test_the_render_check_passes_on_a_clean_app(tmp_path):
    assert lint.check_renderers(web_app(tmp_path)) == []


@pytest.mark.parametrize(
    ("js", "en", "says"),
    [
        ("const x = 1;\n", None, "citationLink"),
        (HELPER.replace("'citation-link'", "'btn btn-primary'"), None, "primary class 'btn-primary'"),
        (HELPER.replace("'mw-rules'", "'cta'"), None, "primary class 'cta'"),
        (HELPER.replace("'citation-link'", "'primary'"), None, "primary class 'primary'"),
        (HELPER + 'x = `<a href="${escapeHtml(item.source)}">`;\n', None, "without citationLink()"),
        (HELPER + 'x = `<a href="${mining.dev_fee_source}">`;\n', None, "without citationLink()"),
        (HELPER + 'x = `<button data-url="${escapeHtml(devFeeSource)}">`;\n', None, "without citationLink()"),
        (HELPER, {"k": '<a href="{url}">source</a>'}, "render it with citationLink()"),
        (HELPER, {"k": '<a class="btn btn-primary" href="{base}/x">x</a>'}, "primary button"),
    ],
)
def test_the_render_check_goes_red(tmp_path, js, en, says):
    found = lint.check_renderers(web_app(tmp_path, js, en))
    assert any(says in line for line in found), found


def test_the_render_check_never_passes_by_finding_nothing(tmp_path):
    assert lint.check_renderers(tmp_path)
    root = web_app(tmp_path)
    (root / "app/i18n/en.json").unlink()
    assert any("no translation files" in line for line in lint.check_renderers(root))


def test_this_app_draws_every_citation_through_its_helper():
    assert lint.check_renderers(ROOT) == []


def test_the_old_rating_markup_would_fail(tmp_path):
    """The rating line's link used to live in the translation (app.rating.cited_html)."""
    root = web_app(tmp_path, en={"app.rating.cited_html": '<a href="{url}" target="_blank">source</a>, checked {date}'})
    assert any("app.rating.cited_html" in line for line in lint.check_renderers(root))


# ---------------------------------------------------------------------------
# The catalog on disk.
# ---------------------------------------------------------------------------
def test_service_files_are_found_like_the_web_loader(tmp_path):
    (tmp_path / "_i18n").mkdir()
    shutil.copy(ROOT / "services" / lint.RULES_FILE, tmp_path)
    (tmp_path / "bandwidth" / "nested").mkdir(parents=True)
    (tmp_path / "bandwidth" / "nested" / "honeygain.yaml").write_text(
        yaml.safe_dump({**HONEYGAIN, "description": "Open dashboard.honeygain.com."}), encoding="utf-8"
    )
    (tmp_path / "_drafts").mkdir()
    (tmp_path / "_drafts" / "x.yml").write_text(yaml.safe_dump({**HONEYGAIN, "slug": "draft"}), encoding="utf-8")
    found, _ = lint.lint(tmp_path)
    assert found and all(line.startswith("bandwidth/nested/honeygain.yaml ") for line in found), found


def test_a_catalog_without_the_rules_file_fails_with_a_message(tmp_path, capsys):
    (tmp_path / "_i18n").mkdir()
    assert lint.main([str(tmp_path)]) == 1
    assert lint.RULES_FILE in capsys.readouterr().out


def test_a_lint_that_reads_nothing_fails(tmp_path, capsys):
    # A clean app beside the catalog, so only the zero-strings guard can fail it.
    services = web_app(tmp_path) / "services"
    (services / "_i18n").mkdir(parents=True)
    shutil.copy(ROOT / "services" / lint.RULES_FILE, services)
    assert lint.main([str(services)]) == 1
    out = capsys.readouterr().out
    assert "read no strings" in out
    assert ", 0 violations" in out


def test_a_service_file_that_cannot_be_read_is_named(tmp_path, capsys):
    (tmp_path / "_i18n").mkdir()
    shutil.copy(ROOT / "services" / lint.RULES_FILE, tmp_path)
    broken = tmp_path / "bandwidth" / "broken.yml"
    broken.mkdir(parents=True)  # a directory: reading it raises OSError
    assert lint.main([str(tmp_path)]) == 1
    out = capsys.readouterr().out
    assert f"cannot read {broken}:" in out
    assert lint.RULES_FILE not in out


def test_a_planted_violation_in_a_translation_fails(tmp_path):
    services = tmp_path / "services"
    shutil.copytree(ROOT / "services", services)
    de = services / "_i18n" / "de.yml"
    strings = yaml.safe_load(de.read_text(encoding="utf-8"))
    key = next(k for k in strings if k.startswith("repocket.") and k.endswith(".description"))
    strings[key]["text"] += " Oder gehe zu app.repocket.com."
    de.write_text(yaml.safe_dump(strings, allow_unicode=True), encoding="utf-8")
    found, _ = lint.lint(services)
    assert any(re.search(rf"{re.escape(key)}(?!\w).*(?<![\w.-])app\.repocket\.com(?![\w-])", line) for line in found), (
        found
    )


# ---------------------------------------------------------------------------
# P4: an account link sits on a host the rules list for its provider.
# ---------------------------------------------------------------------------
REPOCKET = {
    "slug": "repocket",
    "name": "Repocket",
    "website": "https://link.repocket.com/b1zM",
    "referral": {"signup_url": "https://link.repocket.com/b1zM", "code": "b1zM"},
    "cashout": {"dashboard_url": "https://app.repocket.com/dashboard/wallet"},
}


def test_repocket_real_account_link_passes():
    assert service_check(REPOCKET) == []


@pytest.mark.parametrize(
    "url",
    [
        "https://link.repocket.com/x9Q",  # another referrer's invite code
        "https://link.repocket.com/b1zM",  # our own invite, as an account link
        "https://outside.example/payout",
        "https://[::1]/payout",
        "https://app.repocket.com:8443/dashboard/wallet",
        "https://www.repocket.com/dashboard",  # its domain, but a host the rules do not list
    ],
)
def test_an_account_link_off_the_listed_hosts_fails(url):
    assert service_check({**REPOCKET, "cashout": {"dashboard_url": url}}), url


def test_the_dashboard_cannot_vouch_for_its_own_host():
    """A dashboard on another domain does not make that domain the provider's."""
    planted = {**REPOCKET, "cashout": {"dashboard_url": "https://outside.example/payout"}}
    assert "outside.example" not in lint.provider_of(planted, RULES).domains


def test_an_account_host_must_be_a_host_name(tmp_path):
    entry = {"host": "https://app.repocket.com/", "status": "declared"}
    refused(tmp_path, {**RULES, "account_hosts": {"repocket": [entry]}})
    # A bare host string, the old form, carries no status.
    refused(tmp_path, {**RULES, "account_hosts": {"repocket": ["app.repocket.com"]}})


# ---------------------------------------------------------------------------
# P5: visible text is read after NFKC and case folding.
# ---------------------------------------------------------------------------
@pytest.mark.parametrize("address", ["app.graß.io", "app.ｇrass.io", "ＡＰＰ.ＧＲＡＳＳ.ＩＯ/x", "app.GRASS.io"])
def test_folded_and_full_width_hosts_fail(address):
    assert lint.check_text("t", f"Open {address} to cash out.", lint.provider_of(GRASS, RULES)), address


def test_our_docs_after_a_full_width_colon_pass():
    text = "详见：https://geiserx.github.io/CashPilot/guides/repocket/#setup"
    assert check(text) == []


# ---------------------------------------------------------------------------
# Fragment routes: documented single-page app routes only (spa_routes).
# ---------------------------------------------------------------------------
def service_with(slug, signup, url, website=None):
    return {
        "slug": slug,
        "name": slug,
        "website": website or signup,
        "referral": {"signup_url": signup, "code": "CODE1234"},
        "cashout": {"dashboard_url": url},
    }


KRYPTEX_SIGNUP = "https://www.kryptex.com/?ref=CODE1234"
EARNFM_SIGNUP = "https://earn.fm/ref/CODE1234"
REPOCKET_SIGNUP = "https://link.repocket.com/CODE1234"


@pytest.mark.parametrize(
    ("slug", "signup", "url"),
    [
        # A route on the root still loads the root: no documented route there.
        ("kryptex-xmr", KRYPTEX_SIGNUP, "https://www.kryptex.com/#/dashboard"),
        ("repocket", REPOCKET_SIGNUP, "https://app.repocket.com/#/wallet"),
        # The ambiguity checks of a path, on the route.
        ("earnfm", EARNFM_SIGNUP, "https://app.earn.fm/#/signup%2Fstep"),
        ("earnfm", EARNFM_SIGNUP, "https://app.earn.fm/#/register;mode=foo"),
        ("earnfm", EARNFM_SIGNUP, "https://app.earn.fm/#/payout%2F..%2Fregister"),
        # A documented route on another host, and an undocumented route on its host.
        ("earnfm", EARNFM_SIGNUP, "https://earn.fm/#/payout"),
        ("earnfm", EARNFM_SIGNUP, "https://app.earn.fm/#/settings"),
    ],
)
def test_an_undocumented_or_ambiguous_fragment_route_fails(slug, signup, url):
    assert service_check(service_with(slug, signup, url), REAL_RULES), url


def test_a_documented_fragment_route_passes():
    assert service_check(service_with("earnfm", EARNFM_SIGNUP, "https://app.earn.fm/#/payout"), REAL_RULES) == []
    # The documented route exactly: another spelling is another route.
    assert service_check(service_with("earnfm", EARNFM_SIGNUP, "https://app.earn.fm/#/payout/"), REAL_RULES)
    # Honeygain documents no route, so its "#/payout" is not an account page we checked.
    assert service_check({**HONEYGAIN, "cashout": {"dashboard_url": "https://dashboard.honeygain.com/#/payout"}})


def test_every_real_spa_route_has_evidence():
    routes = [entry for entries in REAL_RULES["spa_routes"].values() for entry in entries]
    assert routes, "no fragment route is documented"
    for entry in routes:
        assert lint._iso_date(entry["date"]) and entry["evidence"]["url"] and entry["evidence"]["shows"]


def spa(entry):
    return {**RULES, "spa_routes": {"earnfm": [entry]}}


GOOD_ROUTE = {
    "host": "app.earn.fm",
    "route": "/payout",
    "date": "2026-12-14",
    "evidence": {"url": "https://app.earn.fm/#/payout", "shows": "a sign-in form"},
}


@pytest.mark.parametrize(
    "change",
    [
        {"date": "yesterday"},
        {"date": "2026-13-01"},
        {"date": ""},
        {"route": "/"},
        {"route": "payout"},
        {"host": "https://app.earn.fm/"},
        {"evidence": {"url": "https://app.earn.fm/#/payout"}},
        {"evidence": {"url": "https://app.earn.fm/#/other", "shows": "a sign-in form"}},
        {"evidence": {"url": "https://earn.fm/#/payout", "shows": "a sign-in form"}},
        {"evidence": {"url": "https://app.earn.fm:8443/#/payout", "shows": "a sign-in form"}},
    ],
)
def test_a_spa_route_without_its_own_evidence_is_refused(tmp_path, change):
    refused(tmp_path, spa({**GOOD_ROUTE, **change}))


@pytest.mark.parametrize("url", [GOOD_ROUTE["evidence"]["url"], "https://app.earn.fm:443/#/payout"])
def test_a_spa_route_with_its_evidence_loads(tmp_path, url):
    entry = {**GOOD_ROUTE, "evidence": {**GOOD_ROUTE["evidence"], "url": url}}
    (tmp_path / lint.RULES_FILE).write_text(yaml.safe_dump(spa(entry)), encoding="utf-8")
    assert lint.load_rules(tmp_path)["spa_routes"]["earnfm"][0]["route"] == "/payout"


def test_a_key_written_twice_in_the_rules_is_refused(tmp_path):
    """The plain loader keeps the second signup_paths and drops the first."""
    text = yaml.safe_dump(RULES) + "signup_paths:\n  default: [/signup]\n"
    assert yaml.safe_load(text)["signup_paths"] == {"default": ["/signup"]}
    (tmp_path / lint.RULES_FILE).write_text(text, encoding="utf-8")
    with pytest.raises(ValueError, match="'signup_paths' is written twice"):
        lint.load_rules(tmp_path)


def test_rules_with_aliases_and_merges_still_load(tmp_path):
    text = yaml.safe_dump({k: v for k, v in RULES.items() if k != "signup_paths"}) + (
        "base: &paths [/signup, /register]\n"
        "extra: &extra {providers: {earnfm: {add: [/x]}}}\n"
        "signup_paths:\n  <<: *extra\n  default: *paths\n"
    )
    (tmp_path / lint.RULES_FILE).write_text(text, encoding="utf-8")
    loaded = lint.load_rules(tmp_path)["signup_paths"]
    assert loaded == {"providers": {"earnfm": {"add": ["/x"]}}, "default": ["/signup", "/register"]}


def test_rules_with_a_merge_inside_a_merged_mapping_still_load(tmp_path):
    """PyYAML flattens a merged node in place, so a check run after that saw the
    inherited `default` and its override in `paths` as one key written twice."""
    text = yaml.safe_dump({k: v for k, v in RULES.items() if k != "signup_paths"}) + (
        "templates:\n"
        "  base: &base {default: [/signup], providers: {}}\n"
        "  wrapper:\n"
        "    paths: &paths {<<: *base, default: [/register]}\n"
        "signup_paths: {<<: *paths, default: [/signup, /register]}\n"
    )
    assert yaml.safe_load(text)["signup_paths"]["default"] == ["/signup", "/register"]
    (tmp_path / lint.RULES_FILE).write_text(text, encoding="utf-8")
    rules = lint.load_rules(tmp_path)
    assert rules["signup_paths"] == {"default": ["/signup", "/register"], "providers": {}}
    assert rules["templates"]["wrapper"]["paths"] == {"default": ["/register"], "providers": {}}


@pytest.mark.parametrize(
    ("text", "line"),
    [
        # A key written twice in a mapping that is itself merged elsewhere.
        ("base: &base\n  default: [/signup]\n  default: [/register]\nsignup_paths: {<<: *base}\n", 3),
        # A key written twice next to a merge.
        ("base: &base {providers: {}}\nsignup_paths:\n  <<: *base\n  default: [/a]\n  default: [/b]\n", 5),
    ],
)
def test_a_key_written_twice_beside_a_merge_is_refused(tmp_path, text, line):
    rest = yaml.safe_dump({k: v for k, v in RULES.items() if k != "signup_paths"})
    (tmp_path / lint.RULES_FILE).write_text(rest + text, encoding="utf-8")
    offset = rest.count("\n")
    with pytest.raises(ValueError, match=rf":{offset + line}: the key 'default' is written twice"):
        lint.load_rules(tmp_path)


@pytest.mark.parametrize(
    ("written", "ok"),
    [("2026-12-14", True), ("'2026-12-14'", True), ("2026-12-14T10:00:00Z", False), ("'2026-12-14T10:00:00Z'", False)],
)
def test_a_date_is_a_date_quoted_or_not_but_never_a_timestamp(tmp_path, written, ok):
    rules = verified("honeygain", "dashboard.honeygain.com")
    rules["account_hosts"]["honeygain"][-1]["date"] = "DATE_HERE"
    text = yaml.safe_dump(rules).replace("DATE_HERE", written)
    (tmp_path / lint.RULES_FILE).write_text(text, encoding="utf-8")
    if ok:
        assert lint.load_rules(tmp_path)
    else:
        with pytest.raises(ValueError, match="date"):
            lint.load_rules(tmp_path)


# ---------------------------------------------------------------------------
# Root evidence is the plain root, and the date is a date.
# ---------------------------------------------------------------------------
@pytest.mark.parametrize(
    "seen",
    [
        "https://dashboard.honeygain.com:8443/",
        "https://dashboard.honeygain.com/?action=login",
        "https://dashboard.honeygain.com/#login",
        "https://dashboard.honeygain.com/#/",
    ],
)
def test_root_evidence_must_be_the_plain_root(seen):
    front = {**HONEYGAIN, "daily_reward": {"url": "https://dashboard.honeygain.com/"}}
    assert service_check(front, verified("honeygain", "dashboard.honeygain.com", seen)), seen


@pytest.mark.parametrize("date", ["yesterday", "2026-13-01", "14/12/2026", "2026-12-14T10:00", "  "])
def test_a_verified_host_needs_an_iso_date(tmp_path, date):
    rules = verified("honeygain", "dashboard.honeygain.com")
    rules["account_hosts"]["honeygain"][-1]["date"] = date
    refused(tmp_path, rules)


# ---------------------------------------------------------------------------
# CodeRabbit on Desktop #565: paths, routes, queries, slugs and attributes.
# ---------------------------------------------------------------------------
@pytest.mark.parametrize(
    ("raw", "path"),
    [
        ("https://earn.fm//ref/CODE1234", "//ref/CODE1234"),
        ("https://earn.fm/a//b/../c", "/a//c"),
        ("https://earn.fm/a/./b/", "/a/b/"),
        ("https://earn.fm", "/"),
        ("https://earn.fm/x/..", "/"),
    ],
)
def test_a_path_keeps_its_empty_segments(raw, path):
    assert lint.canonical_url(raw).path == path


def test_a_doubled_slash_is_not_the_signup_path():
    earnfm = lint.provider_of(service_with("earnfm", EARNFM_SIGNUP, "https://app.earn.fm/#/payout"), REAL_RULES)
    assert lint.check_signup_field("w", EARNFM_SIGNUP, earnfm) == []
    assert lint.check_signup_field("w", "https://earn.fm//ref/CODE1234", earnfm)


@pytest.mark.parametrize(
    "url",
    [
        # The documented route on another HTTP path than its evidence.
        "https://app.earn.fm/account#/payout",
        "https://app.earn.fm//#/payout",
        # "#/" on a deep path is a route nobody documented.
        "https://app.earn.fm/account#/",
    ],
)
def test_a_spa_route_holds_only_on_its_evidenced_path(url):
    assert service_check(service_with("earnfm", EARNFM_SIGNUP, url), REAL_RULES), url


def test_a_deep_path_with_an_empty_route_needs_evidence():
    assert service_check({**HONEYGAIN, "cashout": {"dashboard_url": "https://dashboard.honeygain.com/payout#/"}})
    assert service_check({**HONEYGAIN, "cashout": {"dashboard_url": "https://dashboard.honeygain.com/payout"}}) == []


@pytest.mark.parametrize(
    ("query", "bad"),
    [
        ("view=refresh", False),
        ("tab=joined&sort=preferences", False),
        ("ref=OTHER", True),
        ("sca_ref=1", True),
        ("referralCode=X", True),
        ("inviteCode=X", True),
        ("next=/sign-up", True),
        ("signUp", True),
        ("x=1&r%65f=OTHER", True),
    ],
)
def test_a_query_is_read_word_by_word(query, bad):
    for url in (f"https://dashboard.honeygain.com/payout?{query}", f"https://app.earn.fm/#/payout?{query}"):
        slug = "earnfm" if "earn.fm" in url else "honeygain"
        service = (
            service_with(slug, EARNFM_SIGNUP, url)
            if slug == "earnfm"
            else {**HONEYGAIN, "cashout": {"dashboard_url": url}}
        )
        assert bool(service_check(service, REAL_RULES)) is bad, url


def test_a_repeated_slug_fails_and_both_files_are_linted(tmp_path):
    (tmp_path / "_i18n").mkdir()
    shutil.copy(ROOT / "services" / lint.RULES_FILE, tmp_path)
    (tmp_path / "a").mkdir()
    (tmp_path / "b").mkdir()
    bad_a = {**HONEYGAIN, "description": "Open dashboard.honeygain.com."}
    bad_b = {**HONEYGAIN, "notes": "Or go to www.honeygain.com."}
    (tmp_path / "a" / "honeygain.yml").write_text(yaml.safe_dump(bad_a), encoding="utf-8")
    (tmp_path / "b" / "honeygain.yml").write_text(yaml.safe_dump(bad_b), encoding="utf-8")
    found, _ = lint.lint(tmp_path)
    assert any("a/honeygain.yml" in line and "b/honeygain.yml" in line for line in found), found
    assert any(line.startswith("a/honeygain.yml ") and "description" in line for line in found), found
    assert any(line.startswith("b/honeygain.yml ") and "notes" in line for line in found), found


def test_a_citation_attribute_split_over_two_lines_fails(tmp_path):
    js = HELPER + 'const a = 1;\nx = `<button data-url="\n  ${escapeHtml(item.source)}">`;\n'
    found = lint.check_renderers(web_app(tmp_path, js))
    line = HELPER.count("\n") + 2
    assert any(f"app.js:{line}: renders a citation without citationLink()" in f for f in found), found


# ---------------------------------------------------------------------------
# An account in use opens its dashboard: never the signup, never the code.
# ---------------------------------------------------------------------------
@pytest.mark.parametrize(
    ("url", "says"),
    [
        (SIGNUP_HG, "is the referral link"),
        ("https://dashboard.honeygain.com/payout/SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout?inviter=sergi0", "carries the referral code"),
        ("https://dashboard.honeygain.com/#/payout/SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout#SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout#ref=SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout#code=SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout#invite/SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout#tab?code=%53ERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout#ref=OTHER", "has a fragment that names a signup"),
        ("https://dashboard.honeygain.com/#/payout?x=1#SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/#/payout?x=1#code=SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout#section#SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout?x=a%23SERGI0", "carries the referral code"),
        ("https://dashboard.honeygain.com/payout?x=a+SERGI0", "carries the referral code"),
    ],
)
def test_a_dashboard_url_is_never_the_signup_or_the_code(url, says):
    found = service_check({**HONEYGAIN, "cashout": {"dashboard_url": url}})
    assert any(says in line for line in found), found


def test_a_subdomain_named_for_the_code_fails():
    rules = {
        **RULES,
        "provider_domains": {**(RULES.get("provider_domains") or {}), "honeygain": ["sergi0.honeygain.com"]},
    }
    found = service_check({**HONEYGAIN, "cashout": {"dashboard_url": "https://sergi0.honeygain.com/payout"}}, rules)
    assert any("carries the referral code" in line for line in found), found


def test_a_dashboard_url_without_the_code_passes():
    assert service_check(HONEYGAIN) == []
    # The code inside a longer word is not the code.
    assert service_check({**HONEYGAIN, "cashout": {"dashboard_url": "https://dashboard.honeygain.com/SERGI0x"}}) == []
